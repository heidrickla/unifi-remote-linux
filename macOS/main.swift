import SwiftUI
import VideoToolbox

// Subprocess modes use a private pipe, never a network listener.
if CommandLine.arguments.contains("--display") {
    // Refuse direct invocations of the screen/input worker.
    var path = [CChar](repeating: 0, count: 4096)
    let size = proc_pidpath(getppid(), &path, UInt32(path.count))
    guard size > 0, let expected = Bundle.main.url(forAuxiliaryExecutable:"remote-native"),
          URL(fileURLWithPath:String(cString:path)).resolvingSymlinksInPath() == expected.resolvingSymlinksInPath(),
          isatty(STDIN_FILENO) == 0 else { exit(64) }
    Task.detached { await Display().run(); exit(0) }
    dispatchMain()
}
if CommandLine.arguments.contains("--input-test") {
    verifyInputState()
    exit(0)
}
if CommandLine.arguments.contains("--encoder-test") {
    var pixel: CVPixelBuffer?
    guard CVPixelBufferCreate(nil,640,360,kCVPixelFormatType_32BGRA,nil,&pixel) == 0,
          let pixel else { exit(2) }
    CVPixelBufferLockBaseAddress(pixel,[])
    memset(CVPixelBufferGetBaseAddress(pixel),96,CVPixelBufferGetDataSize(pixel))
    CVPixelBufferUnlockBaseAddress(pixel,[])
    let enc = try Encoder(640,360)
    enc.submit(pixel)
    VTCompressionSessionCompleteFrames(enc.vt,untilPresentationTimeStamp:.invalid)
    exit(0)
}

final class Host: ObservableObject {
    @Published var state: Message = [:]
    @Published var notice = ""
    @Published var busy = false
    @Published var needsPassword = false
    @Published var recording = false
    @Published var control = false
    @Published var stopped = false
    let daemon = Process()
    let commands = Pipe()
    var connected: Bool { state["deviceId"] != nil }
    var paused: Bool { state["closed"] as? Bool == true }
    var viewer: String? { (state["session"] as? Message)?["viewer"] as? String }
    var status: String {
        if stopped { return "Dienst beendet" }
        if paused { return "Pausiert" }
        if viewer != nil { return "Sitzung aktiv" }
        return ["online":"Online","offline":"Offline","unpaired":"Nicht gekoppelt","connecting":"Verbindet …"][state["connection"] as? String ?? ""] ?? "Startet …"
    }
    // These checks read the grants for this exact build without prompting.
    func check() {
        recording = CGPreflightScreenCaptureAccess()
        control = AXIsProcessTrusted()
    }
    func start() {
        check()
        let pipe = Pipe()
        daemon.executableURL = Bundle.main.url(forAuxiliaryExecutable:"remote-native")
        daemon.standardInput = commands
        daemon.standardOutput = pipe
        daemon.terminationHandler = { [weak self] _ in
            DispatchQueue.main.async {
                self?.stopped = true
                self?.notice = "Dienst beendet. Prüfe, ob Northstar bereits läuft."
            }
        }
        do { try daemon.run() } catch { stopped = true; notice = error.localizedDescription; return }
        DispatchQueue.global().async {
            var pending = Data()
            while true {
                let part = pipe.fileHandleForReading.availableData
                if part.isEmpty { break }
                // One pipe read can split a JSON line or contain several status updates.
                pending.append(part)
                while let end = pending.firstIndex(of:10) {
                    let bytes = pending[..<end]
                    if let obj = try? JSONSerialization.jsonObject(with:bytes) as? Message {
                        DispatchQueue.main.async { self.update(obj) }
                    }
                    pending.removeSubrange(...end)
                }
            }
        }
    }
    func update(_ obj:Message) {
        // Status changes can arrive before the reply to a pending command.
        if let status = obj["state"] as? Message {
            let phase = status["connection"] as? String ?? "unknown"
            if phase != state["connection"] as? String {
                NSLog("Northstar relay %@", phase)
            }
            if (state["session"] != nil) != (status["session"] != nil) {
                NSLog("Northstar session %@", status["session"] == nil ? "ended" : "started")
            }
            state = status
            if connected { needsPassword = false }
        } else {
            busy = false
            notice = obj["message"] as? String ?? ""
            if obj["error"] as? String == "passwordRequired" { needsPassword = true }
            if obj["error"] as? String == "notPaired" { needsPassword = false }
        }
    }
    func send(_ action:String, _ fields: Message = [:]) {
        guard daemon.isRunning else { return }
        do {
            // Pairing codes and passwords stay on stdin. Never log the command payload.
            var msg = fields
            msg["action"] = action
            var data = try JSONSerialization.data(withJSONObject:msg)
            data.append(10)
            try commands.fileHandleForWriting.write(contentsOf:data)
            busy = true
            notice = ""
        } catch { notice = error.localizedDescription }
    }
    func finish() {
        try? commands.fileHandleForWriting.close()
        // EOF is the normal shutdown signal. Give the peer and display worker
        // time to release held inputs before falling back to termination.
        let deadline = Date().addingTimeInterval(12)
        while daemon.isRunning && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.05)
        }
        if daemon.isRunning { daemon.terminate() }
    }
}

struct Panel: View {
    @ObservedObject var host: Host
    @State private var code = ""
    @State private var password = ""
    @State private var confirm = false
    var body: some View {
        VStack(alignment:.leading,spacing:18) {
            HStack(spacing:12) {
                Image(nsImage: NSApplication.shared.applicationIconImage).resizable().frame(width: 48, height: 48)
                VStack(alignment:.leading) {
                    Text("Northstar").font(.title2.bold())
                    Text(ProcessInfo.processInfo.hostName).foregroundStyle(.secondary)
                }
                Spacer()
                Circle().fill(host.viewer != nil ? Color.orange : host.status == "Online" ? Color.green : Color.secondary).frame(width:9,height:9)
                Text(host.status).fontWeight(.medium)
            }
            Divider()
            if host.connected {
                if let viewer = host.viewer {
                    Text("Verbunden mit " + viewer).bold()
                    Button("Sitzung stoppen",role:.destructive) { host.send("stop") }
                }
                Toggle("Nur ansehen",isOn:Binding(get:{host.state["viewOnly"] as? Bool == true},
                    set:{host.send("viewOnly",["enabled":$0])}))
                HStack {
                    Button(host.paused ? "Zugriff fortsetzen" : "Zugriff pausieren") { host.send(host.paused ? "resume" : "pause") }
                    Spacer()
                    Button("Kopplung aufheben …") { confirm = true }
                }.confirmationDialog("Lokale Kopplung löschen?",isPresented:$confirm) {
                    Button("Kopplung aufheben",role:.destructive) { host.send("unpair") }
                } message: { Text("Entferne den Computer anschließend auch im Site Manager.") }
            } else if !host.needsPassword {
                Text("Mit UniFi Site Manager koppeln").font(.headline)
                Text("Erstelle unter Clients für diesen Mac einen Remote-Desktop-Code. Die Kopplung erlaubt berechtigten Administratoren den Zugriff, solange die App läuft.").fixedSize(horizontal:false,vertical:true)
                HStack {
                    SecureField("Kopplungscode",text:$code).textFieldStyle(.roundedBorder)
                    Button("Koppeln") { host.send("pair",["code":code]);code = "" }
                        .buttonStyle(.borderedProminent).disabled(code.isEmpty || host.busy || host.stopped)
                }
            }
            if host.needsPassword || host.connected {
                HStack {
                    SecureField("Verbindungspasswort",text:$password)
                    Button("Passwort setzen") { host.send("password",["password":password]);password = "" }
                        .disabled(password.isEmpty || host.busy)
                }
            }
            if host.busy { ProgressView().controlSize(.small) }
            if let message = host.notice.isEmpty ? host.state["problem"] as? String : host.notice {
                Text(message).foregroundStyle(.orange).textSelection(.enabled).fixedSize(horizontal:false,vertical:true)
            }
            GroupBox {
                VStack(spacing:10) {
                    permission("Bildschirmaufnahme",host.recording,"Privacy_ScreenCapture")
                    permission("Bedienungshilfen",host.control,"Privacy_Accessibility")
                }.padding(6)
            }
            Text("Experimenteller macOS-Build · Unabhängiges Projekt\nNur Hauptbildschirm der aktiven Anmeldung. Beenden trennt den Zugriff.").font(.callout).foregroundStyle(.secondary)
            HStack {
                Button("Status prüfen") { host.check() }
                Spacer()
                Button("Beenden") { NSApp.terminate(nil) }.keyboardShortcut("q")
            }
        }.frame(width:450).padding(24)
        .onReceive(NotificationCenter.default.publisher(for:NSApplication.didBecomeActiveNotification)) { _ in host.check() }
    }
    func permission(_ title:String,_ ok:Bool,_ pane:String)->some View {
        HStack {
            Image(systemName:ok ? "checkmark.circle.fill" : "circle").foregroundStyle(ok ? Color.green : Color.secondary)
            Text(title)
            Spacer()
            if !ok {
                Button("Einstellungen …") {
                    if pane == "Privacy_ScreenCapture" { _ = CGRequestScreenCaptureAccess() }
                    if let url = URL(string:"x-apple.systempreferences:com.apple.preference.security?"+pane) { NSWorkspace.shared.open(url) }
                }
            }
        }
    }
}

final class Delegate: NSObject, NSApplicationDelegate {
    let host = Host()
    var window:NSWindow!
    func applicationDidFinishLaunching(_ notification:Notification) {
        let menu = NSMenu()
        let root = menu.addItem(withTitle:"Northstar",action:nil,keyEquivalent:"")
        let appMenu = NSMenu()
        appMenu.addItem(withTitle:"Northstar beenden",action:#selector(NSApplication.terminate(_:)),keyEquivalent:"q")
        root.submenu = appMenu
        let edit = menu.addItem(withTitle:"Bearbeiten",action:nil,keyEquivalent:"")
        edit.submenu = NSMenu(title:"Bearbeiten")
        edit.submenu?.addItem(withTitle:"Einsetzen",action:#selector(NSText.paste(_:)),keyEquivalent:"v")
        edit.submenu?.addItem(withTitle:"Alles auswählen",action:#selector(NSText.selectAll(_:)),keyEquivalent:"a")
        NSApp.mainMenu = menu
        window = NSWindow(contentViewController:NSHostingController(rootView:Panel(host:host)))
        window.styleMask = [.titled,.closable,.miniaturizable]
        window.title = "Northstar · Remote Desktop"
        window.center()
        window.makeKeyAndOrderFront(nil)
        host.start()
        NSApp.activate(ignoringOtherApps:true)
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender:NSApplication)->Bool { true }
    func applicationWillTerminate(_ notification:Notification) { host.finish() }
}
let app = NSApplication.shared
let delegate = Delegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
