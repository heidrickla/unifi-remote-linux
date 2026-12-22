//! Video through GStreamer: one picture in, one frame out, with nothing held back in between.

use crate::Msg;
use crate::capture::{launch, part, report_errors, stop};
use gst::prelude::*;
use gst_video::UpstreamForceKeyUnitEvent;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use source::{Codec, Frame};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

/// sRGB colours with the BT.709 matrix. Only some encoders write that into the stream; where it is
/// missing, Chrome (159) assumes this matrix at any size.
const COLOURS: &str = "colorimetry=(string)2:3:7:1";
/// The frame rate encoders are told, whatever the real one is. Telling them another starts most of them
/// over with a keyframe, so the bitrate is scaled instead: what counts is the bits for each picture.
const NOMINAL_RATE: u32 = 30;
/// How much of the bitrate one picture may take at once. A page that changes whole is sharp sooner
/// with more, and later on the way.
const BUFFER_MS: u32 = 250;

const CODECS: [Codec; 4] = [Codec::H264, Codec::H264High, Codec::H265, Codec::Av1];
/// Pictures a self-test encodes; an encoder that holds some back does not pass.
const TESTED: usize = 5;
const TEST_FRAME_WITHIN: Duration = Duration::from_secs(4);

/// One way to encode. The order of [`WAYS`] is the order they are tried in.
pub struct Way {
    pub codec: Codec,
    /// The GStreamer element, and the name reported to the service.
    pub name: &'static str,
    /// What every codec of this encoder is set to, and what this one needs besides.
    settings: [&'static str; 2],
    format: &'static str,
    /// It takes pictures from OpenGL without a copy through main memory.
    on_card: bool,
    /// What one unit of its bitrate property is, in bits a second.
    unit: u32,
    buffer: Buffer,
    /// Its bitrate changes without a keyframe. The buffer never does.
    quiet: bool,
}

/// How an encoder is told [`BUFFER_MS`].
#[derive(Clone, Copy)]
enum Buffer {
    Kilobits(&'static str),
    Milliseconds(&'static str),
    None,
}

/// H.265 and AV1 only in hardware: in software they cost more delay than their smaller size saves.
pub const WAYS: [Way; 10] = [
    nvenc(Codec::H264, "nvh264enc", "repeat-sequence-header=true"),
    vaapi(Codec::H264, "vah264enc", "cabac=false dct8x8=false"),
    x264(Codec::H264, "cabac=false dct8x8=false"),
    Way {
        codec: Codec::H264,
        name: "openh264enc",
        // Told that this is a screen, it goes even further over the bitrate.
        settings: [
            "usage-type=camera rate-control=bitrate complexity=low gop-size=2147483647",
            "",
        ],
        format: "I420",
        on_card: false,
        unit: 1,
        buffer: Buffer::None,
        quiet: false,
    },
    nvenc(
        Codec::H264High,
        "nvh264enc",
        "repeat-sequence-header=true cabac=true",
    ),
    vaapi(Codec::H264High, "vah264enc", ""),
    x264(Codec::H264High, "cabac=true dct8x8=true"),
    nvenc(Codec::H265, "nvh265enc", ""),
    vaapi(Codec::H265, "vah265enc", ""),
    nvenc(Codec::Av1, "nvav1enc", ""),
];

/// Looking at a quarter-size copy first keeps a page that changes whole from using up the bits of
/// the pictures after it: a text page is sharp in a third of the time.
const NVENC: &str = "preset=p3 multi-pass=two-pass-quarter tune=ultra-low-latency zerolatency=true \
    rc-mode=cbr gop-size=-1 bframes=0";
/// At a constant rate these pad a still picture with empty bytes up to the full bitrate.
const VAAPI: &str = "rate-control=vbr target-percentage=100 key-int-max=1024 b-frames=0 \
    ref-frames=1 target-usage=6";
const X264: &str = "tune=zerolatency speed-preset=superfast key-int-max=2147483647 bframes=0 \
    option-string=scenecut=0";

const fn nvenc(codec: Codec, name: &'static str, settings: &'static str) -> Way {
    Way {
        codec,
        name,
        settings: [NVENC, settings],
        format: "NV12",
        on_card: true,
        unit: 1000,
        buffer: Buffer::Kilobits("vbv-buffer-size"),
        quiet: true,
    }
}

const fn vaapi(codec: Codec, name: &'static str, settings: &'static str) -> Way {
    Way {
        codec,
        name,
        settings: [VAAPI, settings],
        format: "NV12",
        on_card: false,
        unit: 1000,
        buffer: Buffer::Kilobits("cpb-size"),
        quiet: false,
    }
}

const fn x264(codec: Codec, settings: &'static str) -> Way {
    Way {
        codec,
        name: "x264enc",
        settings: [X264, settings],
        format: "NV12",
        on_card: false,
        unit: 1000,
        buffer: Buffer::Milliseconds("vbv-buf-capacity"),
        quiet: true,
    }
}

/// The ways to encode a codec on this computer, best first: the first that passed the self-test and
/// those after it.
pub type Working = Vec<(Codec, &'static [Way])>;

/// Tries every codec at once and returns those this computer can encode.
pub fn self_test(only: Option<&str>) -> Working {
    std::thread::scope(|scope| {
        let tests = CODECS.map(|codec| (codec, scope.spawn(move || first_working(codec, only))));
        tests
            .into_iter()
            .filter_map(|(codec, test)| Some((codec, test.join().ok()??)))
            .collect()
    })
}

fn first_working(codec: Codec, only: Option<&str>) -> Option<&'static [Way]> {
    static ALL: [Way; WAYS.len()] = WAYS;
    let first = ALL.iter().position(|way| way.codec == codec)?;
    let count = ALL.iter().filter(|way| way.codec == codec).count();
    let mut ways = &ALL[first..first + count];
    while let Some(way) = ways.first() {
        let result = match only {
            Some(only) if only != way.name => Err("not the one asked for".into()),
            _ => try_out(way),
        };
        match result {
            // The rest are other ways only when any may be used.
            Ok(()) if only.is_some() => return Some(&ways[..1]),
            Ok(()) => return Some(ways),
            Err(error) => eprintln!("{} does not make {codec:?}: {error}", way.name),
        }
        ways = &ways[1..];
    }
    None
}

/// Encodes a few test pictures one at a time and checks that each comes out before the next goes in.
fn try_out(way: &'static Way) -> Result<(), String> {
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRx")
        .field("width", 640)
        .field("height", 480)
        .build();
    let (to, from) = channel();
    let encoder = Encoder::start(way, &caps, (640, 480), (2_000_000, 30), 0, to)?;
    for turn in 0..TESTED {
        let mut picture = gst::Buffer::with_size(640 * 480 * 4).map_err(|e| e.to_string())?;
        // A dark band grows over grey. Pictures that change whole may well become keyframes.
        let band = 640 * 4 * 20 * (turn + 1);
        let mut pixels = picture
            .get_mut()
            .and_then(|picture| picture.map_writable().ok())
            .ok_or("no memory for a picture")?;
        pixels[..band].fill(40);
        pixels[band..].fill(128);
        drop(pixels);
        let at = (turn as u64 + 1) * 33_333;
        encoder.encode(&picture, at, false)?;
        match from.recv_timeout(TEST_FRAME_WITHIN) {
            Ok(Msg::Encoded { frame, .. }) if frame.keyframe == (turn == 0) && frame.at == at => {}
            Ok(Msg::Encoded { .. }) => return Err("a keyframe or a time out of place".into()),
            Ok(Msg::EncoderFailed { message, .. }) => return Err(message),
            _ => return Err("a picture did not come out".into()),
        }
    }
    Ok(())
}

pub struct Encoder {
    pipeline: gst::Pipeline,
    input: gst_app::AppSrc,
    output: gst_app::AppSink,
    element: gst::Element,
    way: &'static Way,
    /// The pictures it takes; any other needs a new encoder.
    from: gst::Caps,
    pub size: (u32, u32),
    /// The bitrate set, for [`NOMINAL_RATE`].
    nominal: Option<u32>,
    /// The bitrate the buffer was set for.
    buffered: Option<u32>,
}

impl Encoder {
    /// Messages about the encoder carry `number`.
    pub fn start(
        way: &'static Way,
        from: &gst::CapsRef,
        size: (u32, u32),
        target: (u32, u32),
        number: u64,
        to: Sender<Msg>,
    ) -> Result<Self, String> {
        let screen = size_of(from).ok_or("a picture without a size")?;
        let on_card = from
            .features(0)
            .is_some_and(|features| features.contains("memory:DMABuf"));
        let pipeline = launch(&describe(way, screen, size, on_card))?;
        let input = part::<gst_app::AppSrc>(&pipeline, "in")?;
        let output = part::<gst_app::AppSink>(&pipeline, "out")?;
        let sender = to.clone();
        output.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let frame = frame_of(&sample).ok_or(gst::FlowError::Error)?;
                    // The main loop is gone only when the program is ending.
                    let _ = sender.send(Msg::Encoded { number, frame });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        report_errors(&pipeline, move |message| {
            let _ = to.send(Msg::EncoderFailed { number, message });
        })?;
        input.set_caps(Some(&described(from)));
        let mut encoder = Self {
            element: part(&pipeline, "encoder")?,
            pipeline,
            input,
            output,
            way,
            from: from.to_owned(),
            size,
            nominal: None,
            buffered: None,
        };
        if let Buffer::Milliseconds(name) = way.buffer {
            encoder.element.set_property(name, BUFFER_MS);
        }
        encoder.set_target(target);
        encoder
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|error| error.to_string())?;
        Ok(encoder)
    }

    pub fn name(&self) -> &'static str {
        self.way.name
    }

    pub fn takes(&self, caps: &gst::CapsRef) -> bool {
        self.from.as_ref() == caps
    }

    /// Sets the bitrate and the frame rate it is spread over.
    pub fn set_target(&mut self, (bitrate, frame_rate): (u32, u32)) {
        let nominal = nominal_bitrate(bitrate, frame_rate);
        if !self.way.quiet
            && self
                .nominal
                .is_some_and(|set| near(set, nominal, 0.9..=1.25))
        {
            return;
        }
        if let Buffer::Kilobits(name) = self.way.buffer
            && !self
                .buffered
                .is_some_and(|set| near(set, bitrate, 0.5..=2.0))
        {
            self.buffered = Some(bitrate);
            self.element
                .set_property(name, bitrate / 1000 * BUFFER_MS / 1000);
        }
        self.nominal = Some(nominal);
        self.element
            .set_property("bitrate", (nominal / self.way.unit).max(1));
    }

    /// Encodes a picture. `at` is microseconds on the monotonic clock and must rise.
    pub fn encode(&self, picture: &gst::Buffer, at: u64, keyframe: bool) -> Result<(), String> {
        if keyframe {
            self.output.send_event(
                UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build(),
            );
        }
        let mut buffer = picture.copy();
        let buffer_mut = buffer.make_mut();
        // The copy shares the picture's memory, which PipeWire reuses once the original is gone.
        gst::ParentBufferMeta::add(buffer_mut, picture);
        buffer_mut.set_pts(gst::ClockTime::from_useconds(at));
        buffer_mut.set_dts(None);
        buffer_mut.set_duration(None);
        self.input
            .push_buffer(buffer)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        stop(&self.pipeline);
    }
}

/// The captured pictures' caps with what the encoder should take for granted.
fn described(from: &gst::CapsRef) -> gst::Caps {
    let mut caps = from.to_owned();
    let caps_mut = caps.make_mut();
    caps_mut.set("framerate", gst::Fraction::new(NOMINAL_RATE as i32, 1));
    caps_mut.set("colorimetry", "sRGB");
    for structure in caps_mut.iter_mut() {
        structure.remove_field("max-framerate");
    }
    caps
}

/// The bitrate that gives each picture its share when the encoder thinks there are [`NOMINAL_RATE`].
fn nominal_bitrate(bitrate: u32, frame_rate: u32) -> u32 {
    let nominal = u64::from(bitrate) * u64::from(NOMINAL_RATE) / u64::from(frame_rate.clamp(1, 60));
    u32::try_from(nominal).unwrap_or(u32::MAX)
}

/// Whether a wanted bitrate is close enough to the one set to leave that alone.
fn near(set: u32, wanted: u32, close: std::ops::RangeInclusive<f64>) -> bool {
    close.contains(&(f64::from(wanted) / f64::from(set.max(1))))
}

pub fn size_of(caps: &gst::CapsRef) -> Option<(u32, u32)> {
    let structure = caps.structure(0)?;
    let side = |name| u32::try_from(structure.get::<i32>(name).ok()?).ok();
    Some((side("width")?, side("height")?))
}

fn describe(way: &Way, screen: (u32, u32), size: (u32, u32), on_card: bool) -> String {
    let Way {
        codec,
        name,
        settings: [common, own],
        format,
        ..
    } = way;
    // Without B-frames and interlacing, which are off, high is constrained high.
    let stream = match codec {
        Codec::H264 => {
            "video/x-h264,profile=constrained-baseline ! h264parse config-interval=-1 ! \
            video/x-h264,stream-format=byte-stream,alignment=au"
        }
        Codec::H264High => {
            "video/x-h264,profile=high ! h264parse config-interval=-1 ! \
            video/x-h264,stream-format=byte-stream,alignment=au"
        }
        Codec::H265 => {
            "video/x-h265,profile=main ! h265parse config-interval=-1 ! \
            video/x-h265,stream-format=byte-stream,alignment=au"
        }
        Codec::Av1 => {
            "video/x-av1 ! av1parse ! \
            video/x-av1,stream-format=obu-stream,alignment=tu"
        }
    };
    let shape = |(width, height): (u32, u32)| {
        format!("width={width},height={height},pixel-aspect-ratio=1/1")
    };
    let picture = format!("format={format},{},{COLOURS}", shape(size));
    let prepare = if on_card {
        let gl = "video/x-raw(memory:GLMemory)";
        let mut steps = String::from("glupload ! ");
        // Scaling reads four pixels for each it makes, so a step beyond half would skip some.
        let mut now = screen;
        while now.0 > size.0 * 2 || now.1 > size.1 * 2 {
            now = ((now.0 / 2).max(size.0), (now.1 / 2).max(size.1));
            steps += &format!("glcolorscale ! {gl},{} ! ", shape(now));
        }
        steps += &format!(
            "glcolorscale ! {gl},{} ! glcolorconvert ! {gl},{picture} ! ",
            shape(size)
        );
        if !way.on_card {
            steps += "gldownload ! ";
        }
        steps
    } else {
        format!("videoconvertscale n-threads=2 ! video/x-raw,{picture} ! ")
    };
    format!(
        "appsrc name=in format=time is-live=true max-buffers=4 ! {prepare}\
         {name} name=encoder {common} {own} ! {stream} ! appsink name=out sync=false"
    )
}

fn frame_of(sample: &gst::Sample) -> Option<Frame> {
    let buffer = sample.buffer()?;
    // Encoders move their timestamps by a thousand hours to leave room for B-frames and say so in the
    // segment; the running time is still the picture's.
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    Some(Frame {
        keyframe: !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT),
        at: segment.to_running_time(buffer.pts()?)?.useconds(),
        data: buffer.map_readable().ok()?.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_picture_gets_its_share_of_the_bitrate() {
        assert_eq!(nominal_bitrate(4_000_000, 30), 4_000_000);
        assert_eq!(nominal_bitrate(1_500_000, 15), 3_000_000);
        assert_eq!(nominal_bitrate(8_000_000, 60), 4_000_000);
        assert_eq!(nominal_bitrate(u32::MAX, 1), u32::MAX);
        assert!(near(4_000_000, 4_320_000, 0.9..=1.25));
        assert!(!near(4_000_000, 3_200_000, 0.9..=1.25));
    }

    #[test]
    fn a_large_screen_is_halved_before_the_last_step() {
        let text = describe(&WAYS[0], (3840, 2160), (800, 450), true);
        let widths: Vec<&str> = text
            .split("width=")
            .skip(1)
            .filter_map(|rest| rest.split(',').next())
            .collect();
        assert_eq!(widths, ["1920", "960", "800", "800"]);
        assert!(!text.contains("gldownload"));
        assert!(describe(&WAYS[2], (640, 480), (640, 480), true).contains("gldownload"));
        assert!(!describe(&WAYS[2], (640, 480), (640, 480), false).contains("gl"));
    }
}
