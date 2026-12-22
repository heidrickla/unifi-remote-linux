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

    #[test]
    fn a_payload_type_names_its_codec() {
        for codec in ALL {
            let parameters = parameters(codec, true);
            assert_eq!(from_payload_type(parameters.payload_type), Some(codec));
        }
        assert_eq!(from_payload_type(111), None);
    }
}
