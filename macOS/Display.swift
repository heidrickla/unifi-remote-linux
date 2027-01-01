import AppKit
import ScreenCaptureKit
import VideoToolbox

typealias Message = [String: Any]
private let outputLock = NSLock()
private var reportedFrame = false // Protected by outputLock.
private func packet(_ type: UInt8, _ body: Data) {
    // The big-endian length includes the type byte and excludes its own four bytes.
    var count = UInt32(body.count + 1).bigEndian
    var data = withUnsafeBytes(of: &count) { Data($0) }
    data.append(type)
    data.append(body)
    // Capture events and encoder callbacks share stdout. Keep whole packets together.
    outputLock.lock()
    defer { outputLock.unlock() }
    do { try FileHandle.standardOutput.write(contentsOf: data) }
    catch { exit(0) }
    if type == 3 && !reportedFrame {
        reportedFrame = true
        NSLog("Northstar first encoded H264 frame delivered to agent")
    }
}
func event(_ fields: Message) {
    if let data = try? JSONSerialization.data(withJSONObject: fields) { packet(2, data) }
}
func readExactly(_ count: Int) -> Data? {
    var data = Data()
    while data.count < count {
        guard let part = try? FileHandle.standardInput.read(upToCount: count - data.count),
              !part.isEmpty else { return nil }
        data.append(part)
    }
    return data
}
func command() -> Message? {
    guard let header = readExactly(4) else { return nil }
    let size = header.reduce(0) { ($0 << 8) | Int($1) }
    guard (2...16777216).contains(size), let msg = readExactly(size), msg.first == 1 else { return nil }
    return try? JSONSerialization.jsonObject(with: msg.dropFirst()) as? Message
}

// VideoToolbox emits AVCC. The upstream RTP packetizer expects Annex B with inline parameter sets.
func annexB(_ sample: CMSampleBuffer) -> Data? {
    guard let fmt = sample.formatDescription, let block = sample.dataBuffer else { return nil }
    let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [Message]
    let key = attachments?.first?[kCMSampleAttachmentKey_NotSync as String] as? Bool != true
    var result = Data([key ? 1 : 0])
    // The Rust packetizer expects microseconds after the keyframe flag.
    var micros = UInt64(max(0, sample.presentationTimeStamp.seconds * 1_000_000)).bigEndian
    withUnsafeBytes(of: &micros) { result.append(contentsOf: $0) }
    let prefix = Data([0,0,0,1])
    if key {
        for index in 0..<2 {
            var ptr: UnsafePointer<UInt8>?
            var length = 0
            guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: index,
                parameterSetPointerOut: &ptr, parameterSetSizeOut: &length, parameterSetCountOut: nil,
                nalUnitHeaderLengthOut: nil) == noErr, let ptr else { return nil }
            result.append(prefix)
            result.append(ptr, count: length)
        }
    }
    var raw = Data(count: CMBlockBufferGetDataLength(block))
    let size = raw.count
    guard size > 4, raw.withUnsafeMutableBytes({ bytes in
        CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: size, destination: bytes.baseAddress!)
    }) == noErr else { return nil }
    var i = 0
    while i + 4 <= size {
        let n = raw[i..<i+4].reduce(0) { ($0 << 8) | Int($1) }
        i += 4
        guard n > 0, n <= size - i else { return nil }
        result.append(prefix)
        result.append(raw[i..<i+n])
        i += n
    }
    return i == size ? result : nil
}

final class Encoder {
    let vt: VTCompressionSession
    var force = true
    var fps = 20
    var last: UInt64 = 0
    init(_ width: Int, _ height: Int, hardware: Bool = false) throws {
        var session: VTCompressionSession?
        // The Rust supervisor selects a conservative mode and bounds startup outside this process.
        // Requiring hardware distinguishes a real accelerated session from implicit software fallback.
        let specification = (hardware
            ? [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true]
            : [kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: false]) as CFDictionary
        let status = VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height),
            codecType: kCMVideoCodecType_H264, encoderSpecification: specification, imageBufferAttributes: nil,
            compressedDataAllocator: nil, outputCallback: { _, _, status, _, sample in
                if status == noErr, let sample, let data = annexB(sample) { packet(3, data) }
            }, refcon: nil, compressionSessionOut: &session)
        guard status == noErr, let session else { throw Failure.encoder }
        vt = session
        for (key,value) in [
            (kVTCompressionPropertyKey_RealTime, kCFBooleanTrue as CFTypeRef),
            (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse as CFTypeRef),
            (kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Baseline_AutoLevel as CFTypeRef),
            (kVTCompressionPropertyKey_MaxKeyFrameInterval, 60 as CFTypeRef),
            (kVTCompressionPropertyKey_AverageBitRate, 3000000 as CFTypeRef)
        ] {
            guard VTSessionSetProperty(vt, key: key, value: value) == noErr else { throw Failure.encoder }
        }
        guard VTCompressionSessionPrepareToEncodeFrames(vt) == noErr else { throw Failure.encoder }
    }
    func submit(_ image: CVPixelBuffer) {
        let now = DispatchTime.now().uptimeNanoseconds
        if !force && now-last < 1_000_000_000 / UInt64(fps) { return }
        last = now
        let pts = CMTime(value: Int64(now/1000), timescale: 1000000)
        let props = force ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
        force = false
        if VTCompressionSessionEncodeFrame(vt, imageBuffer: image, presentationTimeStamp: pts,
            duration: .invalid, frameProperties: props, sourceFrameRefcon: nil, infoFlagsOut: nil) != noErr {
            event(["type":"failed","code":"encoder","message":"H.264 encoding failed"])
            exit(1)
        }
    }
    deinit { VTCompressionSessionInvalidate(vt) }
}

enum Failure: Error { case encoder, display, permission }
final class Display: NSObject, SCStreamOutput, SCStreamDelegate {
    let queue = DispatchQueue(label: "northstar.frames")
    var stream: SCStream?
    var encoder: Encoder?
    var lastImage: CVPixelBuffer?
    let input = Input()
    let hardware = CommandLine.arguments.contains("--hardware-encoder")
    var active = false
    var timer: DispatchSourceTimer?
    var permitted: Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? Message else { return false }
        return session["CGSSessionScreenIsLocked"] as? Bool != true &&
            session[kCGSessionOnConsoleKey as String] as? Bool == true
    }
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard active, let image = sample.imageBuffer, permitted else { return }
        lastImage = image
        encoder?.submit(image)
    }
    func stream(_ stream: SCStream, didStopWithError error: Error) { queue.async { self.stop() } }
    func stop() -> Never {
        input.release()
        event(["type":"ended","reason":"Display unavailable"])
        exit(0)
    }
    func start(control: Bool) async throws {
        guard permitted, CGPreflightScreenCaptureAccess() else { throw Failure.permission }
        let content = try await SCShareableContent.excludingDesktopWindows(false,onScreenWindowsOnly:true)
        guard let d = content.displays.first(where: {$0.displayID == CGMainDisplayID()}) else { throw Failure.display }
        let cfg = SCStreamConfiguration()
        // Keep the aspect ratio and use even dimensions for the 4:2:0 chroma planes.
        let ratio = min(1.0, 1920.0/Double(d.width),1080.0/Double(d.height))
        cfg.width = Int(Double(d.width)*ratio)/2*2
        cfg.height = Int(Double(d.height)*ratio)/2*2
        cfg.minimumFrameInterval = CMTime(value:1,timescale:30)
        cfg.showsCursor = true
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        let enc = try Encoder(cfg.width,cfg.height,hardware:hardware)
        let s = SCStream(filter: SCContentFilter(display:d,excludingWindows:[]),configuration:cfg,delegate:self)
        try s.addStreamOutput(self,type:.screen,sampleHandlerQueue:queue)
        stream = s
        try await s.startCapture()
        queue.sync {
            encoder = enc
            input.enabled = control && AXIsProcessTrusted()
            event(["type":"ready","width":cfg.width,"height":cfg.height,"input":input.enabled,"encoder":self.hardware ? "VideoToolbox hardware" : "VideoToolbox software"])
            NSLog("Northstar capture ready, input enabled %d", input.enabled ? 1 : 0)
            active = true
            let timer = DispatchSource.makeTimerSource(queue:queue)
            timer.schedule(deadline:.now(),repeating:.milliseconds(180))
            // A static desktop can stop producing samples. Recheck the session before repeating a frame.
            timer.setEventHandler {
                guard self.permitted, CGMainDisplayID() == d.displayID else { self.stop() }
                if let image = self.lastImage { enc.submit(image) }
            }
            timer.resume()
            self.timer = timer
        }
    }
    func run() async {
        event(["type":"codecs","codecs":["h264"]])
        while let cmd = command(), let type = cmd["type"] as? String {
            if type == "start" && stream == nil {
                do { try await start(control:cmd["control"] as? Bool == true) }
                catch Failure.encoder {
                    event(["type":"failed","code":"encoder","message":"H.264 encoder initialization failed"])
                    return
                }
                catch {
                    NSLog("Northstar capture failed, error code %ld", (error as NSError).code)
                    event(["type":"failed","code":"display","message":"Check screen recording permission, login and H.264 availability."])
                    return
                }
            } else {
                queue.sync {
                    if type == "stop" || !permitted { stop() }
                    guard let encoder else { return }
                    switch type {
                    case "keyframe": encoder.force = true
                    case "target":
                        encoder.fps = min(30,max(1,cmd["frame_rate"] as? Int ?? 20))
                        if let rate = cmd["bitrate"] as? Int {
                            VTSessionSetProperty(encoder.vt,key:kVTCompressionPropertyKey_AverageBitRate,value:max(100000,min(20000000,rate)) as CFTypeRef)
                        }
                    default: input.handle(type,cmd)
                    }
                }
            }
        }
        queue.sync { input.release() }
    }
}
