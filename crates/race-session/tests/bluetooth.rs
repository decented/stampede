//! Bluetooth play over real QUIC: the two doors of one room, what a stranger in
//! radio range learns, how the host proves itself after its yes, and a race on
//! a slow radio link. The radio is Fray's in-memory virtual link; nothing here
//! says how a phone's own radio behaves.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use decented_net::{Identity, LanRoom, NetConfig, VirtualLink, VirtualLinkSender};
use race_core::{bot_input, BotLevel, Input, RacePhase, TrackId};
use race_session::host::{HOST_NO_ANSWER, HOST_SAID_NO};
use race_session::proto::{encode, ToClient, ToHost, PROTO_VERSION};
use race_session::{
    host_room, host_virtual_room, is_bluetooth_peer, join_nearby, join_virtual, migration, BluetoothStatus,
    ClientNetEvent, ClientPhase, ClientSession, ClientTransport, HostAuthority, HostConfig, HostLink, HostNetEvent, HostPhase,
    HostTransport, KeepPass, LinkPath, QuicClient, Radio, APP_TAG, MAX_BLUETOOTH_PLAYERS,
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
        let mut host = HostAuthority::new_headless(Box::new(link.clone()), cfg_);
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
/// still gets through to the host, and the silent ones may come back (no ban).
#[test]
fn a_crowd_of_silent_links_does_not_fill_the_door() {
    let mut room = Room::lobby(approved());
    let mut seated = room.bluetooth(&Identity::ephemeral(), "In");
    room.pump(&mut [&mut seated], "one waits", |_, c| is_waiting(c[0]));
    let peer = room.waiting();
    room.host.accept_pending(peer);
    let ids: Vec<Identity> = (0..10).map(|_| Identity::ephemeral()).collect();
    let mut silent: Vec<QuicClient> = ids.iter().map(|id| room.dial(id)).collect();
    let mut real = room.bluetooth(&Identity::ephemeral(), "Real");
    room.pump(&mut [&mut seated, &mut real], "the real one waits", |_, c| in_lobby(c[0]) && is_waiting(c[1]));
    let t = Instant::now();
    let mut gone = 0;
    while gone < silent.len() {
        assert!(t.elapsed() < WAIT, "{gone} let go");
        room.host.update(room.now());
        seated.update(room.now(), Input::default());
        real.update(room.now(), Input::default());
        for c in &mut silent {
            while let Some(ev) = c.poll() {
                gone += usize::from(matches!(ev, ClientNetEvent::Disconnected { .. } | ClientNetEvent::Failed(_)));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(in_lobby(&seated) && is_waiting(&real));
    let peer = room.waiting();
    room.host.decline_pending(peer);
    let mut back = room.bluetooth(&ids[0], "Back");
    room.pump(&mut [&mut seated, &mut back], "one of them asks properly", |_, c| is_waiting(c[1]));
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
    /// Bits sent, host to joiners and back.
    sent: [std::sync::atomic::AtomicU64; 2],
}

/// Bytes a radio adds to each packet: our length prefix and L2CAP's headers.
const RADIO_HEADER: usize = 8;

impl Air {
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
                    air.sent[up].fetch_add(bits as u64, std::sync::atomic::Ordering::Relaxed);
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

/// As many Bluetooth players as a room takes, eight racers, one radio at the
/// speed the cap was worked out from (docs/api/race-session.md): the race
/// stays playable. It runs in real time.
#[test]
fn a_full_race_on_one_slow_radio_stays_playable() {
    let env = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let players = env("BT_PLAYERS", MAX_BLUETOOTH_PLAYERS);
    let kbps = env("BT_KBPS", 500);
    let queue = env("BT_QUEUE", 16);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let air = Arc::new(Air { free_at: tokio::sync::Mutex::new(tokio::time::Instant::now()), bits_per_s: kbps as f64 * 1000.0, delay: Duration::from_millis(20), sent: Default::default() });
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
    let bits = || air.sent.each_ref().map(|b| b.load(std::sync::atomic::Ordering::Relaxed));
    let sent = bits();
    race(&mut room, &mut all, Duration::from_secs(12), |_, _| false);
    let each = |i: usize| (bits()[i] - sent[i]) as f64 / 12_000.0 / players as f64;
    eprintln!("on the air, each player: {:.0} kbit/s down, {:.0} up", each(0), each(1));
    let share = (room.host.stats().starved_ticks - starved) as f64 / ((room.host.stats().ticks - ticks) * players as u64) as f64;
    eprintln!("{players} players on {kbps} kbit/s, queue {queue}: host starved {:.2}% of inputs", share * 100.0);
    for (c, b) in all.iter_mut().zip(&before) {
        let s = c.stats().clone();
        let n = c.net_collector().unwrap().summary();
        let gap = n.snapshot_gap_ms.unwrap();
        let frames = (s.interp_frames - b.interp_frames).max(1);
        let dry = (s.interp_starved_frames - b.interp_starved_frames) as f64 / frames as f64;
        eprintln!(
            "  rtt {:?} ms, snapshots {} missing {:.1}%, gap p50 {:.0} p95 {:.0} max {:.0} ms, others drawn {:.0} ms back, dry {:.1}%, worst correction {:.2} m",
            c.rtt_ms(), n.snapshots, n.snapshots_missing.percent(), gap.p50, gap.p95, gap.max, s.interp_delay_ms, dry * 100.0, s.max_correction_m
        );
        if std::env::var("BT_KBPS").is_ok() {
            continue; // Trying other speeds by hand: only the figures.
        }
        assert_eq!(*c.phase(), ClientPhase::Racing);
        assert!((n.snapshot_expected_gap_ms - 200.0 / 3.0).abs() < 0.01);
        assert!(n.snapshots_missing.percent() < 5.0);
        assert!(s.interp_delay_ms < 300.0 && dry < 0.05, "{} ms back, dry {dry}", s.interp_delay_ms);
    }
    assert!(share < 0.05 || std::env::var("BT_KBPS").is_ok(), "starved {share}");
}
