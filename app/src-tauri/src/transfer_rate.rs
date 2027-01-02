//! Short rolling transfer rate. Historical/resumed bytes are only a baseline.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(crate) struct TransferRate {
    samples: VecDeque<(Instant, u64)>,
}
impl TransferRate {
    pub(crate) fn new(now: Instant, bytes: u64) -> Self {
        Self {
            samples: VecDeque::from([(now, bytes)]),
        }
    }
    pub(crate) fn sample(&mut self, now: Instant, bytes: u64) -> u64 {
        if self
            .samples
            .back()
            .is_some_and(|(_, previous)| bytes < *previous)
        {
            self.samples.clear();
        }
        self.samples.push_back((now, bytes));
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(2))
        {
            self.samples.pop_front();
        }
        let (at, previous) = self.samples.front().copied().unwrap_or((now, bytes));
        let seconds = now.duration_since(at).as_secs_f64();
        if seconds < 0.1 {
            0
        } else {
            (bytes.saturating_sub(previous) as f64 / seconds) as u64
        }
    }
}
