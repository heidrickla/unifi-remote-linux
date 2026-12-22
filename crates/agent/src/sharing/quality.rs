//! The four steps of quality, and what the viewer reports. See the specification.

use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

/// The viewer's own words are never longer.
const MAX_REPORT: usize = 4096;
/// After a change the reports tell of the old picture for a while.
const SETTLE: Duration = Duration::from_secs(3);
const GOOD_FOR: Duration = Duration::from_secs(10);
const AFTER_WORSE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tier {
    pub name: &'static str,
    pub frame_rate: u32,
    pub bitrate: u32,
}

const TIERS: [Tier; 4] = [
    tier("1080p60", 60, 8_000_000),
    tier("1080p30", 30, 5_000_000),
    tier("1080p15", 15, 2_000_000),
    tier("1080p10", 10, 1_000_000),
];

const fn tier(name: &'static str, frame_rate: u32, bitrate: u32) -> Tier {
    Tier {
        name,
        frame_rate,
        bitrate,
    }
}

impl Tier {
    pub fn message(self) -> Value {
        json!({"type": "qualityChange", "tier": self.name, "fps": self.frame_rate,
            "bitrate": self.bitrate})
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Report {
    measured_fps: f64,
    expected_fps: f64,
    /// Pictures that wait to be decoded.
    decode_queue_size: f64,
    avg_inter_frame_ms: f64,
    packet_loss_pct: f64,
}

impl Report {
    pub fn read(text: &str) -> Option<Self> {
        if text.len() > MAX_REPORT {
            return None;
        }
        let message: Value = serde_json::from_str(text).ok()?;
        if message["type"] != "viewerFeedback" {
            return None;
        }
        serde_json::from_value(message).ok()
    }

    fn queue_ms(&self) -> f64 {
        self.decode_queue_size * self.avg_inter_frame_ms
    }

    /// How much of what we sent the viewer shows. A screen that stands still sends little, and that is
    /// no fault of the network's.
    fn share(&self, sent_fps: f64) -> f64 {
        let expected = self.expected_fps.min(sent_fps);
        if expected < 1.0 {
            1.0
        } else {
            self.measured_fps / expected
        }
    }
}

pub struct Quality {
    at: usize,
    changed: Option<Instant>,
    worse: Option<Instant>,
    lossy: u32,
    good_since: Option<Instant>,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            at: 1,
            changed: None,
            worse: None,
            lossy: 0,
            good_since: None,
        }
    }
}

impl Quality {
    pub fn tier(&self) -> Tier {
        TIERS[self.at]
    }

    /// Takes a report, and says whether the step changed.
    pub fn report(&mut self, now: Instant, report: &Report, sent_fps: f64) -> bool {
        if self.changed.is_some_and(|at| now - at < SETTLE) {
            return false;
        }
        let (queue, share) = (report.queue_ms(), report.share(sent_fps));
        self.lossy = match report.packet_loss_pct > 5.0 {
            true => self.lossy + 1,
            false => 0,
        };
        let bad = queue > 500.0 || self.lossy >= 2 || (queue > 200.0 && share < 0.9) || share < 0.6;
        if bad {
            self.good_since = None;
            if self.at + 1 == TIERS.len() {
                return false;
            }
            self.worse = Some(now);
            return self.change(now, self.at + 1);
        }
        if report.packet_loss_pct > 1.0 || queue >= 100.0 || share < 0.9 {
            self.good_since = None;
            return false;
        }
        let good = now - *self.good_since.get_or_insert(now) >= GOOD_FOR;
        let waited = self.worse.is_none_or(|at| now - at >= AFTER_WORSE);
        good && waited && self.at > 0 && self.change(now, self.at - 1)
    }

    fn change(&mut self, now: Instant, to: usize) -> bool {
        self.at = to;
        self.changed = Some(now);
        self.lossy = 0;
        self.good_since = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(fps: f64, queue: f64, loss: f64) -> Report {
        Report {
            measured_fps: fps,
            expected_fps: 30.0,
            decode_queue_size: queue,
            avg_inter_frame_ms: 33.0,
            packet_loss_pct: loss,
        }
    }

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn a_report_is_read_with_what_it_has() {
        let read = Report::read(
            r#"{"type":"viewerFeedback","measuredFps":28.5,"expectedFps":30,"decodeQueueSize":2,"avgInterFrameMs":40,"jitter":1,"packetLossPct":0.5}"#,
        );
        assert_eq!(read.unwrap().queue_ms(), 80.0);
        assert!(Report::read(r#"{"type":"other"}"#).is_none());
        assert!(Report::read("[]").is_none());
        let long = format!(r#"{{"type":"viewerFeedback","x":"{}"}}"#, "x".repeat(4096));
        assert!(Report::read(&long).is_none());
    }

    #[test]
    fn it_goes_down_for_the_networks_faults_only() {
        let start = Instant::now();
        let mut quality = Quality::default();
        assert_eq!(quality.tier().name, "1080p30");
        // A still screen sends five pictures a second, and the viewer shows them.
        assert!(!quality.report(start, &report(5.0, 0.0, 0.0), 5.0));
        assert!(!quality.report(start, &report(28.0, 0.0, 9.0), 30.0));
        assert!(
            !quality.report(start, &report(28.0, 0.0, 0.0), 30.0),
            "one alone"
        );
        assert!(!quality.report(start, &report(28.0, 0.0, 9.0), 30.0));
        assert!(quality.report(start, &report(28.0, 0.0, 9.0), 30.0));
        assert_eq!(quality.tier().name, "1080p15");
        let slow = report(10.0, 0.0, 0.0);
        assert!(!quality.report(after(start, 2), &slow, 30.0), "too soon");
        assert!(quality.report(after(start, 3), &slow, 30.0));
        let full = report(30.0, 20.0, 0.0);
        assert!(
            !quality.report(after(start, 9), &full, 30.0),
            "the last step"
        );
        assert_eq!(quality.tier().name, "1080p10");
    }

    #[test]
    fn it_goes_up_after_a_good_while() {
        let start = Instant::now();
        let mut quality = Quality::default();
        assert!(quality.report(start, &report(5.0, 0.0, 0.0), 30.0));
        let good = report(29.0, 1.0, 0.5);
        let ups: Vec<u64> = (3..100)
            .filter(|second| quality.report(after(start, *second), &good, 30.0))
            .collect();
        assert_eq!(ups, [30, 43]);
        assert_eq!(quality.tier().name, "1080p60");
    }
}
