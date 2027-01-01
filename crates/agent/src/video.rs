//! Frames as RTP packets.

#[path = "video/queue.rs"]
mod queue;

use crate::{
    codec::{CLOCK, payloader},
    screen::Shown,
};
use bytes::Bytes;
pub(crate) use queue::Next;
pub use queue::{Feed, Frames, channel};
use rtc::rtp::{
    Packet,
    extension::{HeaderExtension, playout_delay_extension::PlayoutDelayExtension},
    header::Header,
    packetizer::Payloader,
};
use source::Codec;
use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until, timeout},
};
use webrtc::{
    error::{Error, Result},
    media_stream::track_local::static_rtp::TrackLocalStaticRTP,
};

/// The largest payload of a packet.
pub(super) const FRAGMENT: usize = 1200;
/// Packets sent together when a frame is spread out.
const BUNCH: usize = 4;
/// The last packet goes out again after these pauses. A viewer notices a missing packet only when
/// a later one arrives, and after the last frame of a change nothing else comes.
const REMIND: [Duration; 2] = [Duration::from_millis(60), Duration::from_millis(400)];

/// Chrome asks for a keyframe when it has had no frame for three seconds, also when the screen just
/// did not change. It asks again three seconds after that keyframe, and so on for ever.
const WAITED: Duration = Duration::from_millis(2500);

/// Whether the viewer has all of the last frame, which tells that question from a real one.
#[derive(Debug, Default)]
pub struct Delivery {
    last: Mutex<Option<LastFrame>>,
    frames: AtomicU64,
    /// The most recent independent picture started, plus one (zero means none).
    key_stamp: AtomicU64,
}

#[derive(Debug)]
struct LastFrame {
    /// Its last packet.
    number: u16,
    sent: Instant,
    arrived: bool,
    /// A report since then told of lost packets.
    lost: bool,
}

impl Delivery {
    fn lock(&self) -> MutexGuard<'_, Option<LastFrame>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sending(&self) {
        *self.lock() = None;
    }

    fn key_started(&self, timestamp: u32) {
        self.key_stamp
            .store(u64::from(timestamp) + 1, Ordering::Relaxed);
    }

    /// A retransmission after a newer keyframe would only hold up the new picture.
    /// The timestamps wrap but the retransmit buffer spans far less than half a clock.
    pub fn superseded(&self, timestamp: u32) -> bool {
        let stamp = self.key_stamp.load(Ordering::Relaxed);
        stamp != 0 && (timestamp.wrapping_sub((stamp - 1) as u32) as i32) < 0
    }

    /// How many frames have gone out.
    #[cfg(target_os = "linux")]
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    fn sent(&self, number: u16, now: Instant) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        *self.lock() = Some(LastFrame {
            number,
            sent: now,
            arrived: false,
            lost: false,
        });
    }

    /// The viewer reported the highest number it has and the share of packets it misses.
    pub fn reported(&self, highest: u32, lost: u8) {
        if let Some(last) = self.lock().as_mut() {
            last.arrived |= highest as u16 == last.number;
            last.lost |= lost > 0;
        }
    }

    /// Whether the viewer has the picture as it is and only wonders why no other comes.
    pub fn is_complete(&self, now: Instant) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|last| last.arrived && !last.lost && now - last.sent >= WAITED)
    }
}

pub struct Stream {
    pub track: Arc<TrackLocalStaticRTP>,
    pub delivery: Arc<Delivery>,
    pub ssrc: u32,
    /// The codecs of the answer and their payload types.
    pub payloads: Vec<(Codec, u8)>,
    /// Asks the browser to show each frame as soon as it has it. The library leaves this out of the
    /// packets when the answer did not take it.
    pub no_delay: bool,
}

impl Stream {
    async fn write(&self, packet: Packet) -> Result<()> {
        const NO_DELAY: HeaderExtension = HeaderExtension::PlayoutDelay(PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 0,
        });
        let extensions: &[HeaderExtension] = if self.no_delay { &[NO_DELAY] } else { &[] };
        let sent = self.track.write_rtp_with_extensions(packet, extensions);
        sent.await
    }
}

/// The most bits a second a frame leaves at. `None` sends its packets at once.
pub type Pace = watch::Receiver<Option<u32>>;

pub async fn send(stream: Stream, mut frames: Frames, pace: Pace) -> Result<()> {
    let mut packets = Packets::new(&stream);
    let mut reminders = REMIND.iter();
    let mut last = None;
    loop {
        let shown = match (&last, reminders.as_slice().first()) {
            (Some(packet), Some(pause)) => match timeout(*pause, frames.next()).await {
                Ok(shown) => shown,
                Err(_) => {
                    reminders.next();
                    stream.write(Packet::clone(packet)).await?;
                    continue;
                }
            },
            _ => frames.next().await,
        };
        let shown = match shown {
            None => return Ok(()),
            Some(Next::Reset) => {
                last = None;
                stream.delivery.sending();
                continue;
            }
            Some(Next::Frame(shown)) => shown,
        };
        let batch = packets.of(&shown)?;
        if batch.is_empty() {
            continue;
        }
        last = batch.last().cloned();
        reminders = REMIND.iter();
        stream.delivery.sending();
        if shown.frame.keyframe {
            stream.delivery.key_started(batch[0].header.timestamp);
        }
        leave(&stream, batch, &pace).await?;
        if let Some(packet) = &last {
            let number = packet.header.sequence_number;
            stream.delivery.sent(number, Instant::now());
        }
    }
}

async fn leave(stream: &Stream, batch: Vec<Packet>, pace: &Pace) -> Result<()> {
    let mut due = Instant::now();
    let mut bytes = 0;
    for (i, packet) in batch.into_iter().enumerate() {
        if i > 0 && i % BUNCH == 0 {
            // Recheck the link during a large frame. Use deadlines so late wake-ups
            // do not accumulate, but never repay a long stall with a burst.
            let bits = *pace.borrow();
            if let Some(bits) = bits {
                let cost = Duration::from_secs_f64(bytes as f64 * 8.0 / f64::from(bits.max(1)));
                due = (due + cost).max(Instant::now());
                sleep_until(due).await;
            }
            bytes = 0;
        }
        bytes += packet.payload.len();
        stream.write(packet).await?;
    }
    Ok(())
}

struct Packets {
    payloads: Vec<(Codec, u8)>,
    header: Header,
    current: Option<Current>,
}

/// The source whose frames go out now.
struct Current {
    source: u32,
    payloader: Box<dyn Payloader>,
    /// Its first frame: that frame's time on the source's clock, on ours, and in the stream.
    from: (u64, Instant, u32),
}

impl Packets {
    fn new(stream: &Stream) -> Self {
        Self {
            payloads: stream.payloads.clone(),
            header: Header {
                version: 2,
                ssrc: stream.ssrc,
                // Both begin anywhere but at nought.
                sequence_number: stream.ssrc as u16,
                timestamp: stream.ssrc.rotate_left(16),
                ..Header::default()
            },
            current: None,
        }
    }

    /// The frame's packets: none for a source that has been replaced, or that has not yet sent a
    /// picture a decoder can begin with.
    fn of(&mut self, shown: &Shown) -> Result<Vec<Packet>> {
        let known = self.current.as_ref().map(|current| current.source);
        if known.is_none_or(|known| shown.source > known) {
            if !shown.frame.keyframe {
                return Ok(Vec::new());
            }
            self.change_to(shown)?;
        }
        let Some(current) = self.current.as_mut().filter(|c| c.source == shown.source) else {
            return Ok(Vec::new());
        };
        let (at, _, stamp) = current.from;
        self.header.timestamp = stamp.wrapping_add(ticks(shown.frame.at.saturating_sub(at)));
        let data = Bytes::copy_from_slice(&shown.frame.data);
        let mut packets: Vec<Packet> = current
            .payloader
            .payload(FRAGMENT, &data)?
            .into_iter()
            .map(|payload| {
                self.header.sequence_number = self.header.sequence_number.wrapping_add(1);
                Packet {
                    header: self.header.clone(),
                    payload,
                }
            })
            .collect();
        if let Some(last) = packets.last_mut() {
            last.header.marker = true;
        }
        Ok(packets)
    }

    /// The new source's clock has nothing to do with the old one's: go on by the time that passed.
    fn change_to(&mut self, shown: &Shown) -> Result<()> {
        let (_, payload_type) = self
            .payloads
            .iter()
            .find(|(codec, _)| *codec == shown.codec)
            .ok_or(Error::ErrCodecNotFound)?;
        self.header.payload_type = *payload_type;
        let now = Instant::now();
        let stamp = match &self.current {
            None => self.header.timestamp,
            Some(Current {
                from: (_, began, stamp),
                ..
            }) => {
                let passed = ticks((now - *began).as_micros() as u64);
                stamp.wrapping_add(passed)
            }
        };
        self.current = Some(Current {
            source: shown.source,
            payloader: payloader(shown.codec),
            from: (shown.frame.at, now, stamp),
        });
        Ok(())
    }
}

fn ticks(microseconds: u64) -> u32 {
    (u128::from(microseconds) * u128::from(CLOCK) / 1_000_000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtc::media_stream::MediaStreamTrack;
    use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
    use source::Frame;

    fn packets() -> Packets {
        let track = MediaStreamTrack::new(
            "s".into(),
            "t".into(),
            "l".into(),
            RtpCodecKind::Video,
            vec![],
        );
        Packets::new(&Stream {
            track: Arc::new(TrackLocalStaticRTP::new(track)),
            delivery: Arc::default(),
            ssrc: 0xffff_ffff,
            payloads: vec![(Codec::H265, 98), (Codec::H264, 96)],
            no_delay: false,
        })
    }

    pub(super) fn shown(source: u32, keyframe: bool, at: u64) -> Shown {
        let mut data = vec![0, 0, 0, 1, 0x65];
        data.resize(5000, 7);
        Shown {
            source,
            codec: Codec::H264,
            frame: Frame { keyframe, at, data },
        }
    }

    #[test]
    fn only_repair_packets_before_the_latest_keyframe_are_obsolete_even_across_wrap() {
        let delivery = Delivery::default();
        assert!(!delivery.superseded(u32::MAX));
        delivery.key_started(u32::MAX);
        assert!(delivery.superseded(u32::MAX - 1));
        assert!(!delivery.superseded(u32::MAX));
        assert!(!delivery.superseded(0));
        delivery.key_started(0);
        assert!(delivery.superseded(u32::MAX));
        assert!(!delivery.superseded(0));
        assert!(!delivery.superseded(1));
    }

    #[tokio::test]
    async fn dropping_a_chain_does_not_leave_holes_in_the_rtp_sequence() {
        let mut packetizer = packets();
        let (feed, mut frames) = channel(crate::Priority::Balanced);
        let (tx, _rx) = std::sync::mpsc::channel();
        let commands = Arc::new(tx);
        feed.select(1, Arc::downgrade(&commands));
        let first = packetizer.of(&shown(1, true, 0)).unwrap();
        for at in 1..=3 {
            feed.push(shown(1, false, at * 10_000));
        }
        feed.push(shown(1, true, 50_000));
        assert!(matches!(frames.next().await, Some(Next::Reset)));
        let Some(Next::Frame(next)) = frames.next().await else {
            panic!("missing recovery picture")
        };
        assert!(next.frame.keyframe);
        let recovered = packetizer.of(&next).unwrap();
        let before = &first.last().unwrap().header;
        let after = &recovered[0].header;
        assert_eq!(
            after.sequence_number,
            before.sequence_number.wrapping_add(1)
        );
        assert_eq!(after.timestamp.wrapping_sub(before.timestamp), 4500);
        assert!(recovered.last().unwrap().header.marker);
    }

    #[test]
    fn a_viewer_that_has_everything_is_told_from_one_that_does_not() {
        let start = Instant::now();
        let later = start + Duration::from_secs(3);
        let delivery = Delivery::default();
        assert!(!delivery.is_complete(later), "nothing was sent");
        delivery.sent(7, start);
        assert!(!delivery.is_complete(later), "no report yet");
        delivery.reported(0x0003_0006, 0);
        assert!(!delivery.is_complete(later), "the last packet is missing");
        delivery.reported(0x0003_0007, 0);
        assert!(delivery.is_complete(later));
        assert!(
            !delivery.is_complete(start + Duration::from_secs(1)),
            "too early"
        );
        delivery.reported(0x0003_0007, 12);
        delivery.reported(0x0003_0007, 0);
        assert!(!delivery.is_complete(later), "one in the middle was lost");
        delivery.sent(9, start);
        delivery.reported(0x0003_0009, 0);
        delivery.sending();
        assert!(!delivery.is_complete(later), "the next is on its way");
    }

    #[test]
    fn a_frame_becomes_numbered_packets_with_one_marker() {
        let mut packets = packets();
        let first = packets.of(&shown(1, true, 5_000_000)).unwrap();
        assert_eq!(first.len(), 5);
        assert!(first.iter().all(|p| p.payload.len() <= FRAGMENT));
        assert!(first.iter().all(|p| p.header.payload_type == 96));
        let markers: Vec<bool> = first.iter().map(|p| p.header.marker).collect();
        assert_eq!(markers, [false, false, false, false, true]);
        let second = packets.of(&shown(1, false, 6_000_000)).unwrap();
        let numbers: Vec<u16> = first
            .iter()
            .chain(&second)
            .map(|p| p.header.sequence_number)
            .collect();
        assert_eq!(numbers, (0..10).collect::<Vec<u16>>(), "wraps");
        assert_eq!(
            second[0].header.timestamp,
            first[0].header.timestamp.wrapping_add(90_000)
        );
    }

    #[test]
    fn a_new_source_takes_over_with_its_first_keyframe() {
        let mut packets = packets();
        let first = packets.of(&shown(1, true, 9_000_000)).unwrap();
        assert!(packets.of(&shown(2, false, 0)).unwrap().is_empty());
        assert_eq!(packets.of(&shown(1, false, 9_000_000)).unwrap().len(), 5);
        let taken = packets.of(&shown(2, true, 0)).unwrap();
        let ahead = taken[0]
            .header
            .timestamp
            .wrapping_sub(first[0].header.timestamp);
        assert!(ahead < 90_000, "the clock went on: {ahead}");
        assert!(packets.of(&shown(1, true, 9_100_000)).unwrap().is_empty());
    }
}
