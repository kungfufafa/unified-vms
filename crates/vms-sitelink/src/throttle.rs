use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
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

/// The address a peer's failures count against. One IPv6 /64 is one customer's
/// allocation, so every address in it shares one failure budget on purpose: otherwise
/// a fresh address per PAIR would never reach the limit.
fn bucket(peer: IpAddr) -> IpAddr {
    // An IPv4 client reaching a dual-stack listener arrives as an IPv4-mapped IPv6
    // address. Canonicalize it back to IPv4 first, or /64 masking would collapse every
    // mapped client into `::` and make unrelated IPv4 customers share one budget.
    match peer.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let mut octets = v6.octets();
            octets[8..].fill(0);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
    }
}

impl PairThrottle {
    pub(crate) fn allows(&self, peer: IpAddr, now: Instant) -> bool {
        self.peers
            .get(&bucket(peer))
            .is_none_or(|window| window.is_over(now) || window.failures < FAILURES_PER_WINDOW)
    }

    pub(crate) fn fail(&mut self, peer: IpAddr, now: Instant) {
        let peer = bucket(peer);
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
    fn an_ipv4_mapped_ipv6_client_counts_as_its_ipv4_address() {
        let at = |s: &str| -> IpAddr { s.parse().expect("address") };
        let mut throttle = PairThrottle::default();
        let now = Instant::now();
        for _ in 0..FAILURES_PER_WINDOW {
            throttle.fail(at("::ffff:192.0.2.7"), now);
        }

        // The mapped form and the native IPv4 are the same customer, so they share the
        // budget -- but it did not collapse to `::`: a different IPv4 is untouched.
        assert!(!throttle.allows(at("192.0.2.7"), now));
        assert!(throttle.allows(at("::ffff:192.0.2.8"), now));
    }

    #[test]
    fn addresses_in_one_ipv6_64_share_a_failure_budget() {
        let v6 = |s: &str| -> IpAddr { s.parse().expect("IPv6 address") };
        let mut throttle = PairThrottle::default();
        let now = Instant::now();
        for n in 0..FAILURES_PER_WINDOW {
            throttle.fail(v6(&format!("2001:db8:1:2::{:x}", n + 1)), now);
        }

        assert!(!throttle.allows(v6("2001:db8:1:2:ffff:ffff:ffff:ffff"), now));
        assert!(throttle.allows(v6("2001:db8:1:3::1"), now));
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
