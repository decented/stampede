//! Bluetooth play over real QUIC: the two doors of one room, what a stranger in
//! radio range learns, how the host proves itself after its yes, and a race on
//! a slow radio link. The radio is Fray's in-memory virtual link; nothing here
//! says how a phone's own radio behaves.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use decented_net::{Identity, LanRoom, NetConfig, VirtualLink, VirtualLinkSender};
use race_core::{bot_input, BotLevel, Input, RacePhase, TrackId};
use race_session::host::{HOST_NO_ANSWER, HOST_SAID_NO};
use race_session::proto::{encode, ToClient, ToHost, MAX_SEATS, PROTO_VERSION};
use race_session::transport::{LoopbackClient, MuxHostTransport};
use race_session::{
    host_room, host_virtual_room, is_bluetooth_peer, join_nearby, join_virtual, migration, BluetoothStatus,
    ClientNetEvent, ClientPhase, ClientSession, ClientStats, ClientTransport, HostAuthority, HostConfig, HostLink, HostNetEvent, HostPhase,
    HostTransport, KeepPass, LinkPath, LoopClock, LoopbackConfig, LoopbackHub, QuicClient, Radio, APP_TAG, MAX_BLUETOOTH_PLAYERS,
};

const WAIT: Duration = Duration::from_secs(60);

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn approve(id: Identity) -> Identity {
    let persona = nostr::Keys::generate();
    let event = decented_signet::attestation::unsigned_attestation(
        APP_TAG,
        &persona.public_key(),
        &nostr::PublicKey::from_byte_array(id.pubkey().to_bytes()),
        unix_now(),
    )
    .sign_with_keys(&persona)
    .unwrap();
    id.with_attestation(serde_json::to_string(&event).unwrap())
}

fn approved() -> Identity {
    approve(Identity::ephemeral())
}

fn cfg() -> NetConfig {
    let mut net = race_session::net_config(std::env::temp_dir()).lan_only();
    // A beacon port of its own, so no other test's room is heard.
    net.lan_port = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    // A Wi-Fi host shows its approval; the Bluetooth door must not, whatever this says.
    net.withhold_host_attestation = Some(false);
    net
}

struct NoRadio;

impl Radio for NoRadio {
    fn stop_advertising(&self) {}
    fn advertising_error(&self) -> Option<String> {
        None
    }
    fn room_label(&self) -> String {
        "1A2B".into()
    }
}

/// A hosted room with both doors open.
struct Room {
    net: NetConfig,
    id: Identity,
    link: HostLink,
    radio: VirtualLinkSender,
    host: HostAuthority,
    start: Instant,
}

impl Room {
    fn new(id: Identity, cfg_: HostConfig) -> Room {
        let net = cfg();
        let mut lan = host_room(&net, &id, "Rosa's race");
        lan.set_nearby_guests(true);
        let link = HostLink::new(lan);
        // Behind the same wrapper as in the app, so nothing it fails to pass on goes unseen.
        let own = LoopbackHub::new(LoopClock::real(), 1).host();
        let mut host = HostAuthority::new_headless(Box::new(MuxHostTransport::new(own, Box::new(link.clone()))), cfg_);
        host.set_own_guest(id.attestation().is_none());
        let mut room = Room { radio: open_door(&link, &net, &id), net, id, link, host, start: Instant::now() };
        room.pump(&mut [], "the room opens", |r, _| r.link.with_lan(|l| l.is_ready()));
        room
    }

    fn lobby(id: Identity) -> Room {
        Room::new(id, HostConfig { bots: 1, auto_start: false, ..HostConfig::default() })
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn pump(&mut self, clients: &mut [&mut ClientSession], what: &str, done: impl Fn(&Room, &[&mut ClientSession]) -> bool) {
        let t = Instant::now();
        while !done(self, clients) {
            let now = self.now();
            self.host.update(now);
            for c in clients.iter_mut() {
                c.update(now, Input::default());
            }
            let phases: Vec<_> = clients.iter().map(|c| c.phase().clone()).collect();
            assert!(t.elapsed() < WAIT, "never: {what} ({phases:?})");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn wifi(&self, id: &Identity, name: &str) -> ClientSession {
        ClientSession::new(Box::new(join_nearby(&self.net, id, &self.listed())), name, 1)
    }

    fn listed(&self) -> LanRoom {
        self.link.with_lan(|l| {
            let h = l.handle().unwrap();
            LanRoom {
                name: "Rosa's race".into(),
                code: h.code().into(),
                player_count: 0,
                max_players: 8,
                addr: SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())),
                token: h.lan_token(),
            }
        })
    }

    fn dial(&self, id: &Identity) -> QuicClient {
        let (mine, theirs) = decented_net::virtual_pair("guest", "host", 64);
        self.radio.try_send(theirs).expect("the door takes the link");
        join_virtual(&self.net, id, mine)
    }

    fn bluetooth(&self, id: &Identity, name: &str) -> ClientSession {
        ClientSession::new(Box::new(self.dial(id)), name, 2)
    }

    /// The one joiner now waiting.
    fn waiting(&self) -> u32 {
        let [p] = self.host.pending_joiners() else { panic!("{:?}", self.host.pending_joiners()) };
        p.peer
    }
}

fn open_door(link: &HostLink, net: &NetConfig, id: &Identity) -> VirtualLinkSender {
    let (radio, links) = decented_net::virtual_link_queue(16);
    let mut door = host_virtual_room(net, id, "Bluetooth game 1A2B", links);
    door.set_nearby_guests(true);
    link.open_bluetooth(Box::new(door), Box::new(NoRadio)).unwrap();
    radio
}

fn is_waiting(c: &ClientSession) -> bool {
    *c.phase() == ClientPhase::Waiting
}

fn in_lobby(c: &ClientSession) -> bool {
    *c.phase() == ClientPhase::Lobby && c.lobby().is_some()
}

#[test]
fn both_doors_lead_to_one_lobby_and_only_bluetooth_asks_the_host() {
    let mut room = Room::lobby(approved());
    let mut wifi = room.wifi(&Identity::ephemeral(), "Wifi");
    room.pump(&mut [&mut wifi], "the Wi-Fi player is seated without being asked", |r, c| r.host.human_count() == 1 && in_lobby(c[0]));
    let mut blue = room.bluetooth(&approved(), "Blue");
    room.pump(&mut [&mut wifi, &mut blue], "the Bluetooth player waits", |_, c| is_waiting(c[1]));
    let peer = room.waiting();
    assert!(is_bluetooth_peer(peer) && room.host.pending_signed_in(peer), "the host sees a signed-in joiner as one");
    assert!(room.host.accept_pending(peer));
    room.pump(&mut [&mut wifi, &mut blue], "both see both", |_, c| {
        c.iter().all(|c| in_lobby(c) && ["Wifi", "Blue"].iter().all(|n| c.lobby().unwrap().seats.iter().any(|s| s.name == *n)))
    });
    // Signed in or not is told by door and token, not by what anyone says.
    let seat = |name: &str| blue.lobby().unwrap().seats.iter().find(|s| s.name == name).unwrap().id;
    assert!(blue.not_signed_in(seat("Wifi")) && !blue.not_signed_in(seat("Blue")));
    assert_eq!((room.host.bluetooth_players(), room.link.bluetooth_links()), (1, 1));
}

/// More silent links than there are seats, over the real door: a real player
/// still gets through to the host, whoever is seated or waiting stays, and the
/// silent ones may come back (no ban). Talking without a hello is no better.
#[test]
fn a_crowd_of_silent_links_does_not_fill_the_door() {
    let mut room = Room::lobby(approved());
    let mut seated = room.bluetooth(&Identity::ephemeral(), "In");
    room.pump(&mut [&mut seated], "one waits", |_, c| is_waiting(c[0]));
    let peer = room.waiting();
    room.host.accept_pending(peer);
    let ids: Vec<Identity> = (0..10).map(|_| Identity::ephemeral()).collect();
    let mut silent: Vec<QuicClient> = ids.iter().map(|id| room.dial(id)).collect();
    let mut talks = false;
    let mut real = room.bluetooth(&Identity::ephemeral(), "Real");
    room.pump(&mut [&mut seated, &mut real], "the real one waits", |_, c| in_lobby(c[0]) && is_waiting(c[1]));
    let t = Instant::now();
    let mut gone = 0;
    while gone < silent.len() {
        assert!(t.elapsed() < WAIT, "{gone} let go");
        room.host.update(room.now());
        seated.update(room.now(), Input::default());
        real.update(room.now(), Input::default());
        for (i, c) in silent.iter_mut().enumerate() {
            while let Some(ev) = c.poll() {
                if i == 0 && matches!(ev, ClientNetEvent::Connected { .. }) {
                    c.send_reliable(encode(&ToHost::SetReady(true)));
                    talks = true;
                }
                gone += usize::from(matches!(ev, ClientNetEvent::Disconnected { .. } | ClientNetEvent::Failed(_)));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(talks && in_lobby(&seated) && is_waiting(&real));
    let peer = room.waiting();
    room.host.decline_pending(peer);
    let mut back = room.bluetooth(&ids[0], "Back");
    room.pump(&mut [&mut seated, &mut back], "one of them asks properly", |_, c| is_waiting(c[1]));
}

/// Bluetooth goes off: whoever has linked and not asked goes at once, not when
/// their time is up, and whoever is in stays.
#[test]
fn turning_waiting_people_away_takes_the_silent_ones_too() {
    let mut room = Room::lobby(approved());
    let mut seated = room.bluetooth(&Identity::ephemeral(), "In");
    room.pump(&mut [&mut seated], "one waits", |_, c| is_waiting(c[0]));
    let peer = room.waiting();
    room.host.accept_pending(peer);
    let mut silent = room.dial(&Identity::ephemeral());
    room.pump(&mut [&mut seated], "the silent one is linked", |r, c| in_lobby(c[0]) && r.link.silent_peers().len() == 1);
    assert!(is_bluetooth_peer(room.link.silent_peers()[0]));
    room.host.drop_waiting(HOST_NO_ANSWER);
    let t = Instant::now();
    while !matches!(silent.poll(), Some(ClientNetEvent::Disconnected { .. })) {
        assert!(t.elapsed() < Duration::from_millis(1400), "it only ran out of time");
        room.host.update(room.now());
        seated.update(room.now(), Input::default());
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(in_lobby(&seated));
}

#[test]
fn a_guest_is_accepted_or_declined_over_the_real_link() {
    let mut room = Room::lobby(Identity::ephemeral());
    let guest = Identity::ephemeral();
    let mut a = room.bluetooth(&guest, "Guest");
    room.pump(&mut [&mut a], "the guest waits", |_, c| is_waiting(c[0]));
    let peer = room.waiting();
    assert!(!room.host.pending_signed_in(peer));
    assert!(room.host.decline_pending(peer));
    room.pump(&mut [&mut a], "the guest is told no", |_, c| c[0].phase().is_dead());
    assert_eq!(*a.phase(), ClientPhase::Closed(HOST_SAID_NO.into()));
    // The same phone may ask again.
    let mut b = room.bluetooth(&guest, "Guest");
    room.pump(&mut [&mut b], "the same guest asks again", |_, c| is_waiting(c[0]));
    let peer = room.waiting();
    assert!(room.host.accept_pending(peer));
    room.pump(&mut [&mut b], "the guest is in", |_, c| in_lobby(c[0]));
}

/// Every seat taken, with players at both doors: whoever comes next, by either
/// door, reads that the room is full. Not that the race has started, which is
/// what a shut door says. When someone leaves there is a place again.
#[test]
fn a_full_room_says_it_is_full_at_both_doors() {
    let mut room = Room::lobby(approved());
    let mut blue = [room.bluetooth(&Identity::ephemeral(), "B0"), room.bluetooth(&Identity::ephemeral(), "B1")];
    let [a, b] = &mut blue;
    room.pump(&mut [a, b], "both wait", |r, _| r.host.pending_joiners().len() == 2);
    for p in room.host.pending_joiners().to_vec() {
        assert!(room.host.accept_pending(p.peer));
    }
    let mut wifi: Vec<ClientSession> = Vec::new();
    fn all<'a>(blue: &'a mut [ClientSession; 2], wifi: &'a mut [ClientSession], late: &'a mut [ClientSession]) -> Vec<&'a mut ClientSession> {
        blue.iter_mut().chain(wifi).chain(late).collect()
    }
    for seated in 3..=MAX_SEATS {
        wifi.push(room.wifi(&Identity::ephemeral(), "Wifi"));
        room.pump(&mut all(&mut blue, &mut wifi, &mut []), "a seat", |r, _| r.host.human_count() == seated);
    }
    let full = ClientPhase::Closed("lobby full".into());
    // Twice: being turned away does not shut the door.
    for _ in 0..2 {
        let mut late = [room.bluetooth(&Identity::ephemeral(), "Late"), room.wifi(&Identity::ephemeral(), "Late")];
        room.pump(&mut all(&mut blue, &mut wifi, &mut late), "both are told", |_, c| c[MAX_SEATS..].iter().all(|c| c.phase().is_dead()));
        assert_eq!(late.each_ref().map(|c| c.phase().clone()), [full.clone(), full.clone()]);
    }
    assert_eq!(room.host.human_count(), MAX_SEATS);
    wifi.pop().unwrap().leave();
    room.pump(&mut all(&mut blue, &mut wifi, &mut []), "a place", |r, _| r.host.human_count() == MAX_SEATS - 1);
    wifi.push(room.wifi(&Identity::ephemeral(), "Next"));
    room.pump(&mut all(&mut blue, &mut wifi, &mut []), "full again", |r, _| r.host.human_count() == MAX_SEATS);
    // Once the race runs, that is what they are told.
    let now = room.now();
    assert!(room.host.start_race(now));
    room.pump(&mut all(&mut blue, &mut wifi, &mut []), "the race", |r, _| !r.link.with_lan(|l| l.handle().unwrap().is_open()));
    let mut late = [room.bluetooth(&Identity::ephemeral(), "Late"), room.wifi(&Identity::ephemeral(), "Late")];
    room.pump(&mut all(&mut blue, &mut wifi, &mut late), "both are told", |_, c| c[MAX_SEATS..].iter().all(|c| c.phase().is_dead()));
    for c in &late {
        assert!(matches!(c.phase(), ClientPhase::Failed(why) if why.starts_with("That game has already started.")), "{:?}", c.phase());
    }
}

/// Everything the host's first words give away: a one-time key and the radio id.
#[test]
fn before_a_yes_the_joiner_learns_only_the_radio_id() {
    let host_id = approved();
    let mut room = Room::lobby(host_id.clone());
    room.wifi(&Identity::ephemeral(), "Wifi");
    // Fray's own client, to see all of the welcome.
    let (mine, theirs) = decented_net::virtual_pair("guest", "host", 64);
    room.radio.try_send(theirs).unwrap();
    let raw = decented_net::join_virtual(&room.net, &Identity::ephemeral(), mine);
    let t = Instant::now();
    let door = loop {
        room.host.update(room.now());
        match raw.poll() {
            Some(decented_net::ClientEvent::Connected { host_name, host_pubkey, attestation, .. }) => {
                assert_eq!((host_name.as_str(), attestation), ("Bluetooth game 1A2B", None));
                break host_pubkey.to_bytes();
            }
            Some(decented_net::ClientEvent::Failed { reason, .. }) => panic!("{reason:?}"),
            _ => {}
        }
        assert!(t.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(3));
    };
    assert_ne!(door, host_id.pubkey().to_bytes(), "never the lasting key");
    raw.send_reliable(decented_net::Bytes::from(encode(&ToHost::Hello { proto: PROTO_VERSION, name: "Nosy".into(), character: 0 })));
    let mut heard = Vec::new();
    let quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(600) {
        room.host.update(room.now());
        while let Some(ev) = raw.poll() {
            if let decented_net::ClientEvent::Reliable(b) = ev {
                heard.push(b.to_vec());
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(heard, [encode(&ToClient::Waiting)]);
    // Another opening of the door is another key: the two cannot be linked.
    let again = open_door(&room.link, &room.net, &room.id);
    let (mine, theirs) = decented_net::virtual_pair("guest", "host", 64);
    again.try_send(theirs).unwrap();
    let raw = decented_net::join_virtual(&room.net, &Identity::ephemeral(), mine);
    let t = Instant::now();
    loop {
        room.host.update(room.now());
        if let Some(decented_net::ClientEvent::Connected { host_pubkey, .. }) = raw.poll() {
            assert_ne!(host_pubkey.to_bytes(), door);
            break;
        }
        assert!(t.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// What a joiner knows of the host before and after its yes.
fn host_seen(host_id: Identity) -> (Option<String>, Option<String>, bool) {
    let mut room = Room::lobby(host_id);
    let mut client = room.dial(&Identity::ephemeral());
    let (mut before, mut after) = (None, None);
    let t = Instant::now();
    loop {
        room.host.update(room.now());
        if let Some(p) = room.host.pending_joiners().first().map(|p| p.peer) {
            assert!(!client.host_signed_in() && client.migration_keys().is_err());
            assert!(room.host.accept_pending(p));
        }
        while let Some(ev) = client.poll() {
            match ev {
                ClientNetEvent::Connected { host } => {
                    before = host.map(|h| h.pubkey);
                    client.send_reliable(encode(&ToHost::Hello { proto: PROTO_VERSION, name: "Me".into(), character: 0 }));
                }
                ClientNetEvent::HostProven { host } => after = Some(host.pubkey),
                ClientNetEvent::Reliable(b) if b == encode(&ToClient::Waiting) => assert!(after.is_none()),
                ClientNetEvent::Reliable(_) => {
                    assert!(after.is_some(), "nothing gets past before the host has proved its key");
                    assert_eq!(client.link_path(), Some(LinkPath::Bluetooth));
                    assert!(client.migration_keys().is_err(), "a Bluetooth link never arms");
                    return (before, after, client.host_signed_in());
                }
                ClientNetEvent::Failed(why) | ClientNetEvent::Disconnected { reason: why, .. } => panic!("{why}"),
                _ => {}
            }
        }
        assert!(t.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn after_a_yes_a_signed_in_host_is_verified_and_a_signed_out_one_is_neutral() {
    let id = approved();
    assert_eq!(host_seen(id.clone()), (None, Some(id.pubkey().to_hex()), true));
    let id = Identity::ephemeral();
    assert_eq!(host_seen(id.clone()), (None, Some(id.pubkey().to_hex()), false));
    // Someone else's approval names someone else's key: it counts as none.
    let borrowed = Identity::ephemeral().with_attestation(approved().attestation().unwrap().into());
    assert_eq!(host_seen(borrowed.clone()), (None, Some(borrowed.pubkey().to_hex()), false));
}

/// A host of our own making at the other end, that says `lines` to a joiner.
fn dishonest(lines: impl Fn([u8; 32]) -> Vec<ToClient>) -> (ClientSession, QuicClientEnd) {
    let net = cfg();
    let (radio, links) = decented_net::virtual_link_queue(4);
    let mut door = host_virtual_room(&net, &Identity::ephemeral(), "Bluetooth game", links);
    door.set_nearby_guests(true);
    let key = door.handle().unwrap().door_key().unwrap();
    let (mine, theirs) = decented_net::virtual_pair("guest", "host", 64);
    radio.try_send(theirs).unwrap();
    let mut client = ClientSession::new(Box::new(join_virtual(&net, &Identity::ephemeral(), mine)), "Me", 0);
    let t = Instant::now();
    let mut said = false;
    while !client.phase().is_dead() && t.elapsed() < Duration::from_secs(8) {
        while let Some(ev) = door.poll() {
            if let HostNetEvent::Reliable { peer, .. } = ev {
                if !std::mem::replace(&mut said, true) {
                    for m in lines(key) {
                        door.send_reliable(peer, encode(&m));
                    }
                }
            }
        }
        client.update(t.elapsed().as_millis() as u64, Input::default());
        if said && t.elapsed() > Duration::from_secs(3) {
            break;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(said, "the joiner never spoke");
    (client, QuicClientEnd { _door: door, _radio: radio })
}

/// Keeps the dishonest host's link up while the test looks at the client.
struct QuicClientEnd {
    _door: race_session::QuicHost,
    _radio: VirtualLinkSender,
}

#[test]
fn a_host_that_will_not_prove_its_key_gets_nowhere() {
    let welcome = || ToClient::Welcome { proto: PROTO_VERSION, seat: 1 };
    let refused = ClientPhase::Failed("The host couldn't show it is who it says.".into());
    let (c, _end) = dishonest(|_| vec![ToClient::Waiting, welcome()]);
    assert_eq!(*c.phase(), refused, "a welcome with no proof");
    let (c, _end) = dishonest(|_| vec![ToClient::HostKey { key: Identity::ephemeral().pubkey().to_bytes(), sig: [7; 64] }, welcome()]);
    assert_eq!(*c.phase(), refused, "someone else's key");
    let (c, _end) = dishonest(|_| vec![ToClient::HostAttestation("x".repeat(900)); 3]);
    assert_eq!(*c.phase(), refused, "an approval with no end");
    // A flood of anything else is dropped, and so is a way into a Keep.
    let pass = KeepPass { host_key: [1; 32], secret: [2; 32] };
    let (mut c, _end) = dishonest(|_| {
        let mut lines = vec![ToClient::Waiting];
        lines.extend(std::iter::repeat_n(ToClient::KeepPass(pass.clone()), 500));
        lines
    });
    assert_eq!(*c.phase(), ClientPhase::Waiting);
    assert!(c.take_keep_passes().is_empty() && c.host_identity().is_none());
}

/// "Virtual" is only a word in the joiner's hello. A peer who says it on the
/// network door is on the network: no card, no Bluetooth pace, no Bluetooth cap,
/// and it does not stop the room from being protected.
#[test]
fn a_network_peer_that_says_it_is_virtual_is_not_on_bluetooth() {
    let net = cfg();
    let id = approved();
    // A listener whose peers all report the virtual path, taken as a network one.
    let (radio, links) = decented_net::virtual_link_queue(4);
    let info = decented_net::RoomInfo { name: "Room".into(), max_players: 8 };
    let mut liar = race_session::QuicHost::new(decented_net::host_virtual(&net, &id, info, links));
    let (mine, theirs) = decented_net::virtual_pair("guest", "host", 64);
    radio.try_send(theirs).unwrap();
    let raw = decented_net::join_virtual(&net, &approved(), mine);
    let t = Instant::now();
    let path = loop {
        raw.poll();
        if let Some(HostNetEvent::Joined { peer, path }) = liar.poll() {
            assert_eq!(liar.peer_path(peer), Some(LinkPath::Lan));
            assert!(!is_bluetooth_peer(peer) && liar.host_proof(peer).is_none());
            break path;
        }
        assert!(t.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(3));
    };
    assert_eq!(path, LinkPath::Lan);
}

fn arming_reason(room: &mut Room, peer: u32) -> migration::ArmingState {
    let (link, net, id) = (room.link.clone(), room.net.clone(), room.id.clone());
    let host = &mut room.host;
    link.with_lan(|lan| migration::HostArming::start(host, lan, &net, &id, peer).state().clone())
}

#[test]
fn a_bluetooth_player_seated_or_waiting_keeps_the_room_from_being_protected() {
    let mut room = Room::lobby(approved());
    let mut wifi = room.wifi(&approved(), "Wifi");
    room.pump(&mut [&mut wifi], "the Wi-Fi player is in", |_, c| in_lobby(c[0]));
    let wifi_peer = room.host.peer_of_seat(wifi.my_seat().unwrap()).unwrap();
    let mut blue = room.bluetooth(&approved(), "Blue");
    room.pump(&mut [&mut wifi, &mut blue], "someone waits", |_, c| is_waiting(c[1]));
    let refusal = |name: &str| migration::ArmingState::Refused { reason: format!("Arming is refused while Bluetooth players are in the room ({name}).") };
    assert_eq!(arming_reason(&mut room, wifi_peer), refusal("a joiner"));
    let peer = room.waiting();
    assert!(room.host.accept_pending(peer));
    assert_eq!(arming_reason(&mut room, wifi_peer), refusal("Blue"));
    assert!(!room.host.migration_frozen(), "nothing is held");
    // Bluetooth off does not make them a Wi-Fi player.
    room.link.close_bluetooth();
    assert_eq!(arming_reason(&mut room, wifi_peer), refusal("Blue"));
    // Once they have gone the room can be protected.
    blue.leave();
    room.pump(&mut [&mut wifi], "Blue has left", |r, _| r.host.human_count() == 1 && r.link.bluetooth_links() == 0);
    assert_eq!(arming_reason(&mut room, wifi_peer), migration::ArmingState::Asking);
}

#[test]
fn bluetooth_off_keeps_whoever_is_in_and_answers_whoever_waits() {
    let mut room = Room::lobby(approved());
    let mut a = room.bluetooth(&Identity::ephemeral(), "In");
    room.pump(&mut [&mut a], "A waits", |_, c| is_waiting(c[0]));
    let peer = room.waiting();
    room.host.accept_pending(peer);
    let mut b = room.bluetooth(&Identity::ephemeral(), "Waiting");
    room.pump(&mut [&mut a, &mut b], "A is in, B waits", |_, c| in_lobby(c[0]) && is_waiting(c[1]));
    room.host.drop_waiting(HOST_NO_ANSWER);
    room.link.close_bluetooth();
    assert_eq!(room.link.bluetooth(), BluetoothStatus::Off);
    room.pump(&mut [&mut a, &mut b], "B is told", |_, c| c[1].phase().is_dead());
    assert_eq!(*b.phase(), ClientPhase::Closed(HOST_NO_ANSWER.into()));
    let before = a.lobby().cloned();
    a.set_ready(true);
    room.pump(&mut [&mut a], "A is still heard", |_, c| c[0].lobby().is_some_and(|l| l.seats.iter().any(|s| s.name == "In" && s.ready)));
    assert_ne!(a.lobby().cloned(), before);
    // On again: a new door into the same room.
    room.radio = open_door(&room.link, &room.net, &room.id);
    let mut c = room.bluetooth(&Identity::ephemeral(), "New");
    room.pump(&mut [&mut a, &mut c], "someone new waits", |_, c| is_waiting(c[1]));
    let peer = room.waiting();
    room.host.accept_pending(peer);
    room.pump(&mut [&mut a, &mut c], "and is let in", |r, c| in_lobby(c[1]) && r.host.human_count() == 2);
}

fn pilot(c: &ClientSession) -> Input {
    c.view().map_or(Input::default(), |v| {
        if v.world.phase == RacePhase::Countdown && v.hud.countdown > 0.25 {
            Input::default()
        } else {
            bot_input(&v.world, v.you, BotLevel::Hard)
        }
    })
}

/// Race until `done`, at 60 frames a second.
fn race(room: &mut Room, clients: &mut [&mut ClientSession], limit: Duration, done: impl Fn(&Room, &[&mut ClientSession]) -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < limit {
        let now = room.now();
        room.host.update(now);
        for c in clients.iter_mut() {
            let input = pilot(c);
            c.update(now, input);
        }
        if done(room, clients) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    false
}

#[test]
fn a_whole_race_with_one_player_on_wifi_and_one_on_bluetooth() {
    let mut room = Room::new(approved(), HostConfig { bots: 2, laps: 1, track: TrackId::Savanna, auto_start: true, ..HostConfig::default() });
    let mut wifi = room.wifi(&Identity::ephemeral(), "Wifi");
    room.pump(&mut [&mut wifi], "Wi-Fi in", |_, c| in_lobby(c[0]));
    let mut blue = room.bluetooth(&Identity::ephemeral(), "Blue");
    room.pump(&mut [&mut wifi, &mut blue], "Bluetooth waits", |_, c| is_waiting(c[1]));
    let peer = room.waiting();
    room.host.accept_pending(peer);
    room.pump(&mut [&mut wifi, &mut blue], "Bluetooth in", |_, c| in_lobby(c[1]));
    blue.record_net();
    wifi.set_ready(true);
    blue.set_ready(true);
    let finished = race(&mut room, &mut [&mut wifi, &mut blue], Duration::from_secs(240), |r, c| {
        r.host.phase() == HostPhase::Results && c.iter().all(|c| c.results().is_some())
    });
    assert!(finished, "{:?} {:?} {:?}", room.host.phase(), wifi.phase(), blue.phase());
    assert_eq!(wifi.results(), blue.results());
    let rows = &blue.results().unwrap().rows;
    for name in ["Wifi", "Blue"] {
        assert!(rows.iter().any(|r| r.name == name && !r.bot && r.time.is_some()), "{name} finished: {rows:?}");
    }
    let net = blue.net_collector().unwrap().summary();
    assert!((net.snapshot_expected_gap_ms - 200.0 / 3.0).abs() < 0.01, "15 a second: {}", net.snapshot_expected_gap_ms);
}

/// The host's radio: one packet in the air at a time, whoever sends it.
struct Air {
    /// When the packet now in the air has gone.
    free_at: tokio::sync::Mutex<tokio::time::Instant>,
    bits_per_s: f64,
    delay: Duration,
    /// Bits and packets sent, host to joiners and back.
    sent: [AtomicU64; 2],
    packets: [AtomicU64; 2],
}

/// Bytes a radio adds to each packet: our length prefix and L2CAP's headers.
const RADIO_HEADER: usize = 8;

impl Air {
    fn new(kbps: usize, delay: Duration) -> Arc<Air> {
        Arc::new(Air {
            free_at: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            bits_per_s: kbps as f64 * 1000.0,
            delay,
            sent: Default::default(),
            packets: Default::default(),
        })
    }

    fn bits(&self) -> [u64; 2] {
        self.sent.each_ref().map(|n| n.load(Ordering::Relaxed))
    }

    fn packets(&self) -> [u64; 2] {
        self.packets.each_ref().map(|n| n.load(Ordering::Relaxed))
    }

    /// A link whose packets share this air, and wait their turn in a queue of `queue`.
    fn link(self: &Arc<Self>, rt: &tokio::runtime::Runtime, queue: usize) -> (VirtualLink, VirtualLink) {
        let (joiner, radio_a) = decented_net::virtual_pair("joiner", "host", queue);
        let (radio_b, host) = decented_net::virtual_pair("joiner", "host", queue);
        for (up, mut from, to) in [(1, radio_a.rx, radio_b.tx), (0, radio_b.rx, radio_a.tx)] {
            let air = self.clone();
            rt.spawn(async move {
                let (late, mut arrive) = tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
                tokio::spawn(async move {
                    while let Some((at, packet)) = arrive.recv().await {
                        tokio::time::sleep_until(at).await;
                        if to.send(packet).await.is_err() {
                            break;
                        }
                    }
                });
                while let Some(packet) = from.recv().await {
                    let mut free_at = air.free_at.lock().await;
                    let bits = ((packet.len() + RADIO_HEADER) * 8) as f64;
                    air.sent[up].fetch_add(bits as u64, Ordering::Relaxed);
                    air.packets[up].fetch_add(1, Ordering::Relaxed);
                    // Counted on, not slept packet by packet: a timer is a millisecond coarse.
                    let gone = (*free_at).max(tokio::time::Instant::now()) + Duration::from_secs_f64(bits / air.bits_per_s);
                    *free_at = gone;
                    if gone > tokio::time::Instant::now() + Duration::from_millis(1) {
                        tokio::time::sleep_until(gone).await;
                    }
                    drop(free_at);
                    if late.send((gone + air.delay, packet)).is_err() {
                        break;
                    }
                }
            });
        }
        (joiner, host)
    }
}

/// How the race looked to one Bluetooth player, over the time watched.
struct Seen {
    racing: bool,
    pace_ms: f64,
    missing_percent: f64,
    /// How far back the others are drawn.
    back_ms: f64,
    /// Share of frames with nothing newer to draw.
    dry: f64,
    says: String,
}

fn seen(c: &mut ClientSession, before: &ClientStats) -> Seen {
    let n = c.net_collector().unwrap().summary();
    let s = c.stats();
    let gap = n.snapshot_gap_ms.unwrap();
    let dry = (s.interp_starved_frames - before.interp_starved_frames) as f64 / (s.interp_frames - before.interp_frames).max(1) as f64;
    Seen {
        racing: *c.phase() == ClientPhase::Racing,
        pace_ms: n.snapshot_expected_gap_ms,
        missing_percent: n.snapshots_missing.percent(),
        back_ms: f64::from(s.interp_delay_ms),
        dry,
        says: format!(
            "rtt {:?} ms, snapshots {} missing {:.1}%, gap p50 {:.0} p95 {:.0} max {:.0} ms, others drawn {:.0} ms back, dry {:.1}%, worst correction {:.2} m",
            c.rtt_ms(), n.snapshots, n.snapshots_missing.percent(), gap.p50, gap.p95, gap.max, s.interp_delay_ms, dry * 100.0, s.max_correction_m
        ),
    }
}

/// What we call playable. `starved`: the share of the host's ticks that had to guess an input.
fn playable(players: &[Seen], starved: f64) -> Result<(), String> {
    for p in players {
        let ok = p.racing && (p.pace_ms - 200.0 / 3.0).abs() < 0.01 && p.missing_percent < 5.0 && p.back_ms < 300.0 && p.dry < 0.05;
        if !ok {
            return Err(p.says.clone());
        }
    }
    if starved < 0.05 { Ok(()) } else { Err(format!("starved {starved}")) }
}

/// Bytes QUIC adds to one message, and an acknowledgement on its own. The
/// simulated radio sends one of those for every packet, which is more than QUIC
/// does: `the_simulated_radio_charges_no_less_than_quic_does` holds it to that.
const QUIC_HEADER: usize = 32;
const QUIC_ACK: usize = 40;
/// Most of a message in one packet (the link's packets are 1,200 B).
const QUIC_ROOM: usize = 1150;
/// Packets waiting at each end of a link, and the lossy bytes waiting behind them.
const RADIO_QUEUE: usize = 16;
const LOSSY_QUEUE: usize = 2048;

enum Sent {
    /// Part of a reliable message, or all of it (the last part carries it).
    Reliable(Option<Vec<u8>>),
    Lossy(Vec<u8>),
    Ack,
}

/// One end of a simulated link, and what is on its way out.
#[derive(Default)]
struct End {
    /// With their size on the air.
    waiting: VecDeque<(usize, Sent)>,
    /// `(when, message, lossy)` for the other end to take.
    arriving: VecDeque<(f64, Vec<u8>, bool)>,
}

impl End {
    fn send(&mut self, bytes: Vec<u8>, lossy: bool) {
        let size = |n: usize| n + QUIC_HEADER + RADIO_HEADER;
        if lossy {
            self.waiting.push_back((size(bytes.len()), Sent::Lossy(bytes)));
            // What the radio has not taken yet is held to a length: the oldest goes.
            loop {
                let held = || self.waiting.iter().enumerate().skip(RADIO_QUEUE).filter_map(|(i, (_, s))| match s {
                    Sent::Lossy(b) => Some((i, b.len())),
                    _ => None,
                });
                if held().map(|(_, n)| n).sum::<usize>() <= LOSSY_QUEUE {
                    break;
                }
                let oldest = held().next().unwrap().0;
                self.waiting.remove(oldest);
            }
            return;
        }
        let parts = bytes.len().div_ceil(QUIC_ROOM).max(1);
        for _ in 1..parts {
            self.waiting.push_back((size(QUIC_ROOM), Sent::Reliable(None)));
        }
        let last = bytes.len() - (parts - 1) * QUIC_ROOM;
        self.waiting.push_back((size(last), Sent::Reliable(Some(bytes))));
    }
}

/// [`Air`] on a clock of its own, so a busy machine changes nothing: the same
/// single channel, the same queues, and QUIC as sizes. No packet is lost.
struct SimAir {
    bits_per_ms: f64,
    delay_ms: f64,
    free_at: f64,
    /// Host to joiner and joiner to host, for each link in turn.
    ends: Vec<End>,
    turn: usize,
    bits: f64,
    /// The longest any queue has been.
    deepest: usize,
}

impl SimAir {
    /// Send whatever has had its turn by `now`.
    fn run(&mut self, now: f64) {
        self.deepest = self.ends.iter().map(|e| e.waiting.len()).fold(self.deepest, usize::max);
        while self.free_at < now {
            let n = self.ends.len();
            let Some(i) = (0..n).map(|k| (self.turn + k) % n).find(|&i| !self.ends[i].waiting.is_empty()) else {
                self.free_at = now;
                return;
            };
            self.turn = i + 1;
            let (size, what) = self.ends[i].waiting.pop_front().unwrap();
            let bits = (size * 8) as f64;
            self.bits += bits;
            self.free_at += bits / self.bits_per_ms;
            let at = self.free_at + self.delay_ms;
            match what {
                Sent::Ack => continue,
                Sent::Reliable(None) => {}
                Sent::Reliable(Some(b)) => self.ends[i].arriving.push_back((at, b, false)),
                Sent::Lossy(b) => self.ends[i].arriving.push_back((at, b, true)),
            }
            self.ends[i ^ 1].waiting.push_back((QUIC_ACK + RADIO_HEADER, Sent::Ack));
        }
    }

    fn take(&mut self, end: usize, now: f64) -> Option<(Vec<u8>, bool)> {
        let q = &mut self.ends[end].arriving;
        q.front().is_some_and(|m| m.0 <= now).then(|| q.pop_front().unwrap()).map(|(_, b, lossy)| (b, lossy))
    }
}

/// A joiner's end of a simulated link. It carries both directions: `inner` is
/// instant, and everything through it waits here for the radio.
struct SimLink {
    inner: LoopbackClient,
    air: Arc<Mutex<SimAir>>,
    clock: Arc<AtomicU64>,
    /// This link's two ends in `air`: host to joiner, then joiner to host.
    down: usize,
}

impl SimLink {
    fn new(hub: &LoopbackHub, air: &Arc<Mutex<SimAir>>, clock: &Arc<AtomicU64>) -> SimLink {
        let ends = &mut air.lock().unwrap().ends;
        ends.extend([End::default(), End::default()]);
        SimLink { inner: hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth), air: air.clone(), clock: clock.clone(), down: ends.len() - 2 }
    }

    /// The radio's part, every millisecond: `poll` alone would leave the host's
    /// words unsent until this phone's next frame.
    fn carry(&mut self) -> Vec<ClientNetEvent> {
        let now = self.clock.load(Ordering::Relaxed) as f64;
        let mut air = self.air.lock().unwrap();
        air.run(now);
        let mut other = Vec::new();
        while let Some(ev) = self.inner.poll() {
            match ev {
                ClientNetEvent::Reliable(b) => air.ends[self.down].send(b, false),
                ClientNetEvent::Lossy(b) => air.ends[self.down].send(b, true),
                ev => other.push(ev),
            }
        }
        while let Some((b, lossy)) = air.take(self.down + 1, now) {
            if lossy { self.inner.send_lossy(b) } else { self.inner.send_reliable(b) }
        }
        other
    }
}

/// A [`SimLink`] shared by a session and the clock that drives it.
struct Shared {
    link: Arc<Mutex<SimLink>>,
    events: Arc<Mutex<VecDeque<ClientNetEvent>>>,
}

impl ClientTransport for Shared {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        if let Some(ev) = self.events.lock().unwrap().pop_front() {
            return Some(ev);
        }
        let link = self.link.lock().unwrap();
        let now = link.clock.load(Ordering::Relaxed) as f64;
        let got = link.air.lock().unwrap().take(link.down, now);
        got.map(|(b, lossy)| if lossy { ClientNetEvent::Lossy(b) } else { ClientNetEvent::Reliable(b) })
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        let link = self.link.lock().unwrap();
        link.air.lock().unwrap().ends[link.down + 1].send(bytes, false);
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        let link = self.link.lock().unwrap();
        link.air.lock().unwrap().ends[link.down + 1].send(bytes, true);
    }
    fn rtt_ms(&self) -> Option<u32> {
        None
    }
    fn close(&mut self) {
        self.link.lock().unwrap().inner.close();
    }
}

/// A race of eight with `players` of them on one radio of `kbps`, 20 ms away:
/// what each saw over `secs`, and the share of inputs the host had to guess.
fn simulated_race(players: usize, kbps: usize, track: TrackId, secs: u64) -> Result<(), String> {
    let (clock, t) = LoopClock::manual();
    t.store(10_000, Ordering::Relaxed);
    let hub = LoopbackHub::new(clock, 7);
    let mut host = HostAuthority::new_headless(Box::new(hub.host()), HostConfig { bots: 8, laps: 3, track, auto_start: false, ..HostConfig::default() });
    let air = Arc::new(Mutex::new(SimAir { bits_per_ms: kbps as f64, delay_ms: 20.0, free_at: 0.0, ends: Vec::new(), turn: 0, bits: 0.0, deepest: 0 }));
    let mut phones: Vec<(ClientSession, Arc<Mutex<SimLink>>, Arc<Mutex<VecDeque<ClientNetEvent>>>)> = (0..players)
        .map(|i| {
            let link = Arc::new(Mutex::new(SimLink::new(&hub, &air, &t)));
            let events = Arc::new(Mutex::new(VecDeque::new()));
            let session = ClientSession::new(Box::new(Shared { link: link.clone(), events: events.clone() }), &format!("B{i}"), i as u8);
            (session, link, events)
        })
        .collect();
    // 60 frames a second on every phone, none in step with another.
    let run = |host: &mut HostAuthority, phones: &mut Vec<(ClientSession, Arc<Mutex<SimLink>>, _)>, ms: u64| {
        for _ in 0..ms {
            let now = t.fetch_add(1, Ordering::Relaxed) + 1;
            let frame = |phase: u64| (now + phase) * 60 / 1000 != (now + phase - 1) * 60 / 1000;
            if frame(0) {
                host.update(now);
            }
            for (i, (c, link, events)) in phones.iter_mut().enumerate() {
                let events: &Arc<Mutex<VecDeque<ClientNetEvent>>> = events;
                events.lock().unwrap().extend(link.lock().unwrap().carry());
                if frame(5 * (i as u64 + 1)) {
                    let input = pilot(c);
                    c.update(now, input);
                }
            }
        }
    };
    run(&mut host, &mut phones, 1000);
    while let Some(p) = host.pending_joiners().first().map(|p| p.peer) {
        assert!(host.accept_pending(p));
    }
    run(&mut host, &mut phones, 4000);
    assert_eq!(host.bluetooth_players(), players);
    assert!(phones.iter().all(|(c, ..)| in_lobby(c) && c.clock_offset_ms().is_some()));
    assert!(host.start_race(t.load(Ordering::Relaxed)));
    run(&mut host, &mut phones, 6000);
    phones.iter_mut().for_each(|(c, ..)| c.record_net());
    let (ticks, starved, bits) = (host.stats().ticks, host.stats().starved_ticks, air.lock().unwrap().bits);
    air.lock().unwrap().deepest = 0;
    let before: Vec<ClientStats> = phones.iter().map(|(c, ..)| c.stats().clone()).collect();
    run(&mut host, &mut phones, secs * 1000);
    let share = (host.stats().starved_ticks - starved) as f64 / ((host.stats().ticks - ticks) * players as u64) as f64;
    let players: Vec<Seen> = phones.iter_mut().zip(&before).map(|((c, ..), b)| seen(c, b)).collect();
    let used = (air.lock().unwrap().bits - bits) / (secs * 1000) as f64;
    let deepest = air.lock().unwrap().deepest;
    eprintln!("{} players on {kbps} kbit/s, {track:?}: {used:.0} kbit/s used, {deepest} packets waiting at most, host starved {:.2}% of inputs", players.len(), share * 100.0);
    for p in &players {
        eprintln!("  {}", p.says);
    }
    // A phone drops what its queue cannot hold: a playable race never fills it.
    playable(&players, share).and(if deepest < RADIO_QUEUE { Ok(()) } else { Err(format!("{deepest} packets waiting")) })
}

/// As many Bluetooth players as a room takes, eight racers, one radio at the
/// speed the cap was worked out from (docs/api/race-session.md): the race
/// stays playable. On a simulated clock, so the machine's load has no part in it.
#[test]
fn a_full_race_on_one_slow_radio_stays_playable() {
    for track in [TrackId::Savanna, TrackId::Dune] {
        assert_eq!(simulated_race(MAX_BLUETOOTH_PLAYERS, 500, track, 30), Ok(()));
    }
    // The limits can tell: a radio a fifth slower is not enough for as many.
    assert!(simulated_race(MAX_BLUETOOTH_PLAYERS, 400, TrackId::Savanna, 12).is_err());
}

/// The simulated radio stands on these sizes. Real QUIC over a real relay, at a
/// race's pace and sizes: it must never cost more than the simulation charges.
/// Bytes and packets only, so a slow machine does not matter.
#[test]
fn the_simulated_radio_charges_no_less_than_quic_does() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let air = Air::new(1_000_000, Duration::from_millis(20));
    let net = cfg();
    let (radio, links) = decented_net::virtual_link_queue(4);
    let mut door = host_virtual_room(&net, &Identity::ephemeral(), "Bluetooth game", links);
    door.set_nearby_guests(true);
    let (mine, theirs) = air.link(&rt, RADIO_QUEUE);
    radio.try_send(theirs).unwrap();
    let mut client = join_virtual(&net, &Identity::ephemeral(), mine);
    let t = Instant::now();
    let (mut peer, mut linked) = (None, false);
    while peer.is_none() || !linked {
        if let Some(HostNetEvent::Joined { peer: p, .. }) = door.poll() {
            peer = Some(p);
        }
        linked |= matches!(client.poll(), Some(ClientNetEvent::Connected { .. }));
        assert!(t.elapsed() < WAIT, "never linked");
        std::thread::sleep(Duration::from_millis(3));
    }
    // As a player does. The door lets go of a phone that says nothing for ten seconds.
    client.send_reliable(encode(&ToHost::Hello { proto: PROTO_VERSION, name: "Guest".into(), character: 0 }));
    std::thread::sleep(Duration::from_millis(500));
    let (bits, packets) = (air.bits(), air.packets());
    let (mut messages, mut payload, mut heard) = ([0u64; 2], [0u64; 2], 0);
    for tick in 0..600u32 {
        let mut say = |up: usize, n: usize| {
            messages[up] += 1;
            payload[up] += n as u64;
            vec![7u8; n]
        };
        if tick % 4 == 0 {
            door.send_lossy(peer.unwrap(), say(0, 833));
        }
        if tick % 2 == 0 {
            client.send_lossy(say(1, 26));
        }
        while let Some(ev) = door.poll() {
            heard += u64::from(matches!(ev, HostNetEvent::Lossy { .. }));
        }
        client.poll();
        std::thread::sleep(Duration::from_millis(16));
    }
    std::thread::sleep(Duration::from_millis(500));
    while let Some(ev) = door.poll() {
        heard += u64::from(matches!(ev, HostNetEvent::Lossy { .. }));
    }
    let real = [0, 1].map(|i| (air.bits()[i] - bits[i]) / 8);
    let count = [0, 1].map(|i| air.packets()[i] - packets[i]);
    let ack = (QUIC_ACK + RADIO_HEADER) as u64;
    let charged = [0, 1].map(|i| payload[i] + messages[i] * (QUIC_HEADER + RADIO_HEADER) as u64 + messages[1 - i] * ack);
    eprintln!("{messages:?} messages, {payload:?} B; on the air {real:?} B in {count:?} packets; the simulation charges {charged:?} B");
    assert_eq!(heard, messages[1], "nothing was held back or dropped");
    assert!(count[0] >= messages[0] && real[0] >= payload[0]);
    assert!(real[0] <= charged[0] && real[1] <= charged[1]);
}

/// The same race over real QUIC, in real time, for figures and for checking the
/// simulation by hand on a quiet machine: `cargo test ... -- --ignored`.
/// `BT_PLAYERS`, `BT_KBPS` and `BT_QUEUE` try other radios.
#[test]
#[ignore = "real time: needs a quiet machine"]
fn a_full_race_on_one_slow_radio_in_real_time() {
    let env = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let players = env("BT_PLAYERS", MAX_BLUETOOTH_PLAYERS);
    let kbps = env("BT_KBPS", 500);
    let queue = env("BT_QUEUE", RADIO_QUEUE);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let air = Air::new(kbps, Duration::from_millis(20));
    let mut room = Room::new(approved(), HostConfig { bots: 8, laps: 3, track: TrackId::Savanna, auto_start: false, ..HostConfig::default() });
    let mut clients: Vec<ClientSession> = Vec::new();
    for i in 0..players {
        let (mine, theirs) = air.link(&rt, queue);
        room.radio.try_send(theirs).unwrap();
        clients.push(ClientSession::new(Box::new(join_virtual(&room.net, &Identity::ephemeral(), mine)), &format!("B{i}"), i as u8));
        let mut all: Vec<&mut ClientSession> = clients.iter_mut().collect();
        room.pump(&mut all, "the next one waits", |_, c| is_waiting(c.last().unwrap()));
        let peer = room.waiting();
        assert!(room.host.accept_pending(peer));
        room.pump(&mut all, "and is in", |_, c| in_lobby(c.last().unwrap()));
    }
    let mut all: Vec<&mut ClientSession> = clients.iter_mut().collect();
    room.pump(&mut all, "clocks agree", |_, c| c.iter().all(|c| c.clock_offset_ms().is_some()));
    let now = room.now();
    assert!(room.host.start_race(now));
    race(&mut room, &mut all, Duration::from_secs(6), |_, _| false);
    for c in all.iter_mut() {
        c.record_net();
    }
    let (ticks, starved) = (room.host.stats().ticks, room.host.stats().starved_ticks);
    let before: Vec<_> = all.iter().map(|c| c.stats().clone()).collect();
    let sent = air.bits();
    race(&mut room, &mut all, Duration::from_secs(12), |_, _| false);
    let each = |i: usize| (air.bits()[i] - sent[i]) as f64 / 12_000.0 / players as f64;
    eprintln!("on the air, each player: {:.0} kbit/s down, {:.0} up", each(0), each(1));
    let share = (room.host.stats().starved_ticks - starved) as f64 / ((room.host.stats().ticks - ticks) * players as u64) as f64;
    eprintln!("{players} players on {kbps} kbit/s, queue {queue}: host starved {:.2}% of inputs", share * 100.0);
    let players: Vec<Seen> = all.iter_mut().zip(&before).map(|(c, b)| seen(c, b)).collect();
    for p in &players {
        eprintln!("  {}", p.says);
    }
    // Beside it, what the simulation makes of the same radio.
    let _ = simulated_race(players.len(), kbps, TrackId::Savanna, 12);
    assert_eq!(playable(&players, share), Ok(()));
}
