//! Time, as the service sees it and as the messages write it.

use std::time::Duration;
use time::{Date, Month, OffsetDateTime, Time};

/// Three clocks, since each lies about something. Tests put their own in their place.
pub trait Clock: Send {
    /// Goes on only while the machine runs, and never jumps: Linux's `CLOCK_MONOTONIC`. The
    /// countdown of a question goes by it, so that nobody loses time to a suspended machine.
    fn awake(&self) -> Duration;
    /// Goes on during sleep, and never jumps: `CLOCK_BOOTTIME`. Everything else goes by it.
    fn uptime(&self) -> Duration;
    /// The time of day in milliseconds since 1970. It is only written down and compared with what
    /// a viewer wrote.
    fn wall_ms(&self) -> i64;
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Now {
    pub awake: Duration,
    pub up: Duration,
    pub wall_ms: i64,
}

impl Now {
    pub fn of(clock: &dyn Clock) -> Self {
        Self {
            awake: clock.awake(),
            up: clock.uptime(),
            wall_ms: clock.wall_ms(),
        }
    }

    /// The time of day after so long.
    pub fn wall_in(self, time: Duration) -> i64 {
        let ms = i64::try_from(time.as_millis()).unwrap_or(i64::MAX);
        self.wall_ms.saturating_add(ms)
    }
}

/// `2027-01-01T00:00:00.000Z`
pub(crate) fn write(wall_ms: i64) -> String {
    let time = OffsetDateTime::from_unix_timestamp_nanos(i128::from(wall_ms) * 1_000_000)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.millisecond()
    )
}

/// Reads the same, with any number of digits after the second, or none.
pub(crate) fn read(text: &str) -> Option<i64> {
    let text = text.strip_suffix('Z')?;
    let (text, part) = text.split_once('.').unwrap_or((text, "0"));
    let shape = |(at, byte): (usize, u8)| match at {
        4 | 7 => byte == b'-',
        10 => byte == b'T',
        13 | 16 => byte == b':',
        _ => byte.is_ascii_digit(),
    };
    let digits = (1..=9).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    if text.len() != 19 || !digits || !text.bytes().enumerate().all(shape) {
        return None;
    }
    let number = |from: usize, to: usize| text[from..to].parse::<u8>().ok();
    let month = Month::try_from(number(5, 7)?).ok()?;
    let date = Date::from_calendar_date(text[..4].parse().ok()?, month, number(8, 10)?).ok()?;
    let time = Time::from_hms(number(11, 13)?, number(14, 16)?, number(17, 19)?).ok()?;
    let ms: i64 = format!("{part:0<3}")[..3].parse().ok()?;
    Some(OffsetDateTime::new_utc(date, time).unix_timestamp() * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_as_they_are_written() {
        for (ms, text) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (1_798_761_600_007, "2027-01-01T00:00:00.007Z"),
            (1_709_210_096_789, "2024-02-29T12:34:56.789Z"),
        ] {
            assert_eq!(write(ms), text);
            assert_eq!(read(text), Some(ms));
        }
        assert_eq!(read("2027-01-01T00:00:00Z"), Some(1_798_761_600_000));
        assert_eq!(read("2027-01-01T00:00:00.0079Z"), Some(1_798_761_600_007));
        for text in [
            "",
            "Z",
            "2027-01-01T00:00:00",
            "2027-02-30T00:00:00Z",
            "2027-01-01T25:00:00Z",
            "2027-01-01T00:00:00.Z",
            "2027-01-01T00:00:00.-1Z",
            "+027-01-01T00:00:00Z",
            "2027-01-01T00:00:0\u{e9}Z",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
    }
}
