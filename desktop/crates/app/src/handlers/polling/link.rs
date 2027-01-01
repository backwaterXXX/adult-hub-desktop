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
//!
//! Naming the server is the one step that can block, so `RouteProbe` never
//! resolves on the calling (UI) thread: a lookup runs on a one-shot background
//! thread, results are cached with a TTL, and the cached address list is
//! re-resolved after connect failures so an LTE handover that changes the
//! server's IP is followed instead of being pinned to a stale answer.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Identical samples required before a route transition counts. One differing
/// sample is usually a handover still settling, not the new state.
const CONFIRM_SAMPLES: u8 = 2;
/// Minimum gap between two emitted signals, so a flapping interface cannot
/// spend the retry budget faster than the backoff could recover from it.
const SIGNAL_COOLDOWN: Duration = Duration::from_secs(10);
/// How long a resolved address list may serve before it is refreshed in the
/// background; DNS answers are short-lived on the mobile networks where the
/// handover case comes from.
const DNS_TTL: Duration = Duration::from_secs(60);
/// Backoff before a failed lookup (or a forced refresh after dead connects)
/// is retried, so a captive portal cannot make the tick spawn a resolver
/// thread every second.
const DNS_RETRY_AFTER: Duration = Duration::from_secs(5);
/// Upper bound on cached answers for one name; a pathological zone cannot
/// turn every probe tick into a long connect sweep.
const DNS_MAX_ADDRESSES: usize = 8;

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

    /// The link state itself, independent of the `SIGNAL_COOLDOWN` gate:
    /// `None` until the first confirmed baseline. The poll tick mirrors this
    /// into `network_offline` on every sample, because a `Returned` suppressed
    /// by the cooldown still has to release the retry hold that `Lost`
    /// applied — signals are rate-limited, state is not.
    pub(super) fn is_offline(&self) -> Option<bool> {
        self.primed.then(|| self.confirmed.is_none())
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
/// definition: the API endpoint the stream is already bound to. Parsing goes
/// through `Url` so literal IPv6 hosts keep their brackets, userinfo never
/// leaks into the authority, and the fallback port follows the scheme
/// (`http` means 80, not 443).
pub(super) fn route_target(server_url: &str) -> Option<String> {
    let named = |candidate: &str| {
        url::Url::parse(candidate)
            .ok()
            .filter(|url| url.host_str().is_some_and(|host| !host.is_empty()))
    };
    // A value that already looks absolute must stand on its own: prefixing it
    // again would let the parser read the scheme as a host ("https://" turning
    // into "https:443"). Only bare authorities get the implicit https.
    let url = named(server_url).or_else(|| {
        if server_url.contains("://") {
            None
        } else {
            named(&format!("https://{server_url}"))
        }
    })?;
    let host = url.host_str()?;
    let port = url.port_or_known_default().unwrap_or(443);
    // `host_str` already carries the brackets for IPv6 literals; rewrapping
    // them would produce "[[...]]" no resolver accepts.
    Some(if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    })
}

/// One route sample per call. The socket is created fresh every time because
/// a connected UDP socket pins its outbound path and would never observe the
/// handover. Name resolution never runs on the caller's thread — the poll tick
/// drives the UI — so a lookup happens on a short-lived background thread and
/// the probe works off the cached answers until they fail or expire. While the
/// very first lookup is still running there is nothing to measure and the
/// sample is `None`: pretending otherwise would prime the tracker on a fake
/// offline baseline and signal a phantom `Returned` at every startup. Once
/// addresses are known, any sample without a live route reports offline.
pub(super) struct RouteProbe {
    target: String,
    /// Cached answers for `target`, in resolver order (IPv6-first on
    /// dual-stack networks). Probing rotates over them, so a dead family
    /// still finds the route behind the other one.
    addresses: Vec<SocketAddr>,
    /// Last address that produced a route (or the rotation cursor after a
    /// miss), so repeated samples keep affinity with the working family.
    rotate: usize,
    resolved_at: Option<Instant>,
    /// Present while a background lookup is running.
    resolution: Option<Receiver<Vec<SocketAddr>>>,
    /// Not before this instant after a failed or forced lookup.
    retry_after: Option<Instant>,
}

impl RouteProbe {
    pub(super) fn new(target: &str) -> Self {
        Self {
            target: target.to_owned(),
            addresses: Vec::new(),
            rotate: 0,
            resolved_at: None,
            resolution: None,
            retry_after: None,
        }
    }

    pub(super) fn target(&self) -> &str {
        &self.target
    }

    pub(super) fn sample(&mut self, now: Instant) -> Option<ProbeOutcome> {
        self.accept_lookup(now);
        if self.addresses.is_empty() && self.resolution.is_some() {
            // First lookup (e.g. right after login) is still on its way.
            return None;
        }
        if let Some(via) = probe_routes(&self.addresses, &mut self.rotate, &mut route_via) {
            return Some(ProbeOutcome::Online { via });
        }
        // Every cached address is unroutable: the answer may predate a
        // handover, so refresh (paced) instead of trusting a stale IP forever.
        let forced_refresh = !self.addresses.is_empty();
        if self.lookup_due(now, forced_refresh) {
            self.start_lookup();
            if forced_refresh {
                self.retry_after = Some(now + DNS_RETRY_AFTER);
            }
        }
        Some(ProbeOutcome::Offline)
    }

    fn accept_lookup(&mut self, now: Instant) {
        let arrived = self.resolution.as_ref().map(|receiver| receiver.try_recv());
        match arrived {
            Some(Ok(addresses)) if !addresses.is_empty() => {
                self.resolution = None;
                self.addresses = addresses;
                self.rotate = 0;
                self.resolved_at = Some(now);
                self.retry_after = None;
            }
            Some(Ok(_)) | Some(Err(TryRecvError::Disconnected)) => {
                self.resolution = None;
                self.retry_after = Some(now + DNS_RETRY_AFTER);
            }
            _ => {}
        }
    }

    fn lookup_due(&self, now: Instant, probes_failed: bool) -> bool {
        // One lookup at a time: a second thread would only race the first for
        // the cache, and the tick must never wait on either.
        if self.resolution.is_some() || self.retry_after.is_some_and(|due| now < due) {
            return false;
        }
        if self.addresses.is_empty() || probes_failed {
            return true;
        }
        !self
            .resolved_at
            .is_some_and(|at| now.saturating_duration_since(at) < DNS_TTL)
    }

    fn start_lookup(&mut self) {
        let (sender, receiver) = mpsc::channel();
        let target = self.target.clone();
        let spawned = std::thread::Builder::new()
            .name("route-dns".into())
            .spawn(move || {
                let addresses = target
                    .to_socket_addrs()
                    .map(|iter| iter.take(DNS_MAX_ADDRESSES).collect())
                    .unwrap_or_default();
                let _ = sender.send(addresses);
            });
        match spawned {
            Ok(_) => self.resolution = Some(receiver),
            // No thread: treat it like a failed lookup so the backoff applies.
            Err(_) => self.retry_after = Some(Instant::now() + DNS_RETRY_AFTER),
        }
    }
}

/// Try the cached addresses in rotation and return the local source address of
/// the first one that has a route. Pure behind the `route_via` closure so the
/// family fallback is testable without touching a socket: an IPv6-first answer
/// whose v6 route is dead must still find the v4 address behind the name.
fn probe_routes(
    addresses: &[SocketAddr],
    rotate: &mut usize,
    route_via: &mut dyn FnMut(SocketAddr) -> Option<String>,
) -> Option<String> {
    let len = addresses.len();
    for offset in 0..len {
        let index = (*rotate + offset) % len;
        if let Some(via) = route_via(addresses[index]) {
            *rotate = index;
            return Some(via);
        }
    }
    if len > 0 {
        *rotate = (*rotate + 1) % len;
    }
    None
}

/// Bind an ephemeral socket, then `connect` it: the connect is a pure kernel
/// route lookup, no packet ever leaves, and the socket's local address is the
/// source address of the route that was picked. The socket must match the
/// address family: connecting an AF_INET socket to a v6 target fails outright.
fn route_via(addr: SocketAddr) -> Option<String> {
    let unspecified = SocketAddr::new(
        if addr.ip().is_ipv6() {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        },
        0,
    );
    UdpSocket::bind(unspecified)
        .and_then(|socket| socket.connect(addr).map(|()| socket))
        .and_then(|socket| socket.local_addr())
        .ok()
        .map(|local| local.ip().to_string())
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

    #[test]
    fn route_target_handles_ipv6_userinfo_and_scheme_ports() {
        // Literal IPv6 hosts keep their brackets: `2001:db8::1:443` is not an
        // authority any resolver could parse back.
        assert_eq!(
            route_target("https://[2001:db8::1]/api").as_deref(),
            Some("[2001:db8::1]:443")
        );
        assert_eq!(route_target("http://[::1]/").as_deref(), Some("[::1]:80"));
        assert_eq!(
            route_target("http://[::1]:8093/x").as_deref(),
            Some("[::1]:8093")
        );
        // Credentials in the URL are userinfo, not part of the authority.
        assert_eq!(
            route_target("https://user:pass@adult.example/api").as_deref(),
            Some("adult.example:443")
        );
        // `http` without a port means 80; probing 443 would measure a route
        // the client never takes.
        assert_eq!(
            route_target("http://adult.example/").as_deref(),
            Some("adult.example:80")
        );
        assert_eq!(route_target("not a url"), None);
        assert_eq!(route_target("://adult.example"), None);
    }

    #[test]
    fn a_cooldown_suppressed_return_still_clears_the_offline_state() {
        let t0 = Instant::now();
        assert_eq!(LinkTracker::default().is_offline(), None);
        let mut tracker = tracker_at(t0);
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(2)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(ProbeOutcome::Offline, t0 + Duration::from_secs(3)),
            LinkSignal::Lost
        );
        assert_eq!(tracker.is_offline(), Some(true));
        // The link is back inside the cooldown window: no second signal may
        // fire, but the state itself has to move — a mirror stuck on `true`
        // held every later retry until the app restarted.
        assert_eq!(
            tracker.observe(online("b"), t0 + Duration::from_secs(4)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.observe(online("b"), t0 + Duration::from_secs(5)),
            LinkSignal::None
        );
        assert_eq!(
            tracker.is_offline(),
            Some(false),
            "signals are rate limited, the offline state is not"
        );
        assert_eq!(
            tracker.epoch(),
            0,
            "a suppressed return must not bump the epoch"
        );
    }

    fn addrs(list: &[&str]) -> Vec<SocketAddr> {
        list.iter().map(|addr| addr.parse().unwrap()).collect()
    }

    #[test]
    fn an_ipv6_first_answer_falls_back_to_the_ipv4_route() {
        // Fake the kernel: on this network IPv6 has no route out, so only the
        // second cached address can answer. The old single-address cache would
        // have called the link dead forever.
        let addresses = addrs(&["[2001:db8::1]:443", "203.0.113.7:443"]);
        let mut rotate = 0;
        let mut connect = |addr: SocketAddr| (!addr.ip().is_ipv6()).then(|| "10.0.0.7".to_string());
        assert_eq!(
            probe_routes(&addresses, &mut rotate, &mut connect).as_deref(),
            Some("10.0.0.7")
        );
        // The working family keeps affinity for the next sample.
        assert_eq!(rotate, 1);
    }

    #[test]
    fn a_dead_cache_rotates_and_reports_no_route() {
        let addresses = addrs(&["203.0.113.7:443", "203.0.113.8:443"]);
        let mut rotate = 0;
        let mut connect = |_: SocketAddr| None;
        assert_eq!(probe_routes(&addresses, &mut rotate, &mut connect), None);
        assert_eq!(rotate, 1);
        // An empty cache (first lookup still in flight) must not divide by zero.
        let mut rotate = 0;
        assert_eq!(probe_routes(&[], &mut rotate, &mut connect), None);
    }

    #[test]
    fn a_pending_first_lookup_is_no_sample_at_all() {
        let now = Instant::now();
        let mut probe = RouteProbe::new("adult.example:443");
        let (sender, receiver) = mpsc::channel();
        probe.resolution = Some(receiver);
        // A resolver that has not answered must not block the tick, and must
        // not be dressed up as a dead link either.
        assert_eq!(probe.sample(now), None);
        assert_eq!(probe.addresses.len(), 0);
        drop(sender);
    }

    #[test]
    fn a_finished_lookup_fills_the_cache_and_clears_the_inflight_flag() {
        let now = Instant::now();
        let mut probe = RouteProbe::new("adult.example:443");
        let (sender, receiver) = mpsc::channel();
        probe.resolution = Some(receiver);
        sender.send(addrs(&["203.0.113.7:443"])).unwrap();
        probe.accept_lookup(now);
        assert_eq!(probe.addresses.len(), 1);
        assert!(probe.resolution.is_none());
        assert_eq!(probe.resolved_at, Some(now));
        assert_eq!(probe.retry_after, None);
        // An empty answer is a failed lookup: backoff, cache untouched.
        let (sender, receiver) = mpsc::channel();
        probe.resolution = Some(receiver);
        sender.send(Vec::new()).unwrap();
        probe.accept_lookup(now + Duration::from_secs(1));
        assert!(probe.resolution.is_none());
        assert_eq!(probe.addresses.len(), 1);
        assert_eq!(
            probe.retry_after,
            Some(now + Duration::from_secs(1) + DNS_RETRY_AFTER)
        );
    }

    #[test]
    fn dns_refresh_is_polite_not_per_tick() {
        let now = Instant::now();
        let v6: SocketAddr = "[2001:db8::1]:443".parse().unwrap();

        // Nothing cached: a lookup is due, paced by the failure backoff so a
        // dead resolver is not hammered on every tick.
        let mut probe = RouteProbe {
            target: "adult.example:443".into(),
            addresses: Vec::new(),
            rotate: 0,
            resolved_at: None,
            resolution: None,
            retry_after: None,
        };
        assert!(probe.lookup_due(now, false));
        probe.retry_after = Some(now + DNS_RETRY_AFTER);
        assert!(!probe.lookup_due(now, false));
        assert!(probe.lookup_due(now + DNS_RETRY_AFTER, false));

        // A fresh cache answers from the list; a dead connect sweep still
        // refreshes early because the answer may predate a handover.
        probe.retry_after = None;
        probe.addresses = vec![v6];
        probe.resolved_at = Some(now - Duration::from_secs(5));
        assert!(!probe.lookup_due(now, false));
        assert!(
            probe.lookup_due(now, true),
            "all cached routes dead must re-resolve"
        );
        // Expired answers refresh even while probes keep working.
        assert!(probe.lookup_due(now + DNS_TTL, false));

        // While a background lookup runs, no second one starts.
        let (sender, receiver) = mpsc::channel::<Vec<SocketAddr>>();
        probe.resolution = Some(receiver);
        assert!(!probe.lookup_due(now + DNS_TTL * 2, true));
        drop(sender);
    }
}
