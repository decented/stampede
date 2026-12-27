//! Peers that have reached a room's door and not yet asked to play.
//!
//! Anyone nearby can connect without signing in, and every connection holds
//! one of the room's few places. So a peer that says nothing is let go after a
//! while, and sooner when the room is full. It is never banned: a phone that
//! went to sleep half way in may come back.
//!
//! This is only bookkeeping, on the time and the place count it is given.
//! [`crate::net::QuicHost`] tells it who came, who asked to play and who left,
//! and disconnects whoever it names. It is link state, in no checkpoint.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::transport::PeerKey;

/// How long a peer may keep a place without a seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patience {
    /// Let go after this, whatever happens.
    pub limit: Duration,
    /// Safe for this long even when someone else needs the place. Equal to
    /// `limit` for a peer that waits on a person's answer, not on its own app.
    pub grace: Duration,
}

/// For a peer that has not said hello. The app says it as soon as it is in, so
/// this only has to outlast a slow link.
pub const HELLO: Patience = Patience { limit: Duration::from_secs(10), grace: Duration::from_secs(2) };

/// After a silent peer was let go, how long the last free place is kept for
/// people who are signed in, and its key counts as one that wastes places.
const WARY: Duration = Duration::from_secs(60);
/// A longer gap than this between two looks is time this phone was not
/// listening (asleep, or loading a track), so it counts against nobody.
const PAUSE: Duration = Duration::from_secs(1);
/// Keys remembered at once.
const LAPSED_MAX: usize = 64;

/// Why a waiting peer is let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetGo {
    /// It used up its time.
    TooLong,
    /// The room is full and it was not using its place.
    PlaceNeeded,
}

struct Wait {
    key: [u8; 32],
    approved: bool,
    since: Instant,
    patience: Patience,
}

/// Everyone at the door. Every `taken` below is the number of connections the
/// room has at that moment, seated and waiting together.
pub struct Waiting {
    /// How many connections the room takes.
    places: usize,
    peers: HashMap<PeerKey, Wait>,
    /// Keys lately let go for saying nothing, and when.
    lapsed: HashMap<[u8; 32], Instant>,
    looked: Option<Instant>,
}

impl Waiting {
    pub fn new(places: usize) -> Self {
        Waiting { places, peers: HashMap::new(), lapsed: HashMap::new(), looked: None }
    }

    /// `peer` connected. `false`: turn it away, because it would take the last
    /// place just after others wasted theirs, and it is not signed in or was
    /// one of them.
    #[must_use]
    pub fn arrived(&mut self, peer: PeerKey, key: [u8; 32], approved: bool, patience: Patience, now: Instant, taken: usize) -> bool {
        self.lapsed.retain(|_, at| now.saturating_duration_since(*at) < WARY);
        let trusted = approved && !self.lapsed.contains_key(&key);
        let place_coming = self.peers.values().any(|w| now.saturating_duration_since(w.since) >= w.patience.grace);
        if taken >= self.places && !self.lapsed.is_empty() && !trusted && !place_coming {
            return false;
        }
        self.peers.insert(peer, Wait { key, approved, since: now, patience });
        true
    }

    pub fn is_waiting(&self, peer: PeerKey) -> bool {
        self.peers.contains_key(&peer)
    }

    /// `peer` did what was waited for.
    pub fn done(&mut self, peer: PeerKey) {
        if let Some(w) = self.peers.remove(&peer) {
            self.lapsed.remove(&w.key);
        }
    }

    /// `peer` went by itself. Going and coming back does not earn a new wait.
    pub fn left(&mut self, peer: PeerKey, now: Instant) {
        if let Some(w) = self.peers.remove(&peer) {
            if now.saturating_duration_since(w.since) >= w.patience.grace {
                self.lapse(w.key, now);
            }
        }
    }

    /// Who to let go now; they are forgotten here. Ask only once everything
    /// that has arrived has been read, so nobody goes whose hello is waiting.
    pub fn overdue(&mut self, now: Instant, taken: usize) -> Vec<(PeerKey, LetGo)> {
        if let Some(gap) = self.looked.replace(now).map(|at| now.saturating_duration_since(at)).filter(|gap| *gap > PAUSE) {
            for w in self.peers.values_mut() {
                w.since = (w.since + gap).min(now);
            }
        }
        let age = |w: &Wait| now.saturating_duration_since(w.since);
        let mut go: Vec<(PeerKey, LetGo)> =
            self.peers.iter().filter(|(_, w)| age(w) >= w.patience.limit).map(|(&p, _)| (p, LetGo::TooLong)).collect();
        if go.is_empty() && taken >= self.places {
            // One place is enough: whoever is not signed in first, then the longest there.
            let next = self.peers.iter().filter(|(_, w)| age(w) >= w.patience.grace).min_by_key(|(_, w)| (w.approved, w.since));
            go.extend(next.map(|(&p, _)| (p, LetGo::PlaceNeeded)));
        }
        go.sort_unstable_by_key(|(p, _)| *p);
        for (peer, _) in &go {
            if let Some(w) = self.peers.remove(peer) {
                self.lapse(w.key, now);
            }
        }
        go
    }

    fn lapse(&mut self, key: [u8; 32], now: Instant) {
        if self.lapsed.len() >= LAPSED_MAX && !self.lapsed.contains_key(&key) {
            if let Some(oldest) = self.lapsed.iter().min_by_key(|(_, at)| **at).map(|(k, _)| *k) {
                self.lapsed.remove(&oldest);
            }
        }
        self.lapsed.insert(key, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);
    /// A room of three places, looked at twice a second.
    struct Room { w: Waiting, now: Instant, taken: usize }
    impl Room {
        fn new() -> Room { Room { w: Waiting::new(3), now: Instant::now(), taken: 0 } }
        fn join(&mut self, peer: PeerKey, key: u8, approved: bool) -> bool {
            self.taken += 1;
            let ok = self.w.arrived(peer, [key; 32], approved, HELLO, self.now, self.taken);
            if !ok { self.taken -= 1; }
            ok
        }
        /// Let `secs` pass; who went, and when.
        fn pass(&mut self, secs: f32) -> Vec<(PeerKey, LetGo)> {
            let mut gone = Vec::new();
            for _ in 0..(secs * 2.0) as usize {
                self.now += S / 2;
                let go = self.w.overdue(self.now, self.taken);
                self.taken -= go.len();
                gone.extend(go);
            }
            gone
        }
    }

    #[test]
    fn a_silent_peer_goes_after_ten_seconds_and_one_that_asked_stays() {
        let mut r = Room::new();
        assert!(r.join(1, 1, false) && r.join(2, 2, true));
        r.w.done(2);
        assert_eq!(r.pass(9.5), []);
        assert_eq!(r.pass(0.5), [(1, LetGo::TooLong)]);
        assert_eq!(r.pass(60.0), []);
    }

    #[test]
    fn a_full_room_lets_one_silent_peer_go_early_and_guests_before_the_signed_in() {
        let mut r = Room::new();
        assert!(r.join(1, 1, true) && r.join(2, 2, false) && r.join(3, 3, false));
        assert_eq!(r.pass(1.5), [], "nobody goes in the first moments");
        assert_eq!(r.pass(3.0), [(2, LetGo::PlaceNeeded)], "one place, then no more");
    }

    #[test]
    fn the_last_place_is_kept_for_the_signed_in_after_a_silent_peer_went() {
        let mut r = Room::new();
        assert!(r.join(1, 1, false) && r.join(2, 2, false) && r.join(3, 3, false));
        assert_eq!(r.pass(2.0).len(), 1);
        r.w.done(2);
        r.w.done(3);
        // The same device again, or the same trick under a new key.
        assert!(!r.join(4, 1, false) && !r.join(5, 9, false));
        // A key that wasted a place gains nothing by being signed in.
        assert!(!r.join(6, 1, true));
        assert!(r.join(7, 7, true), "someone signed in");
        r.w.done(7);
        // A minute later anyone may have it again.
        r.taken -= 1;
        r.pass(61.0);
        assert!(r.join(8, 9, false));
    }

    #[test]
    fn leaving_and_coming_back_does_not_reset_the_wait() {
        let mut r = Room::new();
        assert!(r.join(1, 1, false));
        r.pass(5.0);
        r.w.left(1, r.now);
        r.taken = 2;
        assert!(!r.join(2, 1, false), "not into the last place");
    }

    #[test]
    fn time_this_phone_was_not_listening_does_not_count() {
        let mut r = Room::new();
        assert!(r.join(1, 1, false));
        r.pass(4.0);
        r.now += 30 * S;
        assert_eq!(r.w.overdue(r.now, 1), []);
        assert_eq!(r.pass(5.5), []);
        assert_eq!(r.pass(0.5), [(1, LetGo::TooLong)]);
    }

    #[test]
    fn a_peer_waiting_for_a_persons_answer_can_have_a_minute() {
        let answer = Patience { limit: 60 * S, grace: 60 * S };
        let mut r = Room::new();
        r.taken = 3;
        assert!(r.w.arrived(1, [1; 32], false, answer, r.now, 3));
        assert_eq!(r.pass(59.5), [], "even in a full room");
        assert_eq!(r.pass(0.5), [(1, LetGo::TooLong)]);
    }

    #[test]
    fn it_remembers_only_so_many_keys() {
        let mut w = Waiting::new(3);
        let now = Instant::now();
        for i in 0..200u8 {
            w.lapse([i; 32], now + Duration::from_millis(i as u64));
        }
        assert_eq!(w.lapsed.len(), LAPSED_MAX);
        assert!(w.lapsed.contains_key(&[199; 32]));
    }
}
