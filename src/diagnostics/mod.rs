//! Live system diagnostics: sampling state and the panel that shows it.

mod charts;
pub mod panel;
mod sampler;

use std::time::{Duration, Instant};

use sampler::{Sampler, Snapshot};

pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// Samples kept for the trend charts.
pub const HISTORY_LEN: usize = 60;
/// A gap this long means sampling was paused (panel closed, window hidden).
const PAUSED_AFTER: Duration = Duration::from_secs(5);

/// Recent values, oldest first, at most [`HISTORY_LEN`] each.
#[derive(Default)]
pub struct History {
    /// 0.0..=1.0.
    pub cpu: Vec<f32>,
    /// Used fraction, 0.0..=1.0.
    pub memory: Vec<f32>,
    /// Bytes per second.
    pub down: Vec<f32>,
    /// Bytes per second.
    pub up: Vec<f32>,
}

impl History {
    fn push(&mut self, snapshot: &Snapshot) {
        push_capped(&mut self.cpu, snapshot.cpu.total);
        push_capped(&mut self.memory, snapshot.memory.used_fraction());
        push_capped(&mut self.down, snapshot.network.down as f32);
        push_capped(&mut self.up, snapshot.network.up as f32);
    }

    fn clear(&mut self) {
        self.cpu.clear();
        self.memory.clear();
        self.down.clear();
        self.up.clear();
    }
}

fn push_capped(values: &mut Vec<f32>, value: f32) {
    if values.len() == HISTORY_LEN {
        values.remove(0);
    }
    values.push(value);
}

pub struct Diagnostics {
    sampler: Option<Sampler>,
    /// Set when the sampler could not start.
    error: Option<String>,
    latest: Option<Snapshot>,
    history: History,
    last_sample: Instant,
}

impl Diagnostics {
    pub fn new() -> Self {
        let (sampler, error) = match Sampler::new() {
            Ok(sampler) => (Some(sampler), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            sampler,
            error,
            latest: None,
            history: History::default(),
            last_sample: Instant::now(),
        }
    }

    /// Takes a sample if one is due. Call every frame while the panel is
    /// visible. Returns how long until the next sample is due, or `None` if
    /// sampling is unavailable.
    pub fn tick(&mut self) -> Option<Duration> {
        let sampler = self.sampler.as_mut()?;
        let elapsed = self.last_sample.elapsed();

        if elapsed >= PAUSED_AFTER {
            // The trend charts assume evenly spaced samples; start them over.
            sampler.rebaseline();
            self.history.clear();
            self.last_sample = Instant::now();
            return Some(SAMPLE_INTERVAL);
        }
        if elapsed >= SAMPLE_INTERVAL {
            let snapshot = sampler.sample();
            self.history.push(&snapshot);
            self.latest = Some(snapshot);
            self.last_sample = Instant::now();
            return Some(SAMPLE_INTERVAL);
        }
        Some(SAMPLE_INTERVAL - elapsed)
    }
}
