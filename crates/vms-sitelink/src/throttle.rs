use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Generous because shops behind one NAT share an address, and a mistyped code costs
/// one failure. Guessing a code is out of reach either way (see `Code`): the limit
/// only stops one address from flooding the hub with PAIRs.
const FAILURES_PER_WINDOW: u32 = 10;
const WINDOW: Duration = Duration::from_secs(60);
/// Bounds memory when PAIRs come from many addresses at once.
const TRACKED_PEERS: usize = 4096;

/// Failed PAIRs per peer address. An address that fails `FAILURES_PER_WINDOW` times
/// within one `WINDOW` may not pair again until that window ends.
#[derive(Default)]
pub(crate) struct PairThrottle {
    peers: HashMap<IpAddr, Window>,
}

struct Window {
    opened: Instant,
    failures: u32,
}

impl Window {
    fn is_over(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) >= WINDOW
    }
}

impl PairThrottle {
    pub(crate) fn allows(&self, peer: IpAddr, now: Instant) -> bool {
        self.peers
            .get(&peer)
            .is_none_or(|window| window.is_over(now) || window.failures < FAILURES_PER_WINDOW)
    }

    pub(crate) fn fail(&mut self, peer: IpAddr, now: Instant) {
        if self.peers.len() >= TRACKED_PEERS && !self.peers.contains_key(&peer) {
            self.make_room(now);
        }
        let window = self.peers.entry(peer).or_insert(Window {
            opened: now,
            failures: 0,
        });
        if window.is_over(now) {
            *window = Window {
                opened: now,
                failures: 0,
            };
        }
        window.failures = window.failures.saturating_add(1);
    }

    fn make_room(&mut self, now: Instant) {
        self.peers.retain(|_, window| !window.is_over(now));
        if self.peers.len() >= TRACKED_PEERS
            && let Some(oldest) = self
                .peers
                .iter()
                .min_by_key(|(_, window)| window.opened)
                .map(|(peer, _)| *peer)
        {
            self.peers.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(n: u32) -> IpAddr {
        Ipv4Addr::from(n).into()
    }

    #[test]
    fn an_address_that_spends_its_failures_waits_out_the_window_alone() {
        let mut throttle = PairThrottle::default();
        let start = Instant::now();
        for n in 0..FAILURES_PER_WINDOW {
            let now = start + Duration::from_secs(n.into());
            assert!(throttle.allows(ip(1), now), "failure {n}");
            throttle.fail(ip(1), now);
        }

        let late_in_window = start + WINDOW - Duration::from_millis(1);
        assert!(!throttle.allows(ip(1), late_in_window));
        assert!(throttle.allows(ip(2), late_in_window));
        assert!(throttle.allows(ip(1), start + WINDOW));
    }

    #[test]
    fn failures_count_afresh_in_the_next_window() {
        let mut throttle = PairThrottle::default();
        let start = Instant::now();
        for _ in 0..FAILURES_PER_WINDOW {
            throttle.fail(ip(1), start);
        }

        let next = start + WINDOW;
        for _ in 1..FAILURES_PER_WINDOW {
            throttle.fail(ip(1), next);
        }
        assert!(throttle.allows(ip(1), next));
        throttle.fail(ip(1), next);
        assert!(!throttle.allows(ip(1), next));
    }

    #[test]
    fn a_full_table_forgets_the_oldest_address_first() {
        let mut throttle = PairThrottle::default();
        let start = Instant::now();
        let tracked = u32::try_from(TRACKED_PEERS).expect("fits");
        for n in 0..tracked {
            let now = start + Duration::from_millis(n.into());
            for _ in 0..FAILURES_PER_WINDOW {
                throttle.fail(ip(n), now);
            }
        }
        let now = start + Duration::from_millis(tracked.into());

        throttle.fail(ip(tracked), now);

        assert!(throttle.allows(ip(0), now));
        assert!(!throttle.allows(ip(1), now));
    }
}
