//! Text-delta coalescing: LLM token deltas are buffered and released as one
//! `agent_message_chunk` at most once per interval (default 50 ms), which
//! keeps 1000 streaming sessions from flooding the stdio pipe.

use std::time::{Duration, Instant};

pub struct Coalescer {
    buf: String,
    last_flush: Instant,
    interval: Duration,
}

impl Coalescer {
    pub fn new(interval: Duration) -> Self {
        // Start "one interval ago" so the very first delta is not delayed.
        let now = Instant::now();
        Coalescer {
            buf: String::new(),
            last_flush: now.checked_sub(interval).unwrap_or(now),
            interval,
        }
    }

    /// Add a delta; returns text to emit when the interval has elapsed.
    pub fn push(&mut self, delta: &str) -> Option<String> {
        self.buf.push_str(delta);
        self.poll(Instant::now())
    }

    /// Returns buffered text if the interval has elapsed at `now`.
    pub fn poll(&mut self, now: Instant) -> Option<String> {
        if !self.buf.is_empty() && now.duration_since(self.last_flush) >= self.interval {
            self.last_flush = now;
            Some(std::mem::take(&mut self.buf))
        } else {
            None
        }
    }

    /// Emit whatever is left (end of stream, before a tool call).
    pub fn flush(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        self.last_flush = Instant::now();
        Some(std::mem::take(&mut self.buf))
    }

    pub fn deadline(&self) -> Option<Instant> {
        (!self.buf.is_empty()).then(|| self.last_flush + self.interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_at_most_once_per_interval() {
        let mut c = Coalescer::new(Duration::from_millis(50));
        assert_eq!(c.push("a").as_deref(), Some("a"));
        assert_eq!(c.push("b"), None);
        assert_eq!(c.push("c"), None);
        let later = Instant::now() + Duration::from_millis(60);
        assert_eq!(c.poll(later).as_deref(), Some("bc"));
        assert_eq!(c.push("d"), None);
        assert_eq!(c.flush().as_deref(), Some("d"));
        assert_eq!(c.flush(), None);
    }
}
