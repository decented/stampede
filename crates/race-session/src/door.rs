//! One room, two doors. A hosted room is a [`QuicHost`] on the network (the
//! room code and Nearby on Wi-Fi) and, while the host has Bluetooth on, a
//! second host fed by the Bluetooth radio. [`HostLink`] puts both behind one
//! [`HostTransport`], so there is one lobby and one race.
//!
//! It decides which door a peer came through, and nothing else does: the peer's
//! number carries the answer ([`crate::transport::is_bluetooth_peer`]). A
//! joiner's own claim about its path is never believed. Someone on the UDP
//! door who says "virtual" is on the UDP door.
//!
//! The three ranges of peer numbers never overlap: the network door has
//! `1..BLUETOOTH_PEER_BASE`, Bluetooth doors `BLUETOOTH_PEER_BASE..LOCAL_PEER_BASE`
//! and this device's own player the rest. A Bluetooth number also carries which
//! opening of the door issued it, so switching Bluetooth off and on again
//! never reuses one. An id that would leave its range is refused, not wrapped.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::net::QuicHost;
use crate::transport::{is_bluetooth_peer, HostNetEvent, HostProof, HostTransport, LinkPath, PeerKey, BLUETOOTH_PEER_BASE};

/// A Bluetooth number is `BLUETOOTH_PEER_BASE + (opening << GEN_SHIFT) + the door's own id`.
const GEN_SHIFT: u32 = 20;
/// Ids one opening may issue (Fray counts up from 1).
const RAW_END: PeerKey = 1 << GEN_SHIFT;
/// Openings one room may make.
const GEN_END: u32 = 1 << (30 - GEN_SHIFT);
/// The radio says a moment later that it could not advertise: ask after this,
const ADVERT_CHECK_AFTER: Duration = Duration::from_secs(1);
/// and this often from then on, as it can also stop later.
const ADVERT_CHECK_EVERY: Duration = Duration::from_millis(250);

/// Why the Bluetooth door will not open while the room arms or is protected.
pub const BLUETOOTH_LOCKED: &str = "Bluetooth stays off while the room is protected.";
const TOO_MANY_OPENINGS: &str = "Bluetooth has been switched on too many times in this room.";

/// The radio behind a Bluetooth door, as the door needs it.
pub trait Radio: Send {
    /// Stop telling phones nearby about this room. Links already open stay open.
    fn stop_advertising(&self);
    /// Why the radio could not advertise, in the player's words.
    fn advertising_error(&self) -> Option<String>;
    /// Advertising had begun and has ended without being told to: the phone's
    /// Bluetooth went off, and may be on again by now.
    fn has_ended(&self) -> bool {
        false
    }
    /// The room as joiners see it before they are let in ("1A2B").
    fn room_label(&self) -> String;
}

/// Where the Bluetooth door stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BluetoothStatus {
    Off,
    /// Open to phones nearby, under this radio id.
    On { room: String },
    /// It could not open, or closed by itself.
    Failed(String),
}

struct Door {
    /// Which opening this is.
    gen: u32,
    host: Box<dyn HostTransport>,
    radio: Box<dyn Radio>,
    /// When to ask the radio next whether it still advertises.
    check_at: Instant,
}

struct Inner<L> {
    lan: L,
    /// The open Bluetooth door.
    bt: Option<Door>,
    /// Doors the host has closed while people were still connected through
    /// them: they take nobody new and are kept until those people leave.
    draining: Vec<Door>,
    next_gen: u32,
    failed: Option<String>,
    locked: bool,
    /// Everyone connected through any Bluetooth door.
    bt_peers: HashSet<PeerKey>,
    /// What the room last asked for (see [`HostTransport::set_open`]).
    open: bool,
    /// The lobby is closed only because every seat is taken.
    full: bool,
}

/// Both doors of a hosted room as one transport. Clones share the room.
pub struct HostLink<L = QuicHost>(Arc<Mutex<Inner<L>>>);

impl<L> Clone for HostLink<L> {
    fn clone(&self) -> Self {
        HostLink(self.0.clone())
    }
}

impl<L: HostTransport> HostLink<L> {
    pub fn new(lan: L) -> Self {
        HostLink(Arc::new(Mutex::new(Inner {
            lan,
            bt: None,
            draining: Vec::new(),
            next_gen: 0,
            failed: None,
            locked: false,
            bt_peers: HashSet::new(),
            open: true,
            full: false,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Inner<L>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The network door itself: the room code, the LAN token, and everything
    /// host migration does (it never touches a Bluetooth door).
    pub fn with_lan<R>(&self, f: impl FnOnce(&mut L) -> R) -> R {
        f(&mut self.lock().lan)
    }

    /// Whether [`Self::open_bluetooth`] would take a door now. Ask before
    /// starting the radio.
    pub fn may_open_bluetooth(&self) -> Result<(), String> {
        let g = self.lock();
        if g.locked {
            Err(BLUETOOTH_LOCKED.into())
        } else if g.next_gen >= GEN_END {
            Err(TOO_MANY_OPENINGS.into())
        } else {
            Ok(())
        }
    }

    /// Open the Bluetooth door. `host` is fed by the links `radio` accepts and
    /// already advertises. An earlier door closes; whoever came through it
    /// plays on. On an error `radio` is stopped.
    pub fn open_bluetooth(&self, host: Box<dyn HostTransport>, radio: Box<dyn Radio>) -> Result<(), String> {
        if let Err(why) = self.may_open_bluetooth() {
            radio.stop_advertising();
            shut_quietly(host);
            return Err(why);
        }
        let mut g = self.lock();
        // The new door's advertising has replaced the old one's: leave it be.
        g.close_bluetooth(false);
        g.failed = None;
        let gen = g.next_gen;
        g.next_gen += 1;
        g.bt = Some(Door { gen, host, radio, check_at: Instant::now() + ADVERT_CHECK_AFTER });
        Ok(())
    }

    /// Close the Bluetooth door: nobody new gets in, whoever is in plays on.
    /// People still waiting for the host's yes are the authority's to turn
    /// away first (`HostAuthority::drop_waiting`).
    pub fn close_bluetooth(&self) {
        let mut g = self.lock();
        g.failed = None;
        g.close_bluetooth(true);
    }

    /// Close the Bluetooth door and keep it closed (`true`), or let it be
    /// opened again. For a room that arms or is protected.
    pub fn lock_bluetooth(&self, locked: bool) {
        let mut g = self.lock();
        g.locked = locked;
        if locked {
            g.close_bluetooth(true);
        }
    }

    pub fn bluetooth_locked(&self) -> bool {
        self.lock().locked
    }

    pub fn bluetooth(&self) -> BluetoothStatus {
        let g = self.lock();
        match (&g.bt, &g.failed) {
            (Some(door), _) => BluetoothStatus::On { room: door.radio.room_label() },
            (None, Some(why)) => BluetoothStatus::Failed(why.clone()),
            (None, None) => BluetoothStatus::Off,
        }
    }

    /// People connected through a Bluetooth door, seated or not.
    pub fn bluetooth_links(&self) -> usize {
        self.lock().bt_peers.len()
    }
}

/// End a door's host off the caller's thread: it waits for its goodbye to go out.
fn shut_quietly(host: Box<dyn HostTransport>) {
    let host = Arc::new(Mutex::new(host));
    let theirs = host.clone();
    let end = move |h: &Mutex<Box<dyn HostTransport>>| {
        if let Ok(mut h) = h.lock() {
            h.shutdown();
        }
    };
    if std::thread::Builder::new().name("stampede-bt-close".into()).spawn(move || end(&theirs)).is_err() {
        end(&host);
    }
}

impl<L> Inner<L> {
    fn close_bluetooth(&mut self, stop_radio: bool) {
        let Some(mut old) = self.bt.take() else { return };
        if stop_radio {
            old.radio.stop_advertising();
        }
        if self.has_peers(old.gen) {
            old.host.set_open(false);
            self.draining.push(old);
        } else {
            shut_quietly(old.host);
        }
    }

    /// Whether the network door stays open in a full lobby. With players at
    /// the Bluetooth door the network one still has places, and shut it would
    /// say that the race has started. Without them it is full itself, and says
    /// so in its own way ([`QuicHost`]).
    fn lan_listens(&self) -> bool {
        self.full && !self.bt_peers.is_empty()
    }

    fn has_peers(&self, gen: u32) -> bool {
        self.bt_peers.iter().any(|&k| split(k).0 == gen)
    }

    /// End each closed door whose last player has left.
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.draining.len() {
            if self.has_peers(self.draining[i].gen) {
                i += 1;
            } else {
                shut_quietly(self.draining.remove(i).host);
            }
        }
    }

    fn check_advertising(&mut self) {
        let now = Instant::now();
        let Some(door) = self.bt.as_mut().filter(|d| now >= d.check_at) else { return };
        door.check_at = now + ADVERT_CHECK_EVERY;
        if door.radio.has_ended() {
            // No fault of the door: it may be opened again.
            log::info!("[bt] the radio stopped by itself: door closed");
            self.close_bluetooth(true);
        } else if let Some(why) = door.radio.advertising_error() {
            log::warn!("[bt] advertising failed: {why}");
            self.close_bluetooth(true);
            self.failed = Some(why);
        }
    }

    /// The door that issued `peer`, and the id it knows the peer by.
    fn door(&self, peer: PeerKey) -> Option<(&dyn HostTransport, PeerKey)> {
        let (gen, raw) = split(peer);
        self.bt.iter().chain(&self.draining).find(|d| d.gen == gen).map(|d| (&*d.host, raw))
    }

    fn door_mut(&mut self, peer: PeerKey) -> Option<(&mut Box<dyn HostTransport>, PeerKey)> {
        let (gen, raw) = split(peer);
        self.bt.iter_mut().chain(&mut self.draining).find(|d| d.gen == gen).map(|d| (&mut d.host, raw))
    }
}

fn key(gen: u32, raw: PeerKey) -> Option<PeerKey> {
    (gen < GEN_END && raw < RAW_END).then_some(BLUETOOTH_PEER_BASE + (gen << GEN_SHIFT) + raw)
}

fn split(peer: PeerKey) -> (u32, PeerKey) {
    let k = peer - BLUETOOTH_PEER_BASE;
    (k >> GEN_SHIFT, k & (RAW_END - 1))
}

fn peer_of(ev: &HostNetEvent) -> PeerKey {
    match ev {
        HostNetEvent::Joined { peer, .. }
        | HostNetEvent::Left { peer }
        | HostNetEvent::Reliable { peer, .. }
        | HostNetEvent::Lossy { peer, .. } => *peer,
    }
}

/// An event from the network door. `None`: a number outside its range, which
/// would read as someone else's. "Bluetooth" there is only the joiner's word.
fn from_network(ev: HostNetEvent) -> Option<HostNetEvent> {
    if peer_of(&ev) >= BLUETOOTH_PEER_BASE {
        return None;
    }
    Some(match ev {
        HostNetEvent::Joined { peer, path: LinkPath::Bluetooth | LinkPath::Local } => HostNetEvent::Joined { peer, path: LinkPath::Lan },
        other => other,
    })
}

/// An event from the Bluetooth door opened as `gen`, whatever path it names.
fn from_bluetooth(gen: u32, ev: HostNetEvent) -> Option<HostNetEvent> {
    let peer = key(gen, peer_of(&ev))?;
    Some(match ev {
        HostNetEvent::Joined { .. } => HostNetEvent::Joined { peer, path: LinkPath::Bluetooth },
        HostNetEvent::Left { .. } => HostNetEvent::Left { peer },
        HostNetEvent::Reliable { bytes, .. } => HostNetEvent::Reliable { peer, bytes },
        HostNetEvent::Lossy { bytes, .. } => HostNetEvent::Lossy { peer, bytes },
    })
}

impl<L: HostTransport> HostLink<L> {
    fn to_peer(&self, peer: PeerKey, act: impl FnOnce(&mut dyn HostTransport, PeerKey)) {
        let mut g = self.lock();
        if !is_bluetooth_peer(peer) {
            act(&mut g.lan, peer);
        } else if let Some((door, raw)) = g.door_mut(peer) {
            act(&mut **door, raw);
        }
    }

    fn of_peer<R>(&self, peer: PeerKey, ask: impl FnOnce(&dyn HostTransport, PeerKey) -> R) -> Option<R> {
        let g = self.lock();
        if is_bluetooth_peer(peer) {
            g.door(peer).map(|(door, raw)| ask(door, raw))
        } else {
            Some(ask(&g.lan, peer))
        }
    }
}

impl<L: HostTransport> HostTransport for HostLink<L> {
    fn poll(&mut self) -> Option<HostNetEvent> {
        let mut g = self.lock();
        g.check_advertising();
        g.reap();
        while let Some(ev) = g.lan.poll() {
            let (peer, joined) = (peer_of(&ev), matches!(ev, HostNetEvent::Joined { .. }));
            match from_network(ev) {
                Some(ev) => return Some(ev),
                None if joined => g.lan.disconnect(peer),
                None => {}
            }
        }
        let Inner { bt, draining, bt_peers, .. } = &mut *g;
        let doors = bt.iter_mut().map(|d| (d, true)).chain(draining.iter_mut().map(|d| (d, false)));
        for (door, open) in doors {
            while let Some(raw) = door.host.poll() {
                let (peer, joined) = (peer_of(&raw), matches!(raw, HostNetEvent::Joined { .. }));
                // Someone who was still linking when the door closed is too late.
                let known = |ev: &HostNetEvent| if joined { open } else { bt_peers.contains(&peer_of(ev)) };
                let Some(ev) = from_bluetooth(door.gen, raw).filter(known) else {
                    if joined {
                        door.host.disconnect(peer);
                    }
                    continue;
                };
                match &ev {
                    HostNetEvent::Joined { peer, .. } => {
                        bt_peers.insert(*peer);
                    }
                    HostNetEvent::Left { peer } => {
                        bt_peers.remove(peer);
                    }
                    _ => {}
                }
                return Some(ev);
            }
        }
        None
    }

    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.to_peer(peer, |d, p| d.send_reliable(p, bytes));
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.to_peer(peer, |d, p| d.send_lossy(p, bytes));
    }
    fn kick(&mut self, peer: PeerKey) {
        self.to_peer(peer, |d, p| d.kick(p));
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.to_peer(peer, |d, p| d.disconnect(p));
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.to_peer(peer, |d, p| d.confirm_timeout(p));
    }

    fn set_open(&mut self, open: bool) {
        let mut g = self.lock();
        let g = &mut *g;
        g.open = open;
        if open || !g.lan_listens() {
            g.lan.set_open(open);
        }
        // Only the open door follows the room: a closed one stays closed.
        if let Some(door) = g.bt.as_mut() {
            door.host.set_open(open || g.full);
        }
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        let mut g = self.lock();
        let g = &mut *g;
        g.open = open;
        if open || !g.lan_listens() {
            g.lan.set_open_keeping_token(open);
        }
        if let Some(door) = g.bt.as_mut() {
            door.host.set_open_keeping_token(open || g.full);
        }
    }
    /// A joiner who gets in while the lobby is full is told so by the
    /// authority, in answer to their hello. They get no seat.
    fn set_lobby_full(&mut self, full: bool) {
        let mut g = self.lock();
        let g = &mut *g;
        g.full = full;
        if g.open {
            return;
        }
        if !full || g.lan_listens() {
            g.lan.set_open(full);
        }
        if let Some(door) = g.bt.as_mut() {
            door.host.set_open(full);
        }
    }

    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.of_peer(peer, |d, p| d.rtt_ms(p)).flatten()
    }
    fn guest(&self, peer: PeerKey) -> bool {
        // A door that has gone vouches for nobody.
        self.of_peer(peer, |d, p| d.guest(p)).unwrap_or(true)
    }
    fn silent_peers(&self) -> Vec<PeerKey> {
        let g = self.lock();
        let radio = g.bt.iter().chain(&g.draining).flat_map(|d| d.host.silent_peers().into_iter().filter_map(|raw| key(d.gen, raw)));
        g.lan.silent_peers().into_iter().chain(radio).collect()
    }
    fn host_proof(&self, peer: PeerKey) -> Option<HostProof> {
        self.of_peer(peer, |d, p| d.host_proof(p)).flatten()
    }

    fn shutdown(&mut self) {
        let mut g = self.lock();
        let g = &mut *g;
        if let Some(door) = g.bt.take() {
            door.radio.stop_advertising();
            shut_quietly(door.host);
        }
        for door in g.draining.drain(..) {
            shut_quietly(door.host);
        }
        g.bt_peers.clear();
        g.lan.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{ClientNetEvent, ClientTransport, LOCAL_PEER_BASE};
    use crate::{LoopClock, LoopbackConfig, LoopbackHub};
    use std::sync::atomic::{AtomicU32, Ordering};

    const PATHS: [LinkPath; 5] = [LinkPath::Lan, LinkPath::Direct, LinkPath::Relayed, LinkPath::Bluetooth, LinkPath::Local];

    fn joined(peer: PeerKey, path: LinkPath) -> HostNetEvent {
        HostNetEvent::Joined { peer, path }
    }

    #[test]
    fn a_peer_is_on_bluetooth_only_through_a_bluetooth_door() {
        for said in PATHS {
            let Some(HostNetEvent::Joined { peer, path }) = from_network(joined(3, said)) else { panic!("{said:?}") };
            assert!(!is_bluetooth_peer(peer) && path != LinkPath::Bluetooth && path != LinkPath::Local, "{said:?}");
            assert_eq!(from_bluetooth(0, joined(3, said)), Some(joined(BLUETOOTH_PEER_BASE + 3, LinkPath::Bluetooth)));
        }
        for path in [LinkPath::Lan, LinkPath::Direct, LinkPath::Relayed] {
            assert_eq!(from_network(joined(3, path)), Some(joined(3, path)), "an honest path is kept");
        }
        assert!(is_bluetooth_peer(BLUETOOTH_PEER_BASE + 3));
        assert!(!is_bluetooth_peer(3) && !is_bluetooth_peer(LOCAL_PEER_BASE) && !is_bluetooth_peer(LOCAL_PEER_BASE + 3));
    }

    /// The network, Bluetooth and local numbers are apart, and one that would
    /// leave its range is refused rather than read as someone else's.
    #[test]
    fn the_doors_peer_numbers_never_collide() {
        let top = key(GEN_END - 1, RAW_END - 1).unwrap();
        assert!(is_bluetooth_peer(top) && top < LOCAL_PEER_BASE);
        assert_eq!(top, LOCAL_PEER_BASE - 1);
        assert_eq!(key(0, 0), Some(BLUETOOTH_PEER_BASE));
        assert_eq!((key(GEN_END, 1), key(0, RAW_END)), (None, None));
        assert_ne!(key(0, 1), key(1, 1), "a door opened again reuses no number");
        assert_eq!(split(key(7, 9).unwrap()), (7, 9));
        for ev in [
            joined(BLUETOOTH_PEER_BASE, LinkPath::Lan),
            HostNetEvent::Left { peer: LOCAL_PEER_BASE },
            HostNetEvent::Reliable { peer: BLUETOOTH_PEER_BASE + 5, bytes: Vec::new() },
            HostNetEvent::Lossy { peer: u32::MAX, bytes: Vec::new() },
        ] {
            assert_eq!(from_network(ev), None);
        }
        assert!(from_network(joined(BLUETOOTH_PEER_BASE - 1, LinkPath::Lan)).is_some());
        assert_eq!(from_bluetooth(0, joined(RAW_END, LinkPath::Bluetooth)), None);
        assert_eq!(from_bluetooth(GEN_END, joined(1, LinkPath::Bluetooth)), None);
    }

    #[derive(Clone, Default)]
    struct TestRadio {
        stopped: Arc<AtomicU32>,
        error: Option<String>,
        ended: Arc<AtomicU32>,
    }

    impl Radio for TestRadio {
        fn stop_advertising(&self) {
            self.stopped.fetch_add(1, Ordering::Relaxed);
        }
        fn advertising_error(&self) -> Option<String> {
            self.error.clone()
        }
        fn has_ended(&self) -> bool {
            self.ended.load(Ordering::Relaxed) > 0
        }
        fn room_label(&self) -> String {
            "1A2B".into()
        }
    }

    fn hub() -> LoopbackHub {
        LoopbackHub::new(LoopClock::real(), 1)
    }

    fn room() -> (LoopbackHub, HostLink<crate::transport::LoopbackHost>) {
        let lan = hub();
        let link = HostLink::new(lan.host());
        (lan, link)
    }

    fn open(link: &HostLink<crate::transport::LoopbackHost>) -> (LoopbackHub, TestRadio) {
        let (bt, radio) = (hub(), TestRadio::default());
        link.open_bluetooth(Box::new(bt.host()), Box::new(radio.clone())).unwrap();
        (bt, radio)
    }

    fn first(link: &mut HostLink<crate::transport::LoopbackHost>) -> PeerKey {
        match link.poll() {
            Some(HostNetEvent::Joined { peer, .. }) => peer,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn both_doors_reach_the_same_room_and_answers_go_back_through_the_right_one() {
        let (lan, mut link) = room();
        assert_eq!(link.bluetooth(), BluetoothStatus::Off, "shut until the host opens it");
        let mut wifi = lan.connect(LoopbackConfig::PERFECT);
        let w = first(&mut link);
        let (bt, _) = open(&link);
        assert_eq!(link.bluetooth(), BluetoothStatus::On { room: "1A2B".into() });
        let mut blue = bt.connect(LoopbackConfig::PERFECT);
        let b = first(&mut link);
        // Both doors number their first peer 1.
        assert_eq!((w, b), (1, BLUETOOTH_PEER_BASE + 1));
        link.send_reliable(w, vec![1]);
        link.send_reliable(b, vec![2]);
        for (c, said) in [(&mut wifi, 1), (&mut blue, 2)] {
            assert!(matches!(c.poll(), Some(ClientNetEvent::Connected { .. })));
            assert_eq!(c.poll(), Some(ClientNetEvent::Reliable(vec![said])));
            assert_eq!(c.poll(), None);
        }
        blue.send_reliable(vec![9]);
        assert_eq!(link.poll(), Some(HostNetEvent::Reliable { peer: b, bytes: vec![9] }));
    }

    #[test]
    fn switching_bluetooth_off_keeps_whoever_is_in_and_takes_nobody_new() {
        let (_lan, mut link) = room();
        let (bt, radio) = open(&link);
        let mut blue = bt.connect(LoopbackConfig::PERFECT);
        let b = first(&mut link);
        let mut linking = bt.connect(LoopbackConfig::PERFECT);
        linking.send_reliable(vec![1]);
        link.close_bluetooth();
        assert_eq!(link.poll(), None, "someone half in when it closed is not heard");
        assert!(std::iter::from_fn(|| linking.poll()).any(|ev| matches!(ev, ClientNetEvent::Disconnected { .. })));
        assert_eq!((radio.stopped.load(Ordering::Relaxed), link.bluetooth()), (1, BluetoothStatus::Off));
        let mut late = bt.connect(LoopbackConfig::PERFECT);
        assert!(matches!(late.poll(), Some(ClientNetEvent::Failed(_))));
        // The room opening again does not open a door the host has shut.
        link.set_open(true);
        assert!(matches!(bt.connect(LoopbackConfig::PERFECT).poll(), Some(ClientNetEvent::Failed(_))));
        blue.send_reliable(vec![7]);
        assert_eq!(link.poll(), Some(HostNetEvent::Reliable { peer: b, bytes: vec![7] }));
        // On again: a new door, new numbers, and the first player still here.
        let (bt2, _) = open(&link);
        let _blue2 = bt2.connect(LoopbackConfig::PERFECT);
        let b2 = first(&mut link);
        assert_ne!(b, b2);
        assert_eq!(link.bluetooth_links(), 2);
        blue.close();
        assert_eq!(link.poll(), Some(HostNetEvent::Left { peer: b }));
        assert_eq!((link.poll(), link.bluetooth_links()), (None, 1));
        assert!(link.lock().draining.is_empty(), "the old door goes with its last player");
    }

    /// A lobby with every seat taken still hears whoever comes, so that it can
    /// say it is full. A race does not.
    #[test]
    fn a_full_lobby_still_listens_and_a_race_does_not() {
        let hears = |hub: &LoopbackHub| !matches!(hub.connect(LoopbackConfig::PERFECT).poll(), Some(ClientNetEvent::Failed(_)));
        let (lan, mut link) = room();
        let (bt, _) = open(&link);
        // Everyone is on the network: that door is full by itself.
        link.set_lobby_full(true);
        link.set_open(false);
        assert_eq!((hears(&lan), hears(&bt)), (false, true));
        while link.poll().is_some() {}
        let _blue = bt.connect(LoopbackConfig::PERFECT);
        first(&mut link);
        // Someone is on Bluetooth, so the network door has a place to spare.
        assert_eq!(link.bluetooth_links(), 1);
        link.set_open(true);
        link.set_lobby_full(true);
        link.set_open(false);
        assert_eq!((hears(&lan), hears(&bt)), (true, true));
        // The race starts. The room was closed already, so this alone says it.
        link.set_lobby_full(false);
        assert_eq!((hears(&lan), hears(&bt)), (false, false));
        // Back in the lobby with everyone still here.
        link.set_lobby_full(true);
        assert_eq!((hears(&lan), hears(&bt)), (true, true));
        // Someone leaves: open as usual.
        link.set_open(true);
        link.set_lobby_full(false);
        assert_eq!((hears(&lan), hears(&bt)), (true, true));
    }

    #[test]
    fn a_locked_door_shuts_and_will_not_open() {
        let (_lan, link) = room();
        let (_bt, radio) = open(&link);
        link.lock_bluetooth(true);
        assert_eq!((radio.stopped.load(Ordering::Relaxed), link.bluetooth()), (1, BluetoothStatus::Off));
        assert_eq!(link.may_open_bluetooth(), Err(BLUETOOTH_LOCKED.into()));
        let radio = TestRadio::default();
        assert_eq!(link.open_bluetooth(Box::new(hub().host()), Box::new(radio.clone())), Err(BLUETOOTH_LOCKED.into()));
        assert_eq!(radio.stopped.load(Ordering::Relaxed), 1, "and the radio is not left calling");
        link.lock_bluetooth(false);
        open(&link);
    }

    #[test]
    fn a_radio_that_cannot_advertise_closes_the_door_and_says_why() {
        let (_lan, mut link) = room();
        let radio = TestRadio { error: Some("no room on the radio".into()), ..Default::default() };
        link.open_bluetooth(Box::new(hub().host()), Box::new(radio.clone())).unwrap();
        link.poll();
        assert!(matches!(link.bluetooth(), BluetoothStatus::On { .. }), "not asked at once");
        link.lock().bt.as_mut().unwrap().check_at = Instant::now();
        link.poll();
        assert_eq!(link.bluetooth(), BluetoothStatus::Failed("no room on the radio".into()));
        assert_eq!(radio.stopped.load(Ordering::Relaxed), 1);
    }

    /// Long after a good start, too. The door is off, not at fault, and opens again.
    #[test]
    fn a_radio_that_stops_by_itself_closes_the_door_and_it_can_open_again() {
        let (_lan, mut link) = room();
        let (_bt, radio) = open(&link);
        let ask = |link: &mut HostLink<crate::transport::LoopbackHost>| {
            link.lock().bt.as_mut().unwrap().check_at = Instant::now();
            link.poll();
        };
        for _ in 0..3 {
            ask(&mut link);
            assert!(matches!(link.bluetooth(), BluetoothStatus::On { .. }));
        }
        radio.ended.store(1, Ordering::Relaxed);
        ask(&mut link);
        assert_eq!((link.bluetooth(), radio.stopped.load(Ordering::Relaxed)), (BluetoothStatus::Off, 1));
        open(&link);
        assert!(matches!(link.bluetooth(), BluetoothStatus::On { .. }));
    }
}
