//! When the next picture goes to the encoder, and how large it is.

use source::SHOW_AGAIN;
use std::time::{Duration, Instant};

/// The largest picture encoded, on its long and short side.
const LARGEST: (u32, u32) = (3840, 2160);
/// NVENC's AV1 refuses anything smaller, and no window is.
const SMALLEST: (u32, u32) = (192, 128);

/// The size to encode a `screen` at for a viewer's window: never enlarged, the same shape, even.
pub fn fit(screen: (u32, u32), viewport: Option<(u32, u32)>) -> (u32, u32) {
    let largest = if screen.0 >= screen.1 {
        LARGEST
    } else {
        (LARGEST.1, LARGEST.0)
    };
    let mut scale = 1f64;
    for limit in [Some(largest), viewport.filter(|v| v.0 > 0 && v.1 > 0)]
        .into_iter()
        .flatten()
    {
        scale = scale
            .min(f64::from(limit.0) / f64::from(screen.0.max(1)))
            .min(f64::from(limit.1) / f64::from(screen.1.max(1)));
    }
    let side = |length: u32, least: u32| {
        let even = (f64::from(length) * scale / 2.0).round() as u32 * 2;
        even.max(least)
    };
    (side(screen.0, SMALLEST.0), side(screen.1, SMALLEST.1))
}

/// After a change the same picture is encoded again for a while, because one frame's share of the
/// bitrate leaves a page that changed whole blurred, and nothing else would ever sharpen it.
const SHARPEN_FOR: Duration = Duration::from_secs(1);
/// It starts only once the screen rests: while it moves, a repeated picture would hold up the next.
const RESTS_AFTER: Duration = Duration::from_millis(100);

/// Decides when a picture goes to the encoder, new ones and repeated ones.
pub struct Turns {
    new: Pace,
    again: Pace,
    budget: Budget,
    changed: Option<Instant>,
    /// When the last picture went, new or repeated.
    last: Option<Instant>,
    /// When the picture not sent yet came.
    came: Option<Instant>,
}

impl Turns {
    pub fn new((bitrate, frame_rate): (u32, u32)) -> Self {
        Self {
            new: Pace::new(frame_rate),
            again: Pace::new(frame_rate),
            budget: Budget {
                bitrate,
                over: 0.0,
                counted: None,
            },
            changed: None,
            last: None,
            came: None,
        }
    }

    /// A new picture came at `now` and takes the place of one not sent yet.
    pub fn came(&mut self, now: Instant) {
        self.came = Some(now);
    }

    pub fn set_target(&mut self, (bitrate, frame_rate): (u32, u32), now: Instant) {
        self.budget.spend(0, now);
        self.budget.bitrate = bitrate;
        // What was made at a higher bitrate must not hold up pictures at a lower one.
        self.budget.over = self.budget.over.min(f64::from(bitrate));
        let pace = Pace::new(frame_rate);
        if pace.interval != self.new.interval {
            self.new = pace;
            self.again = Pace::new(frame_rate);
        }
    }

    /// The encoder made a frame of this many bytes.
    pub fn made(&mut self, bytes: usize, now: Instant) {
        self.budget.spend(bytes, now);
    }

    /// How long until the picture may go; zero means now, `None` that there is none to repeat.
    pub fn wait(&self, new: bool, now: Instant) -> Option<Duration> {
        let saving = self.budget.wait(now);
        if new {
            return Some(self.new.wait(now).max(saving));
        }
        let rests = self.changed? + RESTS_AFTER;
        let due = if now < rests + SHARPEN_FOR {
            rests
        } else {
            self.last? + SHOW_AGAIN
        };
        Some(
            self.again
                .wait(now)
                .max(saving)
                .max(due.saturating_duration_since(now)),
        )
    }

    /// The picture went at `now`.
    pub fn sent(&mut self, new: bool, now: Instant) {
        self.last = Some(now);
        if new {
            let waited = self
                .came
                .take()
                .map(|came| now.saturating_duration_since(came));
            self.new.sent(now, waited.unwrap_or_default());
            self.changed = Some(now);
        } else {
            self.again.sent(now, Duration::ZERO);
        }
    }
}

/// Holds pictures back while an encoder is further over the bitrate than it makes up for in a second.
/// OpenH264 needs that: it keeps to a bitrate only if it may drop pictures by itself.
struct Budget {
    bitrate: u32,
    /// Bits made beyond the bitrate, as of `counted`.
    over: f64,
    counted: Option<Instant>,
}

impl Budget {
    fn over(&self, now: Instant) -> f64 {
        let passed = self
            .counted
            .map(|counted| now.saturating_duration_since(counted));
        let paid = passed.unwrap_or_default().as_secs_f64() * f64::from(self.bitrate);
        (self.over - paid).max(0.0)
    }

    fn spend(&mut self, bytes: usize, now: Instant) {
        self.over = self.over(now) + bytes as f64 * 8.0;
        self.counted = Some(now);
    }

    fn wait(&self, now: Instant) -> Duration {
        let seconds = self.over(now) / f64::from(self.bitrate.max(1)) - 1.0;
        Duration::from_secs_f64(seconds.clamp(0.0, 1.0))
    }
}

/// Spaces pictures out to a frame rate without letting the average exceed it.
struct Pace {
    interval: Duration,
    due: Option<Instant>,
}

impl Pace {
    fn new(frame_rate: u32) -> Self {
        Self {
            interval: Duration::from_secs(1) / frame_rate.clamp(1, 60),
            due: None,
        }
    }

    /// How long until a picture may go; zero means now. A picture up to an eighth of an interval early
    /// goes, or a screen refreshing at just twice the rate would lose every other turn to jitter.
    fn wait(&self, now: Instant) -> Duration {
        let Some(due) = self.due else {
            return Duration::ZERO;
        };
        let left = due.saturating_duration_since(now);
        if left <= self.interval / 8 {
            Duration::ZERO
        } else {
            left
        }
    }

    /// A picture that had waited for `waited` went at `now`.
    fn sent(&mut self, now: Instant, waited: Duration) {
        // Behind schedule there is nothing to catch up on: the next interval starts now.
        let from = self.due.filter(|due| *due > now).unwrap_or(now);
        // Turns that fall between two pictures of the screen would hold up every one of them for good,
        // so they move a little towards the moment pictures come.
        self.due = Some(from + self.interval - waited.min(self.interval) / 16);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fits_the_window_and_the_limit() {
        assert_eq!(fit((1920, 1080), None), (1920, 1080));
        assert_eq!(fit((1920, 1080), Some((0, 0))), (1920, 1080));
        assert_eq!(fit((1920, 1080), Some((4000, 4000))), (1920, 1080));
        assert_eq!(fit((3840, 2160), Some((1280, 1000))), (1280, 720));
        assert_eq!(fit((5120, 1440), None), (3840, 1080));
        assert_eq!(fit((2160, 3840), None), (2160, 3840));
        assert_eq!(fit((1366, 768), Some((1001, 5000))), (1002, 562));
        assert_eq!(fit((1920, 1080), Some((10, 10))), (192, 128));
    }

    #[test]
    fn half_the_screens_rate_takes_every_other_picture() {
        let start = Instant::now();
        let mut pace = Pace::new(30);
        let mut sent = 0;
        for tick in 0..600u32 {
            // 60 Hz with a millisecond of jitter either way.
            let jitter = u64::from(tick * 7 % 3) * 1000;
            let now = start + Duration::from_micros(u64::from(tick) * 16_667 + jitter);
            if pace.wait(now).is_zero() {
                pace.sent(now, Duration::ZERO);
                sent += 1;
            }
        }
        assert!((299..=301).contains(&sent), "{sent}");
    }

    #[test]
    fn one_late_picture_does_not_delay_the_rest_for_good() {
        let start = Instant::now();
        for (frame_rate, ticks) in [(60, 1u32), (30, 2)] {
            let mut turns = Turns::new((4_000_000, frame_rate));
            let mut waits = Vec::new();
            for tick in 0..600u32 {
                let late = if tick == 0 { 12_000 } else { 0 };
                let came = start + Duration::from_micros(u64::from(tick) * 16_667 + late);
                turns.came(came);
                let next = start + Duration::from_micros(u64::from(tick + 1) * 16_667);
                let goes = came + turns.wait(true, came).unwrap_or_default();
                if goes < next {
                    turns.sent(true, goes);
                    waits.push(goes - came);
                }
            }
            assert!(waits.len() as u32 * ticks <= 604, "{}", waits.len());
            let last = waits[waits.len() / 2..].iter().max().copied();
            assert!(last < Some(Duration::from_millis(3)), "{last:?}");
        }
    }

    #[test]
    fn an_encoder_that_makes_too_much_gets_fewer_pictures() {
        let start = Instant::now();
        for (bytes, expected) in [(4_000, 295..=301), (20_000, 65..=75)] {
            let mut turns = Turns::new((1_000_000, 30));
            let mut now = start;
            let mut sent = 0;
            while now < start + Duration::from_secs(10) {
                turns.sent(true, now);
                turns.made(bytes, now);
                sent += 1;
                now += turns.wait(true, now).unwrap_or_default();
                now += turns.wait(true, now).unwrap_or_default();
            }
            assert!(expected.contains(&sent), "{sent}");
        }
    }

    #[test]
    fn a_picture_is_repeated_only_once_the_screen_rests() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut turns = Turns::new((4_000_000, 10));
        assert_eq!(turns.wait(false, start), None);
        turns.sent(true, start);
        assert_eq!(turns.wait(false, at(40)), Some(Duration::from_millis(60)));
        assert_eq!(turns.wait(false, at(100)), Some(Duration::ZERO));
        turns.sent(false, at(100));
        // The repeated one does not hold up a new one.
        assert_eq!(turns.wait(true, at(101)), Some(Duration::ZERO));
        assert_eq!(turns.wait(false, at(150)), Some(Duration::from_millis(50)));
        // Sharp by now. From here on it goes only so that the viewer's page does not give up.
        turns.sent(false, at(1200));
        assert_eq!(
            turns.wait(false, at(1250)),
            Some(Duration::from_millis(150))
        );
        assert_eq!(turns.wait(false, at(1400)), Some(Duration::ZERO));
        turns.sent(false, at(1400));
        assert_eq!(
            turns.wait(false, at(1500)),
            Some(Duration::from_millis(100))
        );
    }

    #[test]
    fn a_picture_after_a_pause_goes_at_once() {
        let start = Instant::now();
        let mut pace = Pace::new(10);
        assert_eq!(pace.wait(start), Duration::ZERO);
        pace.sent(start, Duration::ZERO);
        assert_eq!(
            pace.wait(start + Duration::from_millis(40)),
            Duration::from_millis(60)
        );
        let later = start + Duration::from_secs(5);
        assert_eq!(pace.wait(later), Duration::ZERO);
        pace.sent(later, Duration::ZERO);
        assert_eq!(pace.wait(later), Duration::from_millis(100));
    }
}
