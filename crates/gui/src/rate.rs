//! Speed of a job stage, measured over the last few seconds. The rate is computed
//! when it is drawn, so a stalled stage drops toward zero instead of freezing.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Unit {
    /// Value is bytes, shown as MB/s.
    Bytes,
    /// Value is a count, shown as `<n> <label>`, for example `msg/s`.
    Count(&'static str),
    /// Value is media progress. `per_media_second` units make one second of
    /// video, so the rate shows as a multiple of realtime.
    Realtime { per_media_second: f64 },
}

#[derive(Debug, Clone)]
pub struct Rate {
    pub unit: Unit,
    start: Instant,
    first: f64,
    samples: VecDeque<(Instant, f64)>,
}

impl Rate {
    pub fn new(unit: Unit, value: f64) -> Self {
        let now = Instant::now();
        Self { unit, start: now, first: value, samples: VecDeque::from([(now, value)]) }
    }

    pub fn push(&mut self, value: f64) {
        let now = Instant::now();
        self.samples.push_back((now, value));
        // Keep one sample older than the window as the reference point
        while self.samples.len() > 2 && now - self.samples[1].0 > WINDOW {
            self.samples.pop_front();
        }
    }

    /// Units per second over the last few seconds, up to `now`.
    pub fn current(&self, now: Instant) -> Option<f64> {
        let &(_, last) = self.samples.back()?;
        let reference = self.samples.iter().find(|s| now - s.0 <= WINDOW).or(self.samples.back())?;
        let reference = if now - reference.0 < Duration::from_millis(500) { self.samples.front()? } else { reference };
        let dt = (now - reference.0).as_secs_f64();
        (dt >= 0.5).then(|| (last - reference.1).max(0.0) / dt)
    }

    /// Average over the whole stage, for when it is done.
    pub fn average(&self) -> Option<f64> {
        let &(t, last) = self.samples.back()?;
        let dt = (t - self.start).as_secs_f64();
        (dt > 0.1).then(|| (last - self.first) / dt)
    }

    pub fn format(&self, per_sec: f64) -> String {
        match self.unit {
            Unit::Bytes => format!("{:.1} MB/s", per_sec / 1e6),
            Unit::Count(label) => format!("{per_sec:.0} {label}"),
            Unit::Realtime { per_media_second } => format!("{:.1}x realtime", per_sec / per_media_second),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let r = Rate::new(Unit::Bytes, 0.0);
        assert_eq!(r.format(42_100_000.0), "42.1 MB/s");
        let r = Rate::new(Unit::Realtime { per_media_second: 30.0 }, 0.0);
        assert_eq!(r.format(510.0), "17.0x realtime");
        assert!(r.current(Instant::now()).is_none());
    }
}
