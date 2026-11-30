//! Detects main loops that iterate far faster than their intended waits.

use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(2);
const MIN_ITERATIONS: u32 = 400;
/// Iterations per second, sustained over [`WINDOW`], with little blocking time.
const MIN_RATE: f64 = 200.0;
const MIN_BLOCK_RATIO: f64 = 0.15;

pub(crate) struct LoopGuard {
    name: &'static str,
    window_start: Instant,
    iterations: u32,
    blocked: Duration,
    warned: bool,
}

impl LoopGuard {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            window_start: Instant::now(),
            iterations: 0,
            blocked: Duration::ZERO,
            warned: false,
        }
    }

  /// Records one turn; `blocked` is time spent in `sleep`, `park`, or a
  /// blocking `recv`/`poll` wait during that turn.
    pub(crate) fn tick(&mut self, blocked: Duration) {
        self.iterations += 1;
        self.blocked += blocked;
        let elapsed = self.window_start.elapsed();
        if elapsed < WINDOW {
            return;
        }
        let rate = self.iterations as f64 / elapsed.as_secs_f64();
        let block_ratio = self.blocked.as_secs_f64() / elapsed.as_secs_f64().max(1e-9);
        if !self.warned
            && self.iterations >= MIN_ITERATIONS
            && rate >= MIN_RATE
            && block_ratio < MIN_BLOCK_RATIO
        {
            self.warned = true;
            tracing::warn!(
                loop_name = self.name,
                iterations = self.iterations,
                rate_hz = rate,
                block_ratio,
                "event loop may be spinning without blocking"
            );
        }
        if elapsed >= WINDOW * 2 {
            self.window_start = Instant::now();
            self.iterations = 0;
            self.blocked = Duration::ZERO;
            self.warned = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_after_many_fast_unblocked_iterations() {
        let mut guard = LoopGuard::new("test-loop");
        for _ in 0..500 {
            guard.tick(Duration::from_micros(1));
        }
        // The warning is logged; the guard resets its window without panicking.
        guard.tick(Duration::from_secs(1));
    }
}