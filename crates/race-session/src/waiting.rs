//! Peers that have reached a room's door and not yet asked to play.
//!
//! Anyone nearby can connect without signing in, and every connection holds
//! one of the room's few places. So a peer that says nothing is let go after a
//! while, and sooner when few places are left: the oldest goes first. Showing
//! an approval earns nothing here, as anyone can sign one for themselves. Nobody
//! is banned: a phone that went to sleep half way in may come back.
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
pub const HELLO: Patience = Patience { limit: Duration::from_secs(10), grace: Duration::from_millis(1500) };

/// Most silent peers at once on a Bluetooth door: a radio carries few links.
pub const MAX_SILENT: usize = 4;

/// Places kept free by letting silent peers go early.
const FREE: usize = 2;
/// How long a key that was let go may not take the last free place.
const LAPSED: Duration = Duration::from_secs(30);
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
    /// Few places are left, or too many are waiting, and it was not using its own.
    PlaceNeeded,
}

struct Wait {
    key: [u8; 32],
    since: Instant,
    patience: Patience,
}

/// Everyone at the door. Every `taken` below is the number of connections the
/// room has at that moment, seated and waiting together.
pub struct Waiting {
    /// How many connections the room takes.
    places: usize,
    /// How many may wait at once before the oldest goes early.
    most: usize,
    peers: HashMap<PeerKey, Wait>,
    /// Keys lately let go for saying nothing, and when.
    lapsed: HashMap<[u8; 32], Instant>,
    looked: Option<Instant>,
}

impl Waiting {
    pub fn new(places: usize) -> Self {
        Waiting { places, most: places, peers: HashMap::new(), lapsed: HashMap::new(), looked: None }
    }

    /// Put up with only `most` waiting peers at once, however many places are free.
    pub fn at_most(self, most: usize) -> Self {
        Waiting { most, ..self }
    }

    /// `peer` connected. `false`: turn it away, because it would take the last
    /// place and has just wasted one.
    #[must_use]
    pub fn arrived(&mut self, peer: PeerKey, key: [u8; 32], patience: Patience, now: Instant, taken: usize) -> bool {
        self.lapsed.retain(|_, at| now.saturating_duration_since(*at) < LAPSED);
        if self.full(taken) && self.lapsed.contains_key(&key) {
            return false;
        }
        self.peers.insert(peer, Wait { key, since: now, patience });
        true
    }

    pub fn full(&self, taken: usize) -> bool {
        taken >= self.places
    }

    pub fn is_waiting(&self, peer: PeerKey) -> bool {
        self.peers.contains_key(&peer)
    }

    /// Everyone still waited for.
    pub fn silent(&self) -> Vec<PeerKey> {
        self.peers.keys().copied().collect()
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
        let mut silent: Vec<(Instant, PeerKey, LetGo)> = (self.peers.iter())
            .filter(|(_, w)| age(w) >= w.patience.grace)
            .map(|(&p, w)| (w.since, p, if age(w) >= w.patience.limit { LetGo::TooLong } else { LetGo::PlaceNeeded }))
            .collect();
        silent.sort_unstable_by_key(|&(since, p, _)| (since, p));
        let crowd = self.peers.len().saturating_sub(self.most);
        let mut needed = (taken + FREE).saturating_sub(self.places).max(crowd);
        let mut go = Vec::new();
        for (_, peer, why) in silent {
            if why == LetGo::TooLong || needed > 0 {
                needed = needed.saturating_sub(1);
                go.push((peer, why));
            }
        }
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
    /// A room of five places, looked at twice a second.
    struct Room { w: Waiting, now: Instant, taken: usize }
    impl Room {
        fn new() -> Room { Room { w: Waiting::new(5), now: Instant::now(), taken: 0 } }
        fn join(&mut self, peer: PeerKey, key: u8) -> bool {
            self.taken += 1;
            let ok = self.w.arrived(peer, [key; 32], HELLO, self.now, self.taken);
            if !ok { self.taken -= 1; }
            ok
        }
        /// Let `secs` pass; who went.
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
        assert!(r.join(1, 1) && r.join(2, 2));
        r.w.done(2);
        assert_eq!(r.pass(9.5), []);
        assert_eq!(r.pass(0.5), [(1, LetGo::TooLong)]);
        assert_eq!(r.pass(60.0), []);
    }

    #[test]
    fn when_few_places_are_left_the_oldest_silent_peers_go_early() {
        let mut r = Room::new();
        // Seated players are not waiting, however old.
        assert!(r.join(9, 9));
        r.w.done(9);
        for peer in [5, 3, 4, 1] {
            assert!(r.join(peer, peer as u8));
            r.now += Duration::from_millis(100);
        }
        assert_eq!(r.pass(1.0), [], "nobody goes in the first moments");
        assert_eq!(r.pass(3.0), [(5, LetGo::PlaceNeeded), (3, LetGo::PlaceNeeded)], "two places, then no more");
    }

    #[test]
    fn a_key_that_wasted_a_place_does_not_get_the_last_one_back() {
        let mut r = Room::new();
        for peer in 1..=5 {
            assert!(r.join(peer, peer as u8));
        }
        assert_eq!(r.pass(1.5).len(), 2);
        assert!(r.join(6, 1), "there is room to spare");
        r.w.done(6);
        assert!(!r.join(7, 2), "the last place");
        assert!(r.join(8, 8), "for anyone else");
        r.w.done(8);
        // It is no ban.
        r.taken = 4;
        r.now += LAPSED;
        assert!(r.join(9, 2));
    }

    #[test]
    fn leaving_and_coming_back_does_not_reset_the_wait() {
        let mut r = Room::new();
        assert!(r.join(1, 1));
        r.pass(5.0);
        r.w.left(1, r.now);
        r.taken = 4;
        assert!(!r.join(2, 1));
    }

    #[test]
    fn only_so_many_wait_at_once_however_much_room_there_is() {
        let mut r = Room::new();
        r.w = Waiting::new(27).at_most(MAX_SILENT);
        for peer in [9, 5, 3, 4, 1, 2] {
            assert!(r.join(peer, peer as u8));
            r.now += Duration::from_millis(100);
        }
        // Asked, so no longer one of the crowd, though it is the oldest.
        r.w.done(9);
        assert_eq!(r.pass(0.5), [], "nobody goes in the first moments");
        assert_eq!(r.pass(2.0), [(5, LetGo::PlaceNeeded)], "the oldest, and no more than need be");
        assert!(r.join(7, 7));
        assert_eq!(r.pass(1.0), [(3, LetGo::PlaceNeeded)], "a newcomer brings it over the limit: the oldest again, never the newcomer");
        assert_eq!(r.pass(1.0), []);
        let mut left = r.w.silent();
        left.sort_unstable();
        assert_eq!(left, [1, 2, 4, 7]);
    }

    #[test]
    fn time_this_phone_was_not_listening_does_not_count() {
        let mut r = Room::new();
        assert!(r.join(1, 1));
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
        r.taken = 5;
        assert!(r.w.arrived(1, [1; 32], answer, r.now, 5));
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
