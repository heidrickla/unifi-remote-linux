//! The video codecs a session can offer. Which one it uses is for the viewer's answer to say.

use rtc::{
    peer_connection::configuration::media_engine::{MIME_TYPE_AV1, MIME_TYPE_H264, MIME_TYPE_HEVC},
    rtp::{
        codec::{av1::Av1Payloader, h264::H264Payloader, h265::HevcPayloader},
        packetizer::Payloader,
    },
    rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters},
};
use serde::{Deserialize, Serialize};
use source::Codec;
use std::collections::BTreeMap;

pub const CLOCK: u32 = 90_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lowercase")]
pub enum CodecChoice {
    /// H.264 only, until a session with Site Manager has shown that more does no harm.
    #[default]
    Auto,
    H264,
    H265,
    Av1,
}

impl CodecChoice {
    /// The codec to try before plain H.264.
    pub fn wanted(self) -> Option<Codec> {
        match self {
            Self::Auto => None,
            Self::H264 => Some(Codec::H264High),
            Self::H265 => Some(Codec::H265),
            Self::Av1 => Some(Codec::Av1),
        }
    }

    /// The codecs to offer, best first, of those the source has. H.264 constrained baseline is
    /// always among them.
    pub fn offered(self, source: &[Codec]) -> Vec<Codec> {
        self.wanted()
            .filter(|codec| source.contains(codec))
            .into_iter()
            .chain([Codec::H264])
            .collect()
    }
}

const ALL: [Codec; 4] = [Codec::H264, Codec::H264High, Codec::H265, Codec::Av1];

/// Payload type, MIME type and format of a codec.
fn description(codec: Codec) -> (u8, &'static str, &'static str) {
    match codec {
        Codec::H264 => (
            96,
            MIME_TYPE_H264,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
        ),
        Codec::H264High => (
            97,
            MIME_TYPE_H264,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640c1f",
        ),
        Codec::H265 => (
            98,
            MIME_TYPE_HEVC,
            "level-id=153;profile-id=1;tier-flag=0;tx-mode=SRST",
        ),
        Codec::Av1 => (99, MIME_TYPE_AV1, "level-idx=13;profile=0;tier=0"),
    }
}

/// The codec we offered under this payload type.
pub fn from_payload_type(payload_type: u8) -> Option<Codec> {
    ALL.into_iter()
        .find(|codec| description(*codec).0 == payload_type)
}

/// Whether the selected answer format permits 5120x1440 at 60 frames per second.
pub(crate) fn native_wide(answer: &str, codec: Codec, payload: u8) -> bool {
    let (offered, mime, _) = description(codec);
    if payload != offered || !matches!(codec, Codec::H265 | Codec::Av1) {
        return false;
    }
    let Some((mapping, format)) = video_format(answer, payload) else {
        return false;
    };
    let Some((name, clock)) = mapping.split_once('/') else {
        return false;
    };
    name.eq_ignore_ascii_case(mime.strip_prefix("video/").unwrap_or(mime))
        && decimal(clock) == Some(CLOCK.into())
        && native_format(codec, format).is_some()
}

fn video_format(answer: &str, payload: u8) -> Option<(&str, &str)> {
    let mut lines = answer.lines().map(str::trim).peekable();
    while let Some(line) = lines.next_if(|line| !line.starts_with("m=")) {
        if restricts_video(line) {
            return None;
        }
    }
    let video = lines
        .by_ref()
        .find(|line| line.split_ascii_whitespace().next() == Some("m=video"))?;
    let mut media = video.split_ascii_whitespace().skip(1);
    if !matches!(decimal(media.next()?)?, 1..=65_535)
        || !matches!(media.next()?, "UDP/TLS/RTP/SAVPF" | "TCP/TLS/RTP/SAVPF")
    {
        return None;
    }
    let copies = media.try_fold(0, |count, pt| {
        let pt = decimal(pt).filter(|&pt| pt <= 127)?;
        Some(count + usize::from(pt == u64::from(payload)))
    })?;
    if copies != 1 {
        return None;
    }

    let (mut mapping, mut format) = (None, None);
    for line in lines.take_while(|line| !line.starts_with("m=")) {
        if restricts_video(line) {
            return None;
        }
        let Some((attribute, value)) = line.split_once(':') else {
            continue;
        };
        let found = match attribute {
            "a=rtpmap" => &mut mapping,
            "a=fmtp" => &mut format,
            _ => continue,
        };
        let mut fields = value.splitn(2, char::is_whitespace);
        let pt = decimal(fields.next()?).filter(|&pt| pt <= 127)?;
        if pt == u64::from(payload) && found.replace(fields.next()?.trim()).is_some() {
            return None;
        }
    }
    Some((mapping?, format?))
}

fn restricts_video(line: &str) -> bool {
    let (name, value) = line.split_once(':').unwrap_or((line, ""));
    match name {
        "a=sendonly" | "a=inactive" => true,
        "a=framerate" => decimal(value).is_none_or(|rate| rate < 60),
        // These attributes may carry limits that the sender does not interpret.
        "a=imageattr" | "a=rid" | "b=AS" | "b=TIAS" => true,
        _ => false,
    }
}

fn native_format(codec: Codec, format: &str) -> Option<()> {
    const WIDTH: u64 = source::WIDE.0 as u64;
    const HEIGHT: u64 = source::WIDE.1 as u64;
    const FPS: u64 = 60;
    // H.265 Annex A and AV1 Annex A both allow 8912896 samples/frame and 534773760 samples/s at 5.1.
    const PICTURE_5_1: u64 = 8_912_896;
    const RATE_5_1: u64 = 534_773_760;

    let mut parameters = BTreeMap::new();
    for parameter in format.strip_suffix(';').unwrap_or(format).split(';') {
        let (name, value) = parameter.split_once('=')?;
        if parameters
            .insert(name.trim().to_ascii_lowercase(), value.trim())
            .is_some()
        {
            return None;
        }
    }
    match codec {
        Codec::H265 => {
            // RFC 7798 permits a receive level greater than the default, within the offered level.
            let level = decimal(parameters.remove("level-id").unwrap_or("93"))?;
            let receiving = match parameters.remove("max-recv-level-id") {
                Some(value) => decimal(value).filter(|&recv| recv > level)?,
                None => level,
            };
            if receiving != 153 || !matches!(level, 30 | 60 | 63 | 90 | 93 | 120 | 123 | 150 | 153)
            {
                return None;
            }
        }
        Codec::Av1 => {
            // AV1 permits a higher answer level. Reserved levels and 31 do not guarantee decoding.
            if !matches!(decimal(parameters.remove("level-idx")?)?, 13..=19) {
                return None;
            }
        }
        _ => return None,
    }

    parameters
        .into_iter()
        .all(|(name, value)| match (codec, name.as_str()) {
            (Codec::H265, "profile-space" | "tier-flag") | (Codec::Av1, "profile") => value == "0",
            (Codec::H265, "profile-id") => value == "1",
            (Codec::H265, "tx-mode") => value == "SRST",
            (Codec::Av1, "tier") => matches!(value, "0" | "1"),
            (Codec::H265, "max-fps") => decimal(value).is_some_and(|limit| limit >= FPS * 100),
            (Codec::H265, "max-lps") => decimal(value)
                .is_some_and(|limit| (PICTURE_5_1..=16 * PICTURE_5_1).contains(&limit)),
            (Codec::H265, "max-lsr") => {
                decimal(value).is_some_and(|limit| (RATE_5_1..=16 * RATE_5_1).contains(&limit))
            }
            (Codec::H265, "max-br") => decimal(value).is_some_and(|limit| {
                (u64::from(source::WIDE_BITRATE / 1000)..=640_000).contains(&limit)
            }),
            (Codec::Av1, "max-width") => decimal(value).is_some_and(|limit| limit >= WIDTH),
            (Codec::Av1, "max-height") => decimal(value).is_some_and(|limit| limit >= HEIGHT),
            (Codec::Av1, "max-fs") => decimal(value).is_some_and(|limit| limit >= WIDTH * HEIGHT),
            (Codec::Av1, "max-fps") => decimal(value).is_some_and(|limit| limit >= FPS),
            (Codec::Av1, "max-pps") => {
                decimal(value).is_some_and(|limit| limit >= WIDTH * HEIGHT * FPS)
            }
            (Codec::Av1, "max-br") => {
                decimal(value).is_some_and(|limit| limit >= u64::from(source::WIDE_BITRATE))
            }
            _ => false,
        })
        .then_some(())
}

fn decimal(text: &str) -> Option<u64> {
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}

/// `format_line` false leaves the description of plain H.264 out, as the vendor's agents do.
pub fn parameters(codec: Codec, format_line: bool) -> RTCRtpCodecParameters {
    let (payload_type, mime, mut format) = description(codec);
    if codec == Codec::H264 && !format_line {
        format = "";
    }
    let feedback = [("nack", ""), ("nack", "pli"), ("goog-remb", "")];
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: mime.into(),
            clock_rate: CLOCK,
            channels: 0,
            sdp_fmtp_line: format.into(),
            rtcp_feedback: feedback
                .map(|(typ, parameter)| RTCPFeedback {
                    typ: typ.into(),
                    parameter: parameter.into(),
                })
                .into(),
        },
        payload_type,
    }
}

/// H.264 as screen sharing describes it: a larger picture, and no estimate of the network's rate, since
/// its quality goes in steps.
#[cfg(any(target_os = "linux", test))]
pub fn for_screen_sharing() -> RTCRtpCodecParameters {
    let mut parameters = parameters(Codec::H264, true);
    let codec = &mut parameters.rtp_codec;
    codec.sdp_fmtp_line = codec.sdp_fmtp_line.replace("42e01f", "42e02a");
    if let Some(estimate) = codec.rtcp_feedback.last_mut() {
        *estimate = RTCPFeedback {
            typ: "ccm".into(),
            parameter: "fir".into(),
        };
    }
    parameters
}

pub fn payloader(codec: Codec) -> Box<dyn Payloader> {
    match codec {
        Codec::H264 | Codec::H264High => Box::new(H264Payloader::default()),
        Codec::H265 => Box::new(HevcPayloader),
        Codec::Av1 => Box::new(Av1Payloader::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_h264_is_always_offered_and_alone_by_default() {
        assert_eq!(CodecChoice::Auto.offered(&ALL), [Codec::H264]);
        assert_eq!(CodecChoice::H265.offered(&ALL), [Codec::H265, Codec::H264]);
        assert_eq!(CodecChoice::Av1.offered(&[Codec::H264]), [Codec::H264]);
    }

    fn answer(payload: u8, mapping: &str, format: &str) -> String {
        format!(
            "m=video 9 UDP/TLS/RTP/SAVPF {payload}\r\na=recvonly\r\na=rtpmap:{payload} {mapping}/90000\r\na=fmtp:{payload} {format}\r\n"
        )
    }

    #[test]
    fn the_selected_format_can_allow_native_wide_video() {
        for (codec, payload, mapping, format) in [
            (
                Codec::H265,
                98,
                "H265",
                "profile-id=1;tier-flag=0;level-id=153;tx-mode=SRST",
            ),
            (
                Codec::H265,
                98,
                "H265",
                "level-id=150;max-recv-level-id=153;max-fps=6000",
            ),
            (
                Codec::Av1,
                99,
                "AV1",
                "level-idx=13;profile=0;tier=0;max-width=5120;max-height=1440;max-fps=60",
            ),
            (Codec::Av1, 99, "av1", "level-idx=14"),
        ] {
            assert!(
                native_wide(&answer(payload, mapping, format), codec, payload),
                "{format}"
            );
        }
    }

    #[test]
    fn the_native_format_must_belong_to_the_selected_payload_and_video_section() {
        let wide = answer(99, "AV1", "level-idx=13");
        for bad in [
            wide.replacen(" 99\r\n", " 96\r\n", 1),
            wide.replacen("99 AV1", "96 AV1", 1),
            wide.replacen("99 level-idx", "96 level-idx", 1),
            wide.replace("AV1/90000", "H265/90000"),
            wide.replace("AV1/90000", "AV1/8000"),
            wide.replace("video 9", "video 0"),
            wide.replace("a=recvonly", "a=sendonly"),
            wide.replace("m=video", "m=audio"),
            format!("m=video 9 UDP/TLS/RTP/SAVPF 96\r\n{wide}"),
            format!("{wide}a=rtpmap:99 H264/90000\r\n"),
            format!("{wide}a=fmtp:99\r\n"),
            format!("{wide}a=fmtp:99 level-idx=12\r\n"),
            format!("{wide}a=framerate:30\r\n"),
            format!("{wide}a=rid:1 recv max-width=4096\r\n"),
            format!("b=TIAS:8000000\r\n{wide}"),
            wide.replace("UDP/TLS/RTP/SAVPF", "UDP"),
            wide.replace("SAVPF 99", "SAVPF 99 99"),
        ] {
            assert!(!native_wide(&bad, Codec::Av1, 99), "{bad}");
        }
        assert!(!native_wide(&wide, Codec::H265, 99));
        assert!(!native_wide(
            &answer(96, "H264", "profile-level-id=42e034"),
            Codec::H264,
            96
        ));
    }

    #[test]
    fn incomplete_conflicting_and_restrictive_formats_keep_the_legacy_size() {
        for format in [
            "level-idx=12",
            "profile=0",
            "level-idx=31",
            "level-idx=24",
            "level-idx=+13",
            "level-idx=13; LEVEL-IDX=13",
            "level-idx=13; profile=1",
            "level-idx=13; max-width=5119",
            "level-idx=13; max-height=1439",
            "level-idx=13; max-fs=7372799",
            "level-idx=13; max-fps=59",
            "level-idx=13; max-pps=442367999",
            "level-idx=13; max-bpp=0.01",
            "level-idx=13; max-br=39999999",
        ] {
            assert!(
                !native_wide(&answer(99, "AV1", format), Codec::Av1, 99),
                "{format}"
            );
        }
        for format in [
            "level-id=150",
            "level-id=156",
            "level-id=153;max-recv-level-id=150",
            "level-id=150;max-recv-level-id=152",
            "level-id=153;profile-id=2",
            "level-id=153;tx-mode=MRST",
            "level-id=153;max-fps=5999",
            "level-id=153;max-lps=7372799",
            "level-id=153;max-lsr=442367999",
        ] {
            assert!(
                !native_wide(&answer(98, "H265", format), Codec::H265, 98),
                "{format}"
            );
        }
    }

    #[test]
    fn a_payload_type_names_its_codec() {
        for codec in ALL {
            let parameters = parameters(codec, true);
            assert_eq!(from_payload_type(parameters.payload_type), Some(codec));
        }
        assert_eq!(from_payload_type(111), None);
    }
}
