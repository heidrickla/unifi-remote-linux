//! How much video to send: raised while the network is calm, lowered when it shows trouble.

use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

/// Bits per second.
const START: u32 = 4_000_000;
const CEILING: u32 = 8_000_000;
const FLOOR: u32 = 100_000;
const FRAME_RATE: u32 = 30;

const LOSS_BAD: f64 = 0.05;
const LOSS_FINE: f64 = 0.02;
/// A round trip this much above the lowest of the last minute means that a queue has grown.
const DELAY_BAD: Duration = Duration::from_millis(200);
const REMEMBERED: Duration = Duration::from_secs(60);
/// Trouble must last this long before it counts, and calm this long.
const TROUBLE: Duration = Duration::from_millis(500);
const CALM: Duration = Duration::from_secs(5);
const CUT_EVERY: Duration = Duration::from_secs(1);
/// How near to trouble a falling estimate must come to be believed.
const AGREES: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub bitrate: u32,
    pub frame_rate: u32,
}

#[derive(Debug)]
pub struct Rate {
    bitrate: u32,
    ceiling: u32,
    /// What the person at this computer allows at most.
    limit: u32,
    frame_rate: u32,
    round_trips: VecDeque<(Instant, Duration)>,
    trouble_since: Option<Instant>,
    calm_since: Option<Instant>,
    last_cut: Option<Instant>,
    last_trouble: Option<Instant>,
    /// The browser's last estimate, and the ceiling that a fall of it set.
    estimate: Option<u32>,
    estimate_ceiling: Option<u32>,
    /// What the arrival times of our packets show, once the viewer reports them. It then leads
    /// alone, since it knows of losses too.
    measured: Option<u32>,
    told: Target,
}

impl Rate {
    pub fn new() -> Self {
        Self {
            bitrate: START,
            ceiling: CEILING,
            limit: u32::MAX,
            frame_rate: FRAME_RATE,
            round_trips: VecDeque::new(),
            trouble_since: None,
            calm_since: None,
            last_cut: None,
            last_trouble: None,
            estimate: None,
            estimate_ceiling: None,
            measured: None,
            told: Target {
                bitrate: START,
                frame_rate: FRAME_RATE,
            },
        }
    }

    /// The viewer's own limits.
    pub fn quality(&mut self, max_bitrate: u32, max_frame_rate: u32) {
        self.ceiling = max_bitrate;
        self.frame_rate = max_frame_rate;
    }

    pub fn limit(&mut self, most: Option<u32>) {
        self.limit = most.unwrap_or(u32::MAX);
    }

    /// One receiver report.
    pub fn report(&mut self, now: Instant, lost: f64, round_trip: Option<Duration>) {
        let delayed = round_trip.is_some_and(|trip| self.is_delayed(now, trip));
        let trouble = lost >= LOSS_BAD || delayed;
        let calm = lost <= LOSS_FINE && !delayed;
        if trouble {
            self.last_trouble = Some(now);
            let since = *self.trouble_since.get_or_insert(now);
            let rested = self.last_cut.is_none_or(|cut| now - cut >= CUT_EVERY);
            if now - since >= TROUBLE && rested {
                self.bitrate = self.limited(f64::from(self.bitrate) * 0.8);
                self.last_cut = Some(now);
            }
        } else {
            self.trouble_since = None;
        }
        if calm {
            let since = *self.calm_since.get_or_insert(now);
            if now - since >= CALM {
                self.bitrate = self.limited(f64::from(self.bitrate) * 1.08);
                self.calm_since = Some(now);
            }
        } else {
            self.calm_since = None;
        }
    }

    fn is_delayed(&mut self, now: Instant, trip: Duration) -> bool {
        while self
            .round_trips
            .front()
            .is_some_and(|(at, _)| now - *at > REMEMBERED)
        {
            self.round_trips.pop_front();
        }
        let lowest = self.round_trips.iter().map(|(_, trip)| *trip).min();
        self.round_trips.push_back((now, trip));
        lowest.is_some_and(|lowest| trip >= lowest + DELAY_BAD)
    }

    /// The browser's own estimate, when it sends one. Only a fall that agrees with other signs of
    /// trouble says anything: a still screen makes it fall as well.
    pub fn estimate(&mut self, now: Instant, bitrate: u32) {
        let last = self.estimate.replace(bitrate);
        let share = |of: u32, percent: u64| (u64::from(of) * percent / 100) as u32;
        let fell = last.is_some_and(|last| bitrate < share(last, 90));
        if fell && self.last_trouble.is_some_and(|at| now - at <= AGREES) {
            self.estimate_ceiling = Some(share(bitrate, 85));
        } else if last.is_some_and(|last| bitrate > last) {
            self.estimate_ceiling = None;
        }
    }

    /// The bandwidth that arrival times show.
    pub fn measured(&mut self, bitrate: u32) {
        self.measured = Some(bitrate);
    }

    fn limited(&self, bitrate: f64) -> u32 {
        (bitrate as u32)
            .max(FLOOR)
            .min(self.ceiling)
            .min(self.limit)
    }

    pub fn target(&self) -> Target {
        let led = self.measured.unwrap_or_else(|| {
            let most = self.estimate_ceiling.unwrap_or(u32::MAX);
            self.bitrate.min(most)
        });
        let bitrate = self.limited(f64::from(led));
        let frame_rate = match bitrate {
            2_000_000.. => 60,
            1_000_000.. => 15,
            _ => 10,
        };
        Target {
            bitrate,
            frame_rate: self.frame_rate.min(frame_rate),
        }
    }

    /// The target, when it differs enough from the last one told to be worth telling.
    pub fn news(&mut self) -> Option<Target> {
        let target = self.target();
        let near = target.bitrate.abs_diff(self.told.bitrate) < self.told.bitrate / 20;
        let at_ceiling = target.bitrate == self.ceiling && self.told.bitrate != self.ceiling;
        if target == self.told || (near && !at_ceiling && target.frame_rate == self.told.frame_rate)
        {
            return None;
        }
        self.told = target;
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reports of one kind, one every half second.
    struct Network {
        rate: Rate,
        now: Instant,
    }

    impl Network {
        fn new() -> Self {
            Self {
                rate: Rate::new(),
                now: Instant::now(),
            }
        }

        fn run(&mut self, seconds: f64, lost: f64, trip: u64) -> u32 {
            for _ in 0..(seconds * 2.0) as u32 {
                self.now += Duration::from_millis(500);
                let trip = Some(Duration::from_millis(trip));
                self.rate.report(self.now, lost, trip);
            }
            self.rate.target().bitrate
        }
    }

    #[test]
    fn calm_raises_it_every_five_seconds() {
        let mut network = Network::new();
        assert_eq!(network.run(5.0, 0.0, 40), 4_000_000);
        assert_eq!(network.run(0.5, 0.02, 40), 4_320_000);
        assert_eq!(network.run(4.5, 0.0, 40), 4_320_000);
        assert_eq!(network.run(0.5, 0.0, 40), 4_665_600);
        assert_eq!(network.run(60.0, 0.0, 40), 8_000_000);
    }

    #[test]
    fn a_little_loss_changes_nothing() {
        let mut network = Network::new();
        assert_eq!(network.run(30.0, 0.04, 40), 4_000_000);
    }

    #[test]
    fn loss_that_lasts_cuts_it_once_a_second() {
        let mut network = Network::new();
        assert_eq!(
            network.run(0.5, 0.05, 40),
            4_000_000,
            "one report is not enough"
        );
        assert_eq!(network.run(0.5, 0.05, 40), 3_200_000);
        assert_eq!(network.run(0.5, 0.05, 40), 3_200_000);
        assert_eq!(network.run(0.5, 0.05, 40), 2_560_000);
        assert_eq!(network.run(60.0, 1.0, 40), FLOOR);
    }

    #[test]
    fn a_grown_queue_cuts_it_without_any_loss() {
        let mut network = Network::new();
        network.run(2.0, 0.0, 40);
        assert_eq!(network.run(3.0, 0.0, 239), 4_000_000);
        assert_eq!(network.run(1.0, 0.0, 240), 3_200_000);
        // After a minute the longer way is simply how long the way is.
        network.run(62.0, 0.03, 240);
        let settled = network.rate.target().bitrate;
        assert_eq!(network.run(4.0, 0.03, 240), settled);
    }

    #[test]
    fn a_falling_estimate_counts_only_with_other_trouble() {
        let mut network = Network::new();
        network.rate.estimate(network.now, 3_000_000);
        network.rate.estimate(network.now, 1_000_000);
        assert_eq!(network.rate.target().bitrate, 4_000_000);
        network.run(0.5, 0.1, 40);
        network.rate.estimate(network.now, 800_000);
        assert_eq!(network.rate.target().bitrate, 680_000);
        network.rate.estimate(network.now, 900_000);
        assert_eq!(network.rate.target().bitrate, 4_000_000);
    }

    #[test]
    fn a_slow_link_gets_fewer_frames() {
        let mut rate = Rate::new();
        for (ceiling, frames) in [
            (2_000_000, 30),
            (1_999_999, 15),
            (1_000_000, 15),
            (999_999, 10),
        ] {
            rate.quality(ceiling, 30);
            assert_eq!(rate.target().frame_rate, frames, "{ceiling}");
        }
        rate.quality(50_000_000, 60);
        assert_eq!(rate.target().frame_rate, 60);
        rate.quality(50_000_000, 5);
        assert_eq!(rate.target().frame_rate, 5);
    }

    #[test]
    fn measured_bandwidth_leads_alone() {
        let mut network = Network::new();
        network.rate.measured(1_500_000);
        assert_eq!(network.run(10.0, 0.0, 40), 1_500_000);
        network.rate.measured(40_000_000);
        assert_eq!(network.rate.target().bitrate, 8_000_000);
    }

    #[test]
    fn the_persons_own_limit_holds_against_the_viewers() {
        let mut rate = Rate::new();
        rate.quality(50_000_000, 60);
        rate.limit(Some(1_500_000));
        assert_eq!(rate.target().bitrate, 1_500_000);
        rate.measured(20_000_000);
        assert_eq!(rate.news().map(|t| t.bitrate), Some(1_500_000));
        rate.limit(None);
        assert_eq!(rate.target().bitrate, 20_000_000);
    }

    #[test]
    fn small_changes_are_not_news() {
        let mut rate = Rate::new();
        assert_eq!(rate.news(), None);
        rate.measured(4_100_000);
        assert_eq!(rate.news(), None);
        rate.measured(4_300_000);
        assert_eq!(rate.news().map(|t| t.bitrate), Some(4_300_000));
        rate.quality(4_250_000, 30);
        assert_eq!(rate.news().map(|t| t.bitrate), Some(4_250_000));
        assert_eq!(rate.news(), None);
    }
}
