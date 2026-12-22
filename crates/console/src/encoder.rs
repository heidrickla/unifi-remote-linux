//! The picture as H.264, always equally sharp. The bit rate decides how often a frame may go out
//! instead of how good it looks, since a blurred terminal is of no use.

use crate::picture::Picture;
use openh264::{
    Error, OpenH264API,
    encoder::{
        Encoder as H264, EncoderConfig, FrameType, IntraFramePeriod, Profile, QpRange,
        RateControlMode, UsageType, VuiConfig,
    },
};
use openh264_sys2::ENCODER_OPTION_TRACE_LEVEL;
use std::{
    ffi::c_int,
    time::{Duration, Instant},
};

pub struct Encoder {
    h264: H264,
    quantizer: u8,
    bitrate: u32,
    interval: Duration,
    /// When the frames sent so far have been paid for.
    free_at: Instant,
}

/// One encoded picture in Annex B form.
pub struct Encoded {
    pub keyframe: bool,
    pub data: Vec<u8>,
}

impl Encoder {
    pub fn new(bitrate: u32, frame_rate: u32) -> Result<Self, Error> {
        let quantizer = quantizer(bitrate);
        Ok(Self {
            h264: h264(quantizer)?,
            quantizer,
            bitrate: bitrate.max(1),
            interval: Duration::from_secs(1) / frame_rate.max(1),
            free_at: Instant::now(),
        })
    }

    pub fn target(&mut self, bitrate: u32, frame_rate: u32) -> Result<(), Error> {
        let quantizer = quantizer(bitrate);
        if quantizer != self.quantizer {
            self.h264 = h264(quantizer)?;
            self.quantizer = quantizer;
        }
        self.bitrate = bitrate.max(1);
        self.interval = Duration::from_secs(1) / frame_rate.max(1);
        Ok(())
    }

    /// The earliest moment for the next frame.
    pub fn free_at(&self) -> Instant {
        self.free_at
    }

    pub fn keyframe(&mut self) {
        self.h264.force_intra_frame();
    }

    /// `None` when the encoder found nothing worth sending.
    pub fn encode(&mut self, picture: &Picture) -> Result<Option<Encoded>, Error> {
        let started = Instant::now();
        let stream = self.h264.encode(picture)?;
        let keyframe = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        let data = stream.to_vec();
        if data.is_empty() {
            return Ok(None);
        }
        let cost = Duration::from_secs_f64(data.len() as f64 * 8.0 / f64::from(self.bitrate));
        self.free_at = started + cost.max(self.interval);
        Ok(Some(Encoded { keyframe, data }))
    }
}

/// Coarser only when the link is slow enough that a full screen would take seconds.
fn quantizer(bitrate: u32) -> u8 {
    match bitrate {
        2_000_000.. => 22,
        1_000_000.. => 27,
        _ => 32,
    }
}

fn h264(quantizer: u8) -> Result<H264, Error> {
    let config = EncoderConfig::new()
        .profile(Profile::Baseline)
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Quality)
        .qp(QpRange::new(quantizer, quantizer))
        .skip_frames(false)
        .adaptive_quantization(false)
        .background_detection(false)
        .scene_change_detect(true)
        .intra_frame_period(IntraFramePeriod::from_num_frames(0))
        .num_threads(1)
        .vui(VuiConfig::bt709());
    let mut h264 = H264::with_api_config(OpenH264API::from_source(), config)?;
    let mut quiet: c_int = 0;
    // SAFETY: the option takes a pointer to an integer, and is allowed before the first picture.
    // Without it the library writes to standard error on its own.
    unsafe {
        h264.raw_api()
            .set_option(ENCODER_OPTION_TRACE_LEVEL, (&raw mut quiet).cast());
    }
    Ok(h264)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::{decoder::Decoder, formats::YUVSource, nal_units};

    fn kinds(data: &[u8]) -> Vec<u8> {
        nal_units(data)
            .map(|unit| {
                let start = unit.iter().position(|b| *b == 1).unwrap() + 1;
                unit[start] & 31
            })
            .collect()
    }

    #[test]
    fn keyframes_carry_their_parameters_and_decode_to_the_picture() {
        let picture = Picture::new((640, 400)).unwrap();
        let mut encoder = Encoder::new(4_000_000, 30).unwrap();
        let first = encoder.encode(&picture).unwrap().unwrap();
        assert!(first.keyframe);
        assert_eq!(kinds(&first.data), [7, 8, 5]);
        // Constrained baseline.
        let start = first.data.iter().position(|b| *b == 0x67).unwrap();
        assert_eq!(first.data[start + 1], 66);
        assert_eq!(first.data[start + 2] & 0x40, 0x40);

        let mut decoder = Decoder::new().unwrap();
        let shown = decoder.decode(&first.data).unwrap().unwrap();
        assert_eq!(shown.dimensions(), (640, 400));
        assert!(shown.y()[1000].abs_diff(picture.y()[1000]) <= 2);

        let second = encoder.encode(&picture).unwrap().unwrap();
        assert!(!second.keyframe);
        assert!(second.data.len() < 200, "{}", second.data.len());
        encoder.keyframe();
        assert!(encoder.encode(&picture).unwrap().unwrap().keyframe);
    }

    #[test]
    fn a_frame_is_paid_for_before_the_next() {
        let picture = Picture::new((640, 400)).unwrap();
        let mut encoder = Encoder::new(100_000, 30).unwrap();
        let started = Instant::now();
        let bytes = encoder.encode(&picture).unwrap().unwrap().data.len();
        let due = Duration::from_secs_f64(bytes as f64 * 8.0 / 100_000.0);
        assert!(encoder.free_at() >= started + due.max(Duration::from_millis(33)));
    }
}
