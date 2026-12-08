use std::collections::VecDeque;

const SAMPLES_PER_MS: u64 = 16;

/// Absolute-time ring of 16 kHz samples. Time 0 is the first sample ever pushed.
pub struct RingBuffer {
    samples: VecDeque<i16>,
    capacity: usize,
    total: u64,
}

impl RingBuffer {
    pub fn new(capacity_ms: u64) -> Self {
        let capacity = (capacity_ms * SAMPLES_PER_MS) as usize;
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
            total: 0,
        }
    }

    pub fn push(&mut self, s: &[i16]) {
        self.samples.extend(s.iter().copied());
        self.total += s.len() as u64;
        let excess = self.samples.len().saturating_sub(self.capacity);
        self.samples.drain(..excess);
    }

    /// Milliseconds of audio pushed so far.
    pub fn now_ms(&self) -> u64 {
        self.total / SAMPLES_PER_MS
    }

    /// Samples in `start_ms..end_ms` as f32, clipped to the retained window.
    pub fn slice(&self, start_ms: u64, end_ms: u64) -> Vec<f32> {
        let first = self.total - self.samples.len() as u64;
        let from = (start_ms * SAMPLES_PER_MS).max(first);
        let to = (end_ms * SAMPLES_PER_MS).min(self.total);
        if from >= to {
            return Vec::new();
        }
        self.samples
            .iter()
            .skip((from - first) as usize)
            .take((to - from) as usize)
            .map(|&s| f32::from(s) / 32768.0)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(rb: &mut RingBuffer, ms: usize) {
        let samples: Vec<i16> = (0..ms * 16).map(|i| (i % 1000) as i16).collect();
        rb.push(&samples);
    }

    #[test]
    fn slices_by_absolute_time() {
        let mut rb = RingBuffer::new(5000);
        fill(&mut rb, 2000);
        assert_eq!(rb.now_ms(), 2000);
        let s = rb.slice(500, 600);
        assert_eq!(s.len(), 1600);
        assert_eq!(s[0], ((500 * 16) % 1000) as f32 / 32768.0);
    }

    #[test]
    fn clips_to_retained_window() {
        let mut rb = RingBuffer::new(1000);
        fill(&mut rb, 2000);
        assert_eq!(rb.slice(0, 2000).len(), 16000);
    }
}
