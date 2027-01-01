//! Who gets a connection.
//!
//! A flood of packets is for the
//! network upstream of the server to stop (a host's scrubbing, a firewall's rate limits); what the
//! server does is keep a flood of *connections* from crowding the players out:
//! - **Retry under load.** With more than [`Limits::retry_above`] handshakes under way, an address
//!   that hasn't proved it hears back (QUIC's address validation) is sent a Retry first: a flood
//!   from spoofed addresses never gets as far as a handshake.
//! - **A share per address.** One address holds at most [`Limits::per_address`] connections,
//!   handshaking or open, and opens no more than that many each [`HANDSHAKE`] (a bucket that
//!   refills at that rate). Loopback is excepted: the server's own agents connect from it.
//! - **A ceiling.** At most [`Limits::connections`] in all, counted by the passes here; and at most
//!   [`Limits::quic_connections`] that QUIC really holds (`take_players`), so a connection that
//!   outlives its pass can't pile up unseen. QUIC keeps a closed connection for three probe
//!   timeouts after its pass is given back, which a peer can stretch to most of a minute (its
//!   `max_ack_delay`): the opening rate is what keeps one address from filling that count with
//!   connections it opens and closes, at most about `per_address × (1 + 49 s / HANDSHAKE)` of
//!   them, and the ceiling has room over the passes' for those that close in the ordinary way.
//! - **A share of the rooms.** One address has at most [`Limits::rooms_per_address`] rooms open
//!   that were opened for it by a code (`rooms.rs`). A room for whoever comes is opened only when
//!   every other is full, so those are bounded by the seats an address's connections can take.
//! - **A share of the seats kept.** Where a game keeps seats for lines that went, a kept seat has
//!   no connection to be counted by: an address with [`Limits::per_address`] of them kept is
//!   seated nowhere new until one is taken back or given up (`rooms.rs`, `KeptFor`).
//! - **A deadline.** A handshake, QUIC's and WebTransport's, finishes within [`HANDSHAKE`].
//! - **No pile of handshakes left half done.** The transport library keeps a connection whose
//!   peer left a stream's header half written, past its deadline and for as long as the peer
//!   keeps the line alive, and gives the server no hold on it to close it by (`tests/doors.rs`
//!   measures it). So while QUIC holds [`Limits::connections`] more than there are passes for,
//!   an address [`Limits::per_address`] of whose handshakes ran out of time since is let open no
//!   more, each of those held against it for [`STRIKE`]: one address leaves that many and three
//!   times its share at most (what it had under way as the pile began, its share out of time,
//!   and what it had under way as the last of those ran out), and after that one each
//!   [`STRIKE`], where it filled the ceiling in minutes. All that while whoever has
//!   not proved their address is sent a Retry first, so nobody's handshakes are counted against
//!   an address they only named. A player whose line is slow finished their handshake and is
//!   not counted; one whose handshake took longer than [`HANDSHAKE`] is, as one of their
//!   address's, for those five minutes: an address many share is refused only while that many
//!   of its handshakes ran out of time within them, and only while someone's pile lasts.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a connection's handshakes may take, QUIC's and then WebTransport's.
pub const HANDSHAKE: Duration = Duration::from_secs(5);

/// How long a handshake that ran out of time is held against its address while QUIC holds a pile
/// ([`Refusal::Stalled`]): short enough that the few of an honest address's lapse before they add
/// up to its share, long enough that an address leaving them on purpose adds one in that long.
pub const STRIKE: Duration = Duration::from_secs(300);

/// How many times the passes' ceiling QUIC may hold ([`Limits::quic_connections`]): room for the
/// connections closing (a few per address that comes and goes, and at most
/// `per_address × (1 + 49 s / HANDSHAKE)` from one that opens and closes as fast as it's let).
pub const QUIC_HEADROOM: u32 = 4;

/// How many connections the server takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Connections in all, handshaking or open.
    pub connections: u32,
    /// Connections QUIC holds in all, closing ones included: past this a new one is refused.
    pub quic_connections: u32,
    /// Connections from one address, and how many it may open each [`HANDSHAKE`]...
    pub per_address: u32,
    /// ...but loopback's, where the server's own agents connect from.
    pub loopback_excepted: bool,
    /// Handshakes under way past which an unvalidated address is sent a Retry first.
    pub retry_above: u32,
    /// Rooms one address may have open at once that it opened by a code, each charged to it
    /// until that room ends, and never more than half of [`Config::rooms`](crate::Config::rooms).
    /// Joining a room that is there is free, and so is playing with anyone. (Loopback is excepted
    /// from this too.)
    pub rooms_per_address: u32,
}

impl Default for Limits {
    fn default() -> Self {
        // A household or a campus behind one address brings a few.
        let connections = 512;
        Self {
            connections,
            quic_connections: connections * QUIC_HEADROOM,
            per_address: 8,
            loopback_excepted: true,
            retry_above: 32,
            // Two groups of friends in one house; and eight addresses to take the default 16.
            rooms_per_address: 2,
        }
    }
}

/// What to do with a connection attempt.
#[derive(Debug)]
pub enum Verdict {
    /// In, for as long as the [`Pass`] is kept.
    Admit(Pass),
    /// Ask it to prove its address first (a QUIC Retry).
    Retry,
    Refuse(Refusal),
}

/// Why a connection attempt was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The server has all the connections it takes.
    Full,
    /// Its address holds its share.
    Address,
    /// Its address has opened its share this [`HANDSHAKE`].
    Pace,
    /// Its address left its share of handshakes half done in the last [`STRIKE`], and QUIC holds
    /// a pile of such.
    Stalled,
}

/// What one address holds, and how many more it may open now.
#[derive(Debug)]
struct Holder {
    held: u32,
    /// Handshakes of its that ran out of time while QUIC held a pile without a pass, each
    /// lapsing over a [`STRIKE`], as of `at`.
    stalled: f64,
    /// Connections it may open now (a bucket of `per_address` refilling at `per_address` a
    /// [`HANDSHAKE`]), as of `at`.
    opens: f64,
    at: Instant,
}

impl Holder {
    /// Its bucket refilled to `now`, and what is held against it lapsed.
    fn refill(&mut self, now: Instant, per_address: u32) {
        let rate = f64::from(per_address) / HANDSHAKE.as_secs_f64();
        let gap = now.saturating_duration_since(self.at).as_secs_f64();
        self.opens = (self.opens + gap * rate).min(f64::from(per_address));
        self.stalled = (self.stalled - gap / STRIKE.as_secs_f64()).max(0.0);
        self.at = self.at.max(now);
    }

    /// Holds nothing and could open its whole share: no need to remember it.
    fn idle(&self, now: Instant, per_address: u32) -> bool {
        let rate = f64::from(per_address) / HANDSHAKE.as_secs_f64();
        let gap = now.saturating_duration_since(self.at).as_secs_f64();
        self.held == 0
            && self.stalled <= gap / STRIKE.as_secs_f64()
            && self.opens + gap * rate >= f64::from(per_address)
    }
}

/// The addresses heard from, and when those holding nothing were last forgotten.
#[derive(Debug)]
struct Addresses {
    by_ip: HashMap<IpAddr, Holder>,
    swept: Instant,
}

/// The connections the server holds, in all and by address.
#[derive(Debug)]
pub struct Admission {
    limits: Limits,
    by_address: Mutex<Addresses>,
    open: AtomicU32,
    handshaking: AtomicU32,
    /// Connections QUIC holds, as last told ([`quic_holds`](Self::quic_holds)).
    quic: AtomicU32,
}

impl Admission {
    pub fn new(limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            limits,
            by_address: Mutex::new(Addresses { by_ip: HashMap::new(), swept: Instant::now() }),
            open: AtomicU32::new(0),
            handshaking: AtomicU32::new(0),
            quic: AtomicU32::new(0),
        })
    }

    /// QUIC holds `n` connections now: those over the passes are closing, or were left by
    /// handshakes that ran out of time.
    pub fn quic_holds(&self, n: usize) {
        self.quic.store(u32::try_from(n).unwrap_or(u32::MAX), Ordering::Relaxed);
    }

    /// A connection attempt from `ip`; `validated`: it has proved it hears back at that address.
    pub fn admit(self: &Arc<Self>, ip: IpAddr, validated: bool) -> Verdict {
        self.admit_at(ip, validated, Instant::now())
    }

    fn admit_at(self: &Arc<Self>, ip: IpAddr, validated: bool, now: Instant) -> Verdict {
        let ip = ip.to_canonical();
        let local = ip.is_loopback() && self.limits.loopback_excepted;
        let ip = whose(ip);
        let per_address = self.limits.per_address;
        let mut addresses = self.by_address.lock().unwrap_or_else(|e| e.into_inner());
        // A pile of connections with no pass: what stalled handshakes leave, if anything does.
        let open = self.open.load(Ordering::Relaxed);
        let piling = self.quic.load(Ordering::Relaxed).saturating_sub(open) >= self.limits.connections;
        // Those holding nothing are forgotten once their buckets are full again.
        if now.saturating_duration_since(addresses.swept) >= HANDSHAKE {
            addresses.swept = now;
            if !piling {
                addresses.by_ip.values_mut().for_each(|h| h.stalled = 0.0);
            }
            addresses.by_ip.retain(|_, h| !h.idle(now, per_address));
        }
        if open >= self.limits.connections {
            return Verdict::Refuse(Refusal::Full);
        }
        let mut holder = addresses.by_ip.remove(&ip).unwrap_or(Holder {
            held: 0,
            stalled: 0.0,
            opens: f64::from(per_address),
            at: now,
        });
        holder.refill(now, per_address);
        if !piling {
            holder.stalled = 0.0;
        }
        let verdict = if !local && holder.held >= per_address {
            Verdict::Refuse(Refusal::Address)
        } else if !local && holder.stalled + 1.0 > f64::from(per_address) {
            // (Until one of its share has lapsed whole, not the moment the last began to.)
            Verdict::Refuse(Refusal::Stalled)
        } else if !local && holder.opens < 1.0 {
            Verdict::Refuse(Refusal::Pace)
        } else if !validated
            && (piling || self.handshaking.load(Ordering::Relaxed) >= self.limits.retry_above)
        {
            // (While a pile lasts too: a handshake out of time is then held against its address,
            // which must not be one that someone else only wrote on a packet.)
            Verdict::Retry
        } else {
            holder.held += 1;
            if !local {
                holder.opens -= 1.0;
            }
            self.open.fetch_add(1, Ordering::Relaxed);
            self.handshaking.fetch_add(1, Ordering::Relaxed);
            Verdict::Admit(Pass { admission: self.clone(), ip, handshaking: true, struck: piling })
        };
        // An address heard from but holding nothing is kept only while its bucket isn't full.
        if !holder.idle(now, per_address) {
            addresses.by_ip.insert(ip, holder);
        }
        verdict
    }

    /// What it takes.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Connections held, handshaking or open.
    pub fn open(&self) -> u32 {
        self.open.load(Ordering::Relaxed)
    }

    /// Handshakes under way.
    pub fn handshaking(&self) -> u32 {
        self.handshaking.load(Ordering::Relaxed)
    }

    /// Distinct addresses holding connections.
    pub fn addresses(&self) -> usize {
        self.by_address.lock().map_or(0, |a| a.by_ip.values().filter(|h| h.held > 0).count())
    }
}

/// Whom a connection from `ip` (canonical) counts against: an IPv4 address, or an IPv6 address's
/// /64, which is what one subscriber is given (a host can take any address in it).
pub(crate) fn whose(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !(u128::from(u64::MAX)))),
        v4 => v4,
    }
}

/// A connection's place, given back when it's dropped.
#[derive(Debug)]
pub struct Pass {
    admission: Arc<Admission>,
    ip: IpAddr,
    handshaking: bool,
    /// Let in while QUIC held a pile, its address proved: out of time, it is held against it.
    struck: bool,
}

impl Pass {
    /// Its handshakes are done.
    pub fn established(&mut self) {
        if std::mem::take(&mut self.handshaking) {
            self.admission.handshaking.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Pass {
    /// Its handshakes ran out of time: the library may hold the connection yet.
    pub fn stalled(&self) {
        if !self.struck {
            return;
        }
        let a = &self.admission;
        let mut addresses = a.by_address.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = addresses.by_ip.get_mut(&self.ip) {
            h.refill(Instant::now(), a.limits.per_address);
            h.stalled += 1.0;
        }
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        self.established();
        let a = &self.admission;
        a.open.fetch_sub(1, Ordering::Relaxed);
        let mut addresses = a.by_address.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = addresses.by_ip.get_mut(&self.ip) {
            h.held = h.held.saturating_sub(1);
            // Its bucket stays until it's full again: closing doesn't give back what opening took.
            if h.idle(Instant::now(), a.limits.per_address) {
                addresses.by_ip.remove(&self.ip);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([203, 0, 113, last])
    }

    fn admit(a: &Arc<Admission>, from: IpAddr) -> Option<Pass> {
        match a.admit(from, true) {
            Verdict::Admit(p) => Some(p),
            _ => None,
        }
    }

    #[test]
    fn an_address_gets_its_share_and_no_more() {
        let a = Admission::new(Limits {
            connections: 100,
            per_address: 3,
            retry_above: 100,
            ..Limits::default()
        });
        let mut held: Vec<Pass> = (0..3).map(|_| admit(&a, ip(1)).unwrap()).collect();
        assert!(matches!(a.admit(ip(1), true), Verdict::Refuse(Refusal::Address)));
        // Another address is let in.
        let other = admit(&a, ip(2)).unwrap();
        assert_eq!((a.open(), a.addresses()), (4, 2));
        // A connection closing makes room for its address again, once it may open another.
        held.pop();
        let later = Instant::now() + HANDSHAKE;
        assert!(matches!(a.admit_at(ip(1), true, later), Verdict::Admit(_)));
        drop(other);
        assert_eq!(a.addresses(), 1);
    }

    #[test]
    fn an_address_opens_its_share_a_handshake_and_no_faster() {
        let a = Admission::new(Limits {
            connections: 100,
            per_address: 2,
            loopback_excepted: true,
            retry_above: 100,
            ..Limits::default()
        });
        let t0 = Instant::now();
        let opens = |at: Duration| match a.admit_at(ip(1), true, t0 + at) {
            Verdict::Admit(p) => drop(p),
            Verdict::Refuse(why) => panic!("refused {why:?} at {at:?}"),
            Verdict::Retry => panic!("retry"),
        };
        let refused =
            |at: Duration| matches!(a.admit_at(ip(1), true, t0 + at), Verdict::Refuse(Refusal::Pace));
        // Opening and closing at once, as fast as it can: its share, then no more...
        opens(Duration::ZERO);
        opens(Duration::ZERO);
        assert!(refused(Duration::ZERO), "a third went through the same instant");
        // ...but one more each half of a handshake (two a handshake).
        assert!(refused(HANDSHAKE / 4));
        opens(HANDSHAKE / 2);
        assert!(refused(HANDSHAKE / 2));
        opens(HANDSHAKE);
        // Over a minute flat out, at most its share each handshake: what one address can leave
        // in QUIC's count while its closed connections drain.
        let mut n = 0;
        for ms in (5_000..65_000).step_by(10) {
            if let Verdict::Admit(p) = a.admit_at(ip(1), true, t0 + Duration::from_millis(ms)) {
                n += 1;
                drop(p);
            }
        }
        assert!(n <= 2 * 60 / HANDSHAKE.as_secs() as u32 + 2, "{n} opened in a minute");
        // Loopback, where the server's own agents connect from, has no rate.
        for _ in 0..10 {
            assert!(matches!(a.admit_at(IpAddr::from([127, 0, 0, 1]), true, t0), Verdict::Admit(_)));
        }
        // An address that went quiet is forgotten once its share is whole again.
        let quiet = t0 + Duration::from_secs(80);
        assert!(matches!(a.admit_at(ip(2), true, quiet), Verdict::Admit(_)));
        let remembered: Vec<IpAddr> = a.by_address.lock().unwrap().by_ip.keys().copied().collect();
        assert_eq!(remembered, [ip(2)], "addresses holding nothing, their share whole, are still remembered");
    }

    #[test]
    fn an_address_that_leaves_handshakes_half_done_opens_no_more_while_they_pile_up() {
        let a = Admission::new(Limits { connections: 10, per_address: 2, ..Limits::default() });
        let t0 = Instant::now();
        let at = |k: u32| t0 + HANDSHAKE * k;
        let stall = |from: IpAddr, k: u32| match a.admit_at(from, true, at(k)) {
            Verdict::Admit(p) => p.stalled(),
            other => panic!("{other:?}"),
        };
        // Its share of handshakes out of time, twice over; QUIC holds nothing it has no pass for.
        (0..4).for_each(|k| stall(ip(1), k));
        assert!(matches!(a.admit_at(ip(1), true, at(4)), Verdict::Admit(_)), "refused with no pile");
        // A pile, ten connections that are nobody's, and its share out of time again.
        a.quic_holds(10);
        stall(ip(1), 5);
        stall(ip(1), 6);
        assert!(matches!(a.admit_at(ip(1), true, at(7)), Verdict::Refuse(Refusal::Stalled)));
        assert!(matches!(a.admit_at(ip(1), true, at(40)), Verdict::Refuse(Refusal::Stalled)));
        // Someone else comes in all the while, one whose own handshake ran out of time too, and
        // this machine's own agents whatever theirs did.
        stall(ip(2), 40);
        assert!(matches!(a.admit_at(ip(2), true, at(41)), Verdict::Admit(_)));
        (0..3).for_each(|_| stall(IpAddr::from([127, 0, 0, 1]), 41));
        assert!(matches!(a.admit_at(IpAddr::from([127, 0, 0, 1]), true, at(41)), Verdict::Admit(_)));
        // One of its share lapsed, it may try once more, and is held to that.
        stall(ip(1), 6 + 61);
        assert!(matches!(a.admit_at(ip(1), true, at(68)), Verdict::Refuse(Refusal::Stalled)));
        // The pile gone, it is as anyone, and forgotten like anyone.
        a.quic_holds(9);
        assert!(matches!(a.admit_at(ip(1), true, at(69)), Verdict::Admit(_)));
        assert!(matches!(a.admit_at(ip(3), true, at(90)), Verdict::Admit(_)));
        assert_eq!(a.by_address.lock().unwrap().by_ip.len(), 1);
    }

    #[test]
    fn an_address_someone_only_named_is_not_refused_for_their_handshakes() {
        let a = Admission::new(Limits { connections: 10, per_address: 2, ..Limits::default() });
        let t0 = Instant::now();
        a.quic_holds(10);
        // While a pile lasts, packets that name an address and never answer get a Retry, no
        // handshake: nothing runs out of time in that address's name...
        for k in 0..4 {
            match a.admit_at(ip(1), false, t0 + HANDSHAKE * k) {
                Verdict::Retry => {}
                Verdict::Admit(p) => p.stalled(),
                Verdict::Refuse(why) => panic!("refused {why:?}"),
            }
        }
        // ...and whoever is really there, having answered the Retry, comes in.
        assert!(matches!(a.admit_at(ip(1), true, t0 + HANDSHAKE * 4), Verdict::Admit(_)));
        // Nor is what ran out of time before the pile held against anyone once there is one.
        a.quic_holds(0);
        let before: Vec<Pass> = (0..2).filter_map(|_| admit(&a, ip(2))).collect();
        a.quic_holds(10);
        before.iter().for_each(Pass::stalled);
        drop(before);
        assert!(matches!(a.admit_at(ip(2), true, t0 + HANDSHAKE * 4), Verdict::Admit(_)));
    }

    #[test]
    fn an_address_many_share_is_not_refused_for_the_odd_handshake_out_of_time() {
        // Someone's pile for a week; one attempt a minute from an address, one in fifty of
        // them out of time and the rest shaken.
        let a = Admission::new(Limits::default());
        a.quic_holds(Limits::default().connections as usize);
        let t0 = Instant::now();
        let (mut refused, mut first) = (0, None);
        for minute in 0..7 * 24 * 60u32 {
            match a.admit_at(ip(1), true, t0 + Duration::from_secs(60) * minute) {
                Verdict::Admit(p) if minute % 50 == 0 => p.stalled(),
                Verdict::Admit(mut p) => p.established(),
                _ => {
                    refused += 1;
                    first.get_or_insert(minute);
                }
            }
        }
        println!("a week, one handshake in fifty out of time: refused {refused}, first at minute {first:?}");
        assert_eq!(refused, 0, "first at minute {first:?}");
    }

    #[test]
    fn what_one_address_leaves_half_done_is_bounded_and_then_slow() {
        // One address opens whenever it is let and leaves every handshake to run out of time,
        // each kept by QUIC ever after.
        let limits = Limits::default();
        let a = Admission::new(limits);
        let t0 = Instant::now();
        let mut under_way: Vec<(Duration, Pass)> = vec![];
        let (mut left, mut refused, mut at_first) = (0usize, None, 0);
        let day = Duration::from_secs(24 * 3600);
        let mut now = Duration::ZERO;
        while now <= day {
            under_way.retain(|(since, pass)| {
                let out = now >= *since + HANDSHAKE;
                if out {
                    pass.stalled();
                    left += 1;
                }
                !out
            });
            a.quic_holds(left + under_way.len());
            match a.admit_at(ip(1), true, t0 + now) {
                Verdict::Admit(p) => under_way.push((now, p)),
                Verdict::Refuse(Refusal::Stalled) => _ = refused.get_or_insert(now),
                _ => {}
            }
            // (What it has left once those under way at its first refusal ran out too.)
            if refused.is_some_and(|first| now == first + HANDSHAKE * 2) {
                at_first = left;
            }
            now += Duration::from_millis(100);
        }
        let most = (limits.connections + 3 * limits.per_address) as usize;
        let (after, first) = (left - at_first, refused.unwrap_or(day).as_secs());
        println!(
            "one address, every handshake left half done: refused {first} s in with {at_first} left (said: {most} at most), {after} more in the rest of a day, of {} QUIC may hold",
            limits.quic_connections
        );
        assert!(at_first <= most, "it left {at_first}");
        assert!(after <= (day.as_secs() / STRIKE.as_secs()) as usize + limits.per_address as usize);
        assert!(left < limits.quic_connections as usize, "it filled QUIC in a day");
    }

    #[test]
    fn an_address_is_counted_as_its_subscriber() {
        let a = Admission::new(Limits { per_address: 2, ..Limits::default() });
        // IPv4 as itself, mapped into IPv6 or not.
        let v4 = admit(&a, ip(1)).unwrap();
        let mapped = admit(&a, IpAddr::V6(Ipv6Addr::from([0, 0, 0, 0, 0, 0xffff, 0xcb00, 0x7101]))).unwrap();
        assert!(matches!(a.admit(ip(1), true), Verdict::Refuse(Refusal::Address)));
        // IPv6 by its /64: a host hopping addresses within it is one subscriber.
        let net = |host: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, host));
        let held: Vec<Pass> = (1..=2).map(|h| admit(&a, net(h)).unwrap()).collect();
        assert!(matches!(a.admit(net(3), true), Verdict::Refuse(Refusal::Address)));
        assert!(admit(&a, IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 3, 0, 0, 0, 1))).is_some());
        // Loopback mapped into IPv6 is loopback.
        let local: Vec<Pass> = (0..4)
            .map(|_| admit(&a, IpAddr::V6(Ipv6Addr::from([0, 0, 0, 0, 0, 0xffff, 0x7f00, 1]))).unwrap())
            .collect();
        drop((v4, mapped, held, local));
    }

    #[test]
    fn loopback_is_excepted_but_not_from_the_ceiling() {
        let a =
            Admission::new(Limits { connections: 5, per_address: 2, retry_above: 100, ..Limits::default() });
        let local: Vec<Pass> = (0..5).map(|_| admit(&a, IpAddr::from([127, 0, 0, 1])).unwrap()).collect();
        assert!(matches!(a.admit(IpAddr::from([127, 0, 0, 1]), true), Verdict::Refuse(Refusal::Full)));
        assert!(matches!(a.admit(ip(9), true), Verdict::Refuse(Refusal::Full)));
        drop(local);
        assert_eq!((a.open(), a.handshaking(), a.addresses()), (0, 0, 0));
    }

    #[test]
    fn under_load_an_unproved_address_is_asked_to_retry() {
        let a = Admission::new(Limits {
            connections: 100,
            per_address: 100,
            retry_above: 2,
            ..Limits::default()
        });
        let mut first: Vec<Pass> = (0..2).map(|k| admit(&a, ip(k)).unwrap()).collect();
        assert_eq!(a.handshaking(), 2);
        // Two handshakes under way: a new address must prove itself; one that has comes in.
        assert!(matches!(a.admit(ip(7), false), Verdict::Retry));
        let proved = admit(&a, ip(7)).unwrap();
        // Handshakes done, the load is off: no Retry.
        for p in &mut first {
            p.established();
        }
        drop(proved);
        assert_eq!(a.handshaking(), 0);
        assert!(matches!(a.admit(ip(8), false), Verdict::Admit(_)));
    }
}
