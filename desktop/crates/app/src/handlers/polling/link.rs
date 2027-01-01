//! Network-change detection feeding the bounded playback retry.
//!
//! The named client-side definition of a "network change" (shared with the
//! other Adult Hub clients): the playback session is bound to an outbound
//! route to the server, identified by the local source address that route
//! resolves to. A new epoch starts when that source address changes or the
//! route disappears and comes back — e.g. a Wi-Fi↔LTE handover, where
//! platform "connected" flags stay green and only the route moved. The
//! session itself is never re-issued: a recovery reopen replays the bound
//! `X-Playback-Session-Id` from the remembered load request.
//!
//! The desktop app has no OS connectivity listener and must not start a new
//! background loop, so the existing 100 ms poll tick samples the route about
//! once a second through an ephemeral UDP socket: binding port 0 and
//! `connect`ing it is a kernel route lookup that sends no packet.
//! `LinkTracker` below is pure and tested against synthetic probe outcomes
//! (fakes), never a real socket.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

/// Identical samples required before a route transition counts. One differing
/// sample is usually a handover still settling, not the new state.
const CONFIRM_SAMPLES: u8 = 2;
/// Minimum gap between two emitted signals, so a flapping interface cannot
/// spend the retry budget faster than the backoff could recover from it.
const SIGNAL_COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProbeOutcome {
    /// A route to the server exists; `via` is the local source address of it.
    Online { via: String },
    /// No route: interface down or the link is gone.
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkSignal {
    None,
    /// The route to the server went away: hold due retries instead of firing
    /// them into a dead interface.
    Lost,
    /// The route came back or handed over to a different source address.
    /// Every `Returned` bumps the epoch.
    Returned,
}

/// Pure route-epoch state machine. `confirmed` is `None` while no route to
/// the server resolves; the first confirmed sample is a baseline, not a
/// change, so a player starting while already connected sees no signal.
#[derive(Default)]
pub(super) struct LinkTracker {
    confirmed: Option<String>,
    candidate: Option<String>,
    candidate_samples: u8,
    primed: bool,
    epoch: u64,
    last_signal_at: Option<Instant>,
}

impl LinkTracker {
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Fold one probe sample in; emits at most one signal per confirmed,
    /// cooled-down transition.
    pub(super) fn observe(&mut self, outcome: ProbeOutcome, now: Instant) -> LinkSignal {
        let observed = match outcome {
            ProbeOutcome::Online { via } => Some(via),
            ProbeOutcome::Offline => None,
        };
        if observed == self.candidate {
            self.candidate_samples = self.candidate_samples.saturating_add(1);
        } else {
            self.candidate = observed;
            self.candidate_samples = 1;
        }

        if !self.primed {
            if self.candidate_samples >= CONFIRM_SAMPLES {
                self.primed = true;
                self.confirmed = self.candidate.clone();
            }
            return LinkSignal::None;
        }
        if self.candidate == self.confirmed || self.candidate_samples < CONFIRM_SAMPLES {
            return LinkSignal::None;
        }

        let confirmed_before = std::mem::replace(&mut self.confirmed, self.candidate.clone());
        if self
            .last_signal_at
            .is_some_and(|at| now.saturating_duration_since(at) < SIGNAL_COOLDOWN)
        {
            // The state is tracked, but a second transition inside the
            // cooldown must not fire another retry cycle.
            return LinkSignal::None;
        }
        self.last_signal_at = Some(now);
        if confirmed_before.is_some() && self.confirmed.is_none() {
            LinkSignal::Lost
        } else {
            self.epoch = self.epoch.wrapping_add(1);
            LinkSignal::Returned
        }
    }
}

/// The `host:port` whose route stands in for "the network" in the named
/// definition: the API endpoint the stream is already bound to.
pub(super) fn route_target(server_url: &str) -> Option<String> {
    let rest = server_url
        .split_once("://")
        .map_or(server_url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest).trim();
    if authority.is_empty() {
        return None;
    }
    if authority.contains(':') {
        Some(authority.to_owned())
    } else {
        Some(format!("{authority}:443"))
    }
}

/// One route sample per call. The socket is created fresh every time because
/// a connected UDP socket pins its outbound path and would never observe the
/// handover. DNS runs once and the resolved address is reused, so a sample is
/// a local `socket`/`connect` pair; any failure counts as offline.
pub(super) struct RouteProbe {
    target: String,
    resolved: Option<SocketAddr>,
}

impl RouteProbe {
    pub(super) fn new(target: &str) -> Self {
        Self {
            target: target.to_owned(),
            resolved: None,
        }
    }

    pub(super) fn target(&self) -> &str {
        &self.target
    }

    pub(super) fn sample(&mut self) -> ProbeOutcome {
        let Some(addr) = self.address() else {
            return ProbeOutcome::Offline;
        };
        // Bind an ephemeral socket, then `connect` it: the connect is a pure
        // kernel route lookup, no packet ever leaves, and the socket's local
        // address is the source address of the route that was picked.
        let unspecified = SocketAddr::new(
            if addr.ip().is_ipv6() {
                IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            } else {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            },
            0,
        );
        let route = UdpSocket::bind(unspecified)
            .and_then(|socket| socket.connect(addr).map(|()| socket))
            .and_then(|socket| socket.local_addr());
        match route {
            Ok(local) => ProbeOutcome::Online {
                via: local.ip().to_string(),
            },
            Err(_) => ProbeOutcome::Offline,
        }
    }

    fn address(&mut self) -> Option<SocketAddr> {
        if self.resolved.is_none() {
            self.resolved = self.target.to_socket_addrs().ok()?.next();
        }
        self.resolved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn online(via: &str) -> ProbeOutcome {
        ProbeOutcome::Online { via: via.into() }
    }

    fn tracker_at(t0: Instant) -> LinkTracker {
        let mut tracker = LinkTracker::default();
        // Prime the baseline on one interface before testing transitions.
        assert_eq!(tracker.observe(online("192.168.1.5"), t0), LinkSignal::None);
        assert_eq!(
            tracker.observe(online("192.168.1.5"), t0 + Duration::from_secs(1)),
            LinkSignal::None,
            "the first confirmed sample is a baseline, not a network change"
        );
        tracker
    }

    #[test]
    fn flapping_within_the_confirm_window_emits_nothing() {
        let t0 = Instant::now();
        let mut tracker = LinkTracker::default();
        assert_eq!(tracker.observe(online("a"), t0), LinkSignal::None);
        // One differing sample is a handover still settling.
        assert_eq!(
            tracker.observe(online("b"), t0 + Duration::from_secs(1)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("a"), t0 + Duration::from_secs(2)),
            LinkSignal::None
        );
        // It never confirmed either way: no baseline change, no epoch bump.
        assert_eq!(
            tracker.observe(online("a"), t0 + Duration::from_secs(3)),
            LinkSignal::None
        );
        assert_eq!(tracker.epoch(), 0);
    }

    #[test]
    fn route_loss_emits_lost_once() {
        let t0 = Instant::now();
        let mut tracker = tracker_at(t0);
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(2)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(3)),
            LinkSignal::Lost
        );
        // Repeated offline samples do not re-signal.
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(4)),
            LinkSignal::None
        );
        assert_eq!(tracker.epoch(), 0, "losing the route is not an epoch");
    }

    #[test]
    fn handover_emits_returned_with_a_new_epoch() {
        let t0 = Instant::now();
        let mut tracker = tracker_at(t0);
        assert_eq!(
            tracker.observe(online("10.0.0.7"), t0 + Duration::from_secs(2)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("10.0.0.7"), t0 + Duration::from_secs(3)),
            LinkSignal::Returned
        );
        assert_eq!(tracker.epoch(), 1);
        // Coming back to the old interface is another change: a stream bound
        // to the previous path has to reopen again.
        assert_eq!(
            tracker.observe(online("192.168.1.5"), t0 + Duration::from_secs(14)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("192.168.1.5"), t0 + Duration::from_secs(15)),
            LinkSignal::Returned
        );
        assert_eq!(tracker.epoch(), 2);
    }

    #[test]
    fn offline_to_online_emits_returned_once() {
        let t0 = Instant::now();
        let mut tracker = tracker_at(t0);
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(2)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(3)),
            LinkSignal::Lost
        );
        assert_eq!(
            tracker.observe(online("10.0.0.7"), t0 + Duration::from_secs(24)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("10.0.0.7"), t0 + Duration::from_secs(25)),
            LinkSignal::Returned
        );
        assert_eq!(tracker.epoch(), 1);
    }

    #[test]
    fn a_second_transition_inside_the_cooldown_is_tracked_but_not_emitted() {
        let t0 = Instant::now();
        let mut tracker = tracker_at(t0);
        assert_eq!(
            tracker.observe(online("b"), t0 + Duration::from_secs(2)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("b"), t0 + Duration::from_secs(3)),
            LinkSignal::Returned
        );
        // Immediately handed over again: the state moves (so no stale signal
        // fires later) but the retry budget is not poked a second time.
        assert_eq!(
            tracker.observe(online("c"), t0 + Duration::from_secs(5)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("c"), t0 + Duration::from_secs(6)),
            LinkSignal::None
        );
        assert_eq!(tracker.epoch(), 1);
        // After the cooldown, a real change signals again.
        assert_eq!(
            tracker.observe(online("d"), t0 + Duration::from_secs(16)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("d"), t0 + Duration::from_secs(17)),
            LinkSignal::Returned
        );
        assert_eq!(tracker.epoch(), 2);
    }

    #[test]
    fn route_target_normalizes_the_server_authority() {
        assert_eq!(
            route_target("https://adult.example/api/v1").as_deref(),
            Some("adult.example:443")
        );
        assert_eq!(
            route_target("http://localhost:8093/").as_deref(),
            Some("localhost:8093")
        );
        assert_eq!(
            route_target("adult.example").as_deref(),
            Some("adult.example:443")
        );
        assert_eq!(
            route_target("https://adult.example?x=1").as_deref(),
            Some("adult.example:443")
        );
        assert_eq!(route_target("https://"), None);
        assert_eq!(route_target(""), None);
    }
}
