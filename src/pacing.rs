//! Per-TraderApi query timing. Only the query lane observes this clock.
use std::time::{Duration, Instant};

const RATE_WINDOW: Duration = Duration::from_secs(1);
const IDLE_RESET: Duration = Duration::from_secs(2);
const BUSY_MIN: Duration = Duration::from_millis(50);
const BUSY_MAX: Duration = Duration::from_millis(800);

pub(crate) struct QueryPacer {
    pub next: Instant,
    floor: Duration,
    spacing: Duration,
    last_accepted: Option<Instant>,
    busy_delay: Duration,
    rate_refusals: u8,
}

impl QueryPacer {
    pub fn new(floor: Duration) -> Self {
        Self {
            next: Instant::now(),
            floor,
            spacing: floor,
            last_accepted: None,
            busy_delay: Duration::ZERO,
            rate_refusals: 0,
        }
    }

    pub fn record(&mut self, rc: i32, now: Instant) {
        let elapsed = self.last_accepted.map(|t| now.saturating_duration_since(t));
        let delay = match rc {
            -2 => {
                // The SDK still has an outstanding request. Do not learn a
                // throughput limit from how long that request takes to clear.
                self.rate_refusals = 0;
                self.busy_delay = (self.busy_delay * 2).clamp(BUSY_MIN, BUSY_MAX);
                self.busy_delay
            }
            -3 => {
                // Probe short quotas first. On continued throttling aim at
                // one second from the last acceptance, not from each refusal.
                self.busy_delay = Duration::ZERO;
                self.rate_refusals = self.rate_refusals.saturating_add(1);
                let probe = match self.rate_refusals {
                    1 => Duration::from_millis(150),
                    2 => Duration::from_millis(300),
                    _ => RATE_WINDOW,
                };
                let remaining = elapsed
                    .filter(|&t| t < RATE_WINDOW)
                    .map_or(RATE_WINDOW, |t| RATE_WINDOW - t);
                probe.min(remaining).max(Duration::from_millis(100))
            }
            _ => {
                if rc == 0 {
                    // Pace subsequent queries in the same burst, including
                    // other query kinds. An idle session may probe again.
                    if let Some(interval) = elapsed {
                        if interval >= IDLE_RESET {
                            self.spacing = self.floor;
                        } else if self.rate_refusals > 0 {
                            self.spacing = interval.min(RATE_WINDOW);
                        }
                    }
                    self.last_accepted = Some(now);
                }
                self.busy_delay = Duration::ZERO;
                self.rate_refusals = 0;
                self.spacing
            }
        };
        self.next = now + delay.max(self.floor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_wait_is_bounded_and_clears_on_admission() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        for delay in [50, 100, 200, 400, 800, 800, 800] {
            let now = pace.next;
            pace.record(-2, now);
            assert_eq!(pace.next - now, Duration::from_millis(delay));
        }
        let ready = pace.next;
        pace.record(0, ready);
        assert_eq!(pace.next - ready, Duration::from_millis(10));
        let start = pace.next;
        pace.record(-2, start);
        assert_eq!(pace.next - start, BUSY_MIN);
    }

    #[test]
    fn rate_limit_learns_from_last_admission_then_expires_after_idle() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        let start = pace.next;
        pace.record(0, start);
        for offset in [160, 460, 1000] {
            pace.record(-3, pace.next);
            assert_eq!(pace.next - start, Duration::from_millis(offset));
        }
        for sec in 1..=5 {
            pace.record(0, pace.next);
            assert_eq!(pace.next - start, Duration::from_secs(sec + 1));
        }
        let after_idle = start + Duration::from_secs(9);
        pace.record(0, after_idle);
        assert_eq!(pace.next - after_idle, Duration::from_millis(10));
    }

    #[test]
    fn short_quota_and_busy_rejections_do_not_impose_a_one_second_floor() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        let start = pace.next;
        pace.record(0, start);
        pace.record(-3, start + Duration::from_millis(100));
        pace.record(0, pace.next);
        assert_eq!(pace.next, start + Duration::from_millis(500));
        let busy = pace.next;
        pace.record(-2, busy);
        pace.record(0, pace.next);
        assert_eq!(pace.next, busy + BUSY_MIN + Duration::from_millis(250));
    }

    #[test]
    fn repeated_refusals_without_an_admission_still_back_off() {
        let mut pace = QueryPacer::new(Duration::from_millis(10));
        for delay in [150, 300, 1000, 1000] {
            let now = pace.next;
            pace.record(-3, now);
            assert_eq!(pace.next - now, Duration::from_millis(delay));
        }
        let busy = pace.next;
        pace.record(-2, busy);
        assert_eq!(pace.next - busy, BUSY_MIN);
        let limited = pace.next;
        pace.record(-3, limited);
        assert_eq!(pace.next - limited, Duration::from_millis(150));
    }
}
