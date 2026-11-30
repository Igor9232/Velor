//! Frame time bookkeeping for the HUD, screenshot and benchmark reports.

use std::collections::VecDeque;

/// The last `capacity` samples, in milliseconds.
#[derive(Debug, Clone)]
pub struct Ring {
    samples: VecDeque<f32>,
    capacity: usize,
}

impl Ring {
    pub fn new(capacity: usize) -> Self {
        Self { samples: VecDeque::with_capacity(capacity), capacity }
    }
    pub fn push(&mut self, ms: f32) {
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(ms);
    }
    pub fn len(&self) -> usize {
        self.samples.len()
    }
    pub fn avg(&self) -> f32 {
        if self.samples.is_empty() {
            0.0
        } else {
            self.samples.iter().sum::<f32>() / self.samples.len() as f32
        }
    }
    pub fn max(&self) -> f32 {
        self.samples.iter().copied().fold(0.0, f32::max)
    }
}

/// Summary of a whole series (benchmark).
#[derive(Debug, Clone, Copy, Default)]
pub struct Summary {
    pub count: usize,
    pub avg: f64,
    pub p50: f64,
    pub p99: f64,
    pub max: f64,
}

pub fn summarize(samples: &[f64]) -> Summary {
    if samples.is_empty() {
        return Summary::default();
    }
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| s[((s.len() - 1) as f64 * p).round() as usize];
    Summary {
        count: s.len(),
        avg: s.iter().sum::<f64>() / s.len() as f64,
        p50: pct(0.5),
        p99: pct(0.99),
        max: *s.last().unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_and_summary() {
        let mut r = Ring::new(3);
        for v in [1.0, 2.0, 3.0, 10.0] {
            r.push(v);
        }
        assert_eq!(r.len(), 3);
        assert_eq!(r.avg(), 5.0);
        assert_eq!(r.max(), 10.0);
        let s = summarize(&(1..=100).map(f64::from).collect::<Vec<_>>());
        assert_eq!(s.max, 100.0);
        assert_eq!(s.p99, 99.0);
        assert_eq!(s.avg, 50.5);
    }
}
