//! Who a host seats without a My Signet approval, over real QUIC on loopback:
//! people nearby, in a room that opted in, and nobody else. And which hosts a
//! joiner accepts without one.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use decented_net::relay::FakeRelayHub;
use decented_net::{Identity, LanRoom, NetConfig, RoomInfo};
use race_core::Input;
use race_session::proto::{decode, encode, ToClient, ToHost, PROTO_VERSION};
use race_session::{
    host_room, host_virtual_room, join_nearby, join_virtual, migration, ClientNetEvent, ClientSession,
    ClientTransport, HostAuthority, HostConfig, HostNetEvent, HostTransport, PeerKey, QuicClient, QuicHost,
    APP_TAG, SIGN_IN_TO_JOIN,
};

const WAIT: Duration = Duration::from_secs(60);

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// `id` with a persona's approval that ends at unix second `until`.
fn approve(id: Identity, until: u64) -> Identity {
    let persona = nostr::Keys::generate();
    let event = decented_signet::attestation::unsigned_attestation(
        APP_TAG,
        &persona.public_key(),
        &nostr::PublicKey::from_byte_array(id.pubkey().to_bytes()),
        until - decented_signet::attestation::VALIDITY_SECS,
    )
    .sign_with_keys(&persona)
    .unwrap();
    id.with_attestation(serde_json::to_string(&event).unwrap())
}

fn approved() -> Identity {
    approve(Identity::ephemeral(), unix_now() + 80 * 86_400)
}

fn cfg() -> NetConfig {
    let mut net = race_session::net_config(std::env::temp_dir()).lan_only();
    // A beacon port of its own, so no other test's room is heard.
    net.lan_port = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    net.withhold_host_attestation = Some(false);
    net
}

fn info() -> RoomInfo {
    RoomInfo { name: "Guests".into(), max_players: 8 }
}

fn open(host: &mut QuicHost) {
    let t = Instant::now();
    while !host.is_ready() {
        assert_eq!(host.poll(), None);
        assert!(t.elapsed() < WAIT, "the room never opened: {:?}", host.failure());
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The room as a Nearby browser on this machine would list it.
fn listed(host: &QuicHost) -> LanRoom {
    let h = host.handle().unwrap();
    LanRoom {
        name: "Guests".into(),
        code: h.code().into(),
        player_count: 0,
        max_players: 8,
        addr: SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())),
        token: h.lan_token(),
    }
}

/// What came of a join: the peer the host seated, or how it was turned away.
#[derive(Debug)]
enum Outcome {
    Seated(PeerKey),
    Refused(String),
}

fn settle(host: &mut QuicHost, client: &mut QuicClient) -> Outcome {
    let t = Instant::now();
    let (mut peer, mut connected) = (None, false);
    loop {
        while let Some(event) = host.poll() {
            if let HostNetEvent::Joined { peer: p, .. } = event {
                peer = Some(p);
            }
        }
        while let Some(event) = client.poll() {
            match event {
                ClientNetEvent::Connected { .. } => connected = true,
                ClientNetEvent::Failed(why) => return Outcome::Refused(why),
                ClientNetEvent::Disconnected { reason, .. } => return Outcome::Refused(reason),
                _ => {}
            }
        }
        if let (Some(peer), true) = (peer, connected) {
            return Outcome::Seated(peer);
        }
        assert!(t.elapsed() < WAIT, "nothing came of the join (host seated {peer:?}, client connected {connected})");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn seated(host: &mut QuicHost, client: &mut QuicClient) -> PeerKey {
    match settle(host, client) {
        Outcome::Seated(peer) => peer,
        Outcome::Refused(why) => panic!("turned away: {why}"),
    }
}

/// Turned away by the host: never seated, and told why where Fray can carry it.
fn refused(host: &mut QuicHost, client: &mut QuicClient) {
    match settle(host, client) {
        Outcome::Refused(why) => assert!(why == SIGN_IN_TO_JOIN || why.contains("didn't let us in"), "{why}"),
        Outcome::Seated(peer) => panic!("peer {peer} was seated"),
    }
}

fn hears(host: &mut QuicHost, from: PeerKey, text: &[u8]) {
    let t = Instant::now();
    loop {
        if let Some(HostNetEvent::Reliable { peer, bytes }) = host.poll() {
            assert_eq!((peer, bytes.as_slice()), (from, text));
            return;
        }
        assert!(t.elapsed() < WAIT, "the guest's message never came");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_guest_joins_an_open_room_over_the_local_network() {
    let net = cfg();
    let mut host = host_room(&net, &approved(), "Guests");
    host.set_nearby_guests(true);
    open(&mut host);
    let mut client = join_nearby(&net, &Identity::ephemeral(), &listed(&host));
    let peer = seated(&mut host, &mut client);
    assert!(host.is_guest(peer));
    assert!(host.migration_peer_key(peer).is_err(), "a guest has no approved key for arming");
    assert!(client.host_signed_in());
    client.send_reliable(b"hello".to_vec());
    hears(&mut host, peer, b"hello");

    let mut signed = join_nearby(&net, &approved(), &listed(&host));
    let peer = seated(&mut host, &mut signed);
    assert!(!host.is_guest(peer), "a signed-in player nearby is not a guest");
}

#[test]
fn guests_need_the_room_to_opt_in_and_a_refusal_is_not_a_ban() {
    let net = cfg();
    let mut host = host_room(&net, &approved(), "Guests");
    open(&mut host);
    let someone = Identity::ephemeral();
    let room = listed(&host);
    refused(&mut host, &mut join_nearby(&net, &someone, &room));
    host.set_nearby_guests(true);
    let mut again = join_nearby(&net, &someone, &listed(&host));
    seated(&mut host, &mut again);
}

#[test]
fn an_admission_gate_keeps_guests_out_whatever_else_is_set() {
    let net = cfg();
    let mut host = host_room(&net, &approved(), "Guests");
    host.set_nearby_guests(true);
    host.set_admission_gate(Box::new(|_| Ok(())));
    open(&mut host);
    let room = listed(&host);
    refused(&mut host, &mut join_nearby(&net, &Identity::ephemeral(), &room));
    let room = listed(&host);
    seated(&mut host, &mut join_nearby(&net, &approved(), &room));
}

#[test]
fn an_approval_that_does_not_check_out_is_dropped_and_its_owner_is_a_guest() {
    let net = cfg();
    let mut host = host_room(&net, &approved(), "Guests");
    host.set_nearby_guests(true);
    open(&mut host);
    let borrowed = approved().attestation().unwrap().to_string();
    let expired = approve(Identity::ephemeral(), unix_now() - 86_400);
    for id in [
        Identity::ephemeral().with_attestation(borrowed),
        Identity::ephemeral().with_attestation("{}".into()),
        expired,
    ] {
        let mut client = join_nearby(&net, &id, &listed(&host));
        let peer = seated(&mut host, &mut client);
        assert!(host.is_guest(peer));
    }
}

/// The code and the invite both lead to this machine over loopback, so the
/// joiner's own claim about its path is "on this network": it must not count.
#[test]
fn a_code_or_an_invite_needs_an_approval_even_on_the_same_network() {
    const SECRET: [u8; 32] = [7; 32];
    let hub = FakeRelayHub::new();
    let net = cfg();
    let host_id = approved();
    let mut host = QuicHost::new(decented_net::host_with_relay(&net, &host_id, info(), Some(Box::new(hub.client()))));
    host.set_nearby_guests(true);
    open(&mut host);
    host.handle().unwrap().add_invite(SECRET).unwrap();
    // The host listens on an invite's tags a moment after it is added.
    std::thread::sleep(Duration::from_millis(300));
    let code = host.code().unwrap().to_string();
    let by_code = |id: &Identity| QuicClient::new(decented_net::join_with_relay(&net, id, &code, Box::new(hub.client())));
    let by_invite = |id: &Identity| {
        QuicClient::new(decented_net::join_invite_with_relay(&net, id, &SECRET, host_id.pubkey().to_bytes(), Box::new(hub.client())))
    };

    let someone = Identity::ephemeral();
    refused(&mut host, &mut by_code(&someone));
    refused(&mut host, &mut by_invite(&someone));
    // Turned away online, the same phone is welcome from Nearby.
    let mut nearby = join_nearby(&net, &someone, &listed(&host));
    let peer = seated(&mut host, &mut nearby);
    assert!(host.is_guest(peer));
    // And the code still works for someone signed in.
    let mut signed = by_code(&approved());
    let peer = seated(&mut host, &mut signed);
    assert!(!host.is_guest(peer));
}

#[test]
fn a_code_never_leads_to_a_host_who_is_not_signed_in_but_nearby_does() {
    let hub = FakeRelayHub::new();
    let net = cfg();
    let mut host = QuicHost::new(decented_net::host_with_relay(&net, &Identity::ephemeral(), info(), Some(Box::new(hub.client()))));
    host.set_nearby_guests(true);
    open(&mut host);
    let code = host.code().unwrap().to_string();
    let me = approved();
    // Both are on this machine, so the code resolves on the local network too.
    let mut by_code = QuicClient::new(decented_net::join_with_relay(&net, &me, &code, Box::new(hub.client())));
    let t = Instant::now();
    let why = loop {
        host.poll();
        match by_code.poll() {
            Some(ClientNetEvent::Failed(why)) => break why,
            Some(ClientNetEvent::Connected { .. }) => panic!("the host was accepted"),
            _ => {}
        }
        assert!(t.elapsed() < WAIT, "no answer to the join");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(why, "Couldn't confirm the host's My Signet approval.");

    let mut nearby = join_nearby(&net, &me, &listed(&host));
    seated(&mut host, &mut nearby);
    assert!(!nearby.host_signed_in());
    assert!(nearby.migration_keys().is_err(), "this host cannot arm the room");
}

/// A virtual host's joiners prove no local-network token, so Fray calls them
/// `Other`. Only a host known to be virtual from how it was made seats them.
#[test]
fn a_virtual_host_seats_guests_and_a_claimed_virtual_path_does_not() {
    let net = cfg();
    let dial = |host: &mut QuicHost, radio: &decented_net::VirtualLinkSender, id: &Identity| {
        let (mine, theirs) = decented_net::virtual_pair("guest", "host", 256);
        radio.try_send(theirs).expect("the host takes the link");
        let mut client = join_virtual(&net, id, mine);
        let out = settle(host, &mut client);
        (out, client)
    };
    let (radio, links) = decented_net::virtual_link_queue(8);
    let mut host = host_virtual_room(&net, &Identity::ephemeral(), "Guests", links);
    open(&mut host);
    let someone = Identity::ephemeral();
    assert!(matches!(dial(&mut host, &radio, &someone).0, Outcome::Refused(_)), "off by default here too");
    host.set_nearby_guests(true);
    let (out, client) = dial(&mut host, &radio, &someone);
    let Outcome::Seated(peer) = out else { panic!("{out:?}") };
    assert!(host.is_guest(peer) && !client.host_signed_in());

    // The same listener without that knowledge: "Virtual" is the path the
    // joiner is reported with, and that alone opens nothing.
    let (radio, links) = decented_net::virtual_link_queue(8);
    let mut host = QuicHost::new(decented_net::host_virtual(&net, &approved(), info(), links));
    host.set_nearby_guests(true);
    open(&mut host);
    assert!(matches!(dial(&mut host, &radio, &someone).0, Outcome::Refused(_)));
}

/// Approvals that end while people play: someone who came by code goes, with
/// no ban; someone nearby stays as a guest, and so does a nearby host.
#[test]
fn an_approval_that_ends_drops_online_players_and_keeps_nearby_ones() {
    let hub = FakeRelayHub::new();
    let net = cfg();
    let until = unix_now() + 6;
    let host_id = approve(Identity::ephemeral(), until);
    let (near_id, far_id) = (approve(Identity::ephemeral(), until), approve(Identity::ephemeral(), until));
    let mut host = QuicHost::new(decented_net::host_with_relay(&net, &host_id, info(), Some(Box::new(hub.client()))));
    host.set_nearby_guests(true);
    open(&mut host);
    let code = host.code().unwrap().to_string();
    let mut near = join_nearby(&net, &near_id, &listed(&host));
    let near_peer = seated(&mut host, &mut near);
    let mut far = QuicClient::new(decented_net::join_with_relay(&net, &far_id, &code, Box::new(hub.client())));
    let far_peer = seated(&mut host, &mut far);
    assert!(!host.is_guest(near_peer) && near.host_signed_in(), "still approved at the start (a slow machine fails here)");

    let t = Instant::now();
    let (mut left, mut gone) = (Vec::new(), None);
    while left.is_empty() || gone.is_none() || near.host_signed_in() || !host.is_guest(near_peer) {
        while let Some(event) = host.poll() {
            if let HostNetEvent::Left { peer } = event {
                left.push(peer);
            }
        }
        if let Some(event) = far.poll() {
            if let ClientNetEvent::Disconnected { reason, .. } = event {
                gone = Some(reason);
            }
        }
        if let Some(event) = near.poll() {
            assert!(!matches!(event, ClientNetEvent::Disconnected { .. } | ClientNetEvent::Failed(_)), "{event:?}");
        }
        assert!(t.elapsed() < WAIT, "left {left:?}, far end {gone:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(left, [far_peer]);
    near.send_reliable(b"still here".to_vec());
    hears(&mut host, near_peer, b"still here");
    // Not a ban: the same phone comes back from Nearby.
    let mut back = join_nearby(&net, &far_id, &listed(&host));
    let peer = seated(&mut host, &mut back);
    assert!(host.is_guest(peer));
}

#[derive(Clone)]
struct Link(Arc<Mutex<QuicHost>>);

impl HostTransport for Link {
    fn poll(&mut self) -> Option<HostNetEvent> {
        self.0.lock().unwrap().poll()
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_reliable(peer, bytes);
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(peer, bytes);
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kick(peer);
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().set_open(open);
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.lock().unwrap().set_open_keeping_token(open);
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms(peer)
    }
    fn guest(&self, peer: PeerKey) -> bool {
        self.0.lock().unwrap().guest(peer)
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown();
    }
}

/// Everyone in the room is told who is not signed in, and the room cannot be
/// protected while such a player is seated: a clear refusal, nothing held.
#[test]
fn a_seated_guest_is_marked_and_keeps_the_room_from_being_protected() {
    let net = cfg();
    let host_id = approved();
    let link = Link(Arc::new(Mutex::new(host_room(&net, &host_id, "Guests"))));
    link.0.lock().unwrap().set_nearby_guests(true);
    open(&mut link.0.lock().unwrap());
    let mut host = HostAuthority::new_headless(
        Box::new(link.clone()),
        HostConfig { bots: 1, auto_start: false, ..HostConfig::default() },
    );
    let start = Instant::now();
    let join = |id: &Identity, name: &str| {
        let room = listed(&link.0.lock().unwrap());
        ClientSession::new(Box::new(join_nearby(&net, id, &room)), name, 0)
    };
    let pump = |host: &mut HostAuthority, clients: &mut [&mut ClientSession], what: &str, done: &dyn Fn(&HostAuthority, &[&mut ClientSession]) -> bool| {
        while !done(host, clients) {
            let now = start.elapsed().as_millis() as u64;
            host.update(now);
            for c in clients.iter_mut() {
                c.update(now, Input::default());
            }
            assert!(start.elapsed() < WAIT, "never: {what}");
            std::thread::sleep(Duration::from_millis(3));
        }
    };
    let mut signed = join(&approved(), "Signed");
    pump(&mut host, &mut [&mut signed], "the first player is seated", &|h, _| h.human_count() == 1);
    assert!(host.guest_seats().is_empty());
    // A late join is let in once the first player's token has settled.
    let mut guest = join(&Identity::ephemeral(), "Guest");
    pump(&mut host, &mut [&mut signed, &mut guest], "both see the guest's seat", &|_, c| {
        c.iter().all(|c| {
            c.lobby().is_some_and(|l| {
                let seat = |name: &str| l.seats.iter().find(|s| s.name == name).map(|s| s.id);
                match (seat("Signed"), seat("Guest")) {
                    (Some(a), Some(b)) => !c.not_signed_in(a) && c.not_signed_in(b),
                    _ => false,
                }
            })
        })
    });
    let seat = host.lobby_view().seats.iter().find(|s| s.name == "Signed").unwrap().id;
    let peer = host.peer_of_seat(seat).unwrap();
    let arming = migration::HostArming::start(&mut host, &mut link.0.lock().unwrap(), &net, &host_id, peer);
    let migration::ArmingState::Refused { reason } = arming.state() else { panic!("{:?}", arming.state()) };
    assert_eq!(reason, "Protecting the room needs everyone signed in: Guest is not.");
    assert!(!host.migration_frozen());
}

/// The marks are link state: nothing about them reaches a checkpoint, and a
/// host restored from one has none.
#[test]
fn guest_marks_are_in_no_checkpoint() {
    let mut host = HostAuthority::new(Box::new(race_session::NullHostTransport), HostConfig::default());
    host.update(1);
    let (_, plain) = migration::checkpoint(&host).unwrap();
    host.set_own_guest(true);
    let (binding, marked) = migration::checkpoint(&host).unwrap();
    assert_eq!(plain, marked);
    let restored = migration::restore(&marked, &binding, Box::new(race_session::NullHostTransport)).unwrap();
    assert!(!restored.own_guest());
}

/// An older app drops the new message and keeps everything around it.
#[test]
fn the_new_message_needs_no_version_bump() {
    assert_eq!(PROTO_VERSION, 12);
    let bytes = encode(&ToClient::NotSignedIn { seats: vec![0, 3] });
    assert_eq!(bytes[0], 12, "appended last");
    let too_many = encode(&ToClient::NotSignedIn { seats: vec![1; 9] });
    assert!(decode::<ToClient>(&too_many).is_none());
}

// ─── peers that connect and never ask to play ───────────────────────────────

/// A phone that connects and says nothing. `again`: it comes back each time it
/// is let go, as the same phone.
struct Silent {
    id: Identity,
    link: Option<QuicClient>,
    again: bool,
    /// When it was in, and when that ended.
    up: Option<Instant>,
    held: Vec<Duration>,
    turned_away: usize,
}

impl Silent {
    fn new(again: bool) -> Silent {
        Silent { id: Identity::ephemeral(), link: None, again, up: None, held: Vec::new(), turned_away: 0 }
    }
    fn dial(&mut self, net: &NetConfig, room: &LanRoom) {
        self.link = Some(join_nearby(net, &self.id, room));
    }
    fn poll(&mut self, net: &NetConfig, room: &LanRoom) {
        let mut over = false;
        while let Some(event) = self.link.as_mut().and_then(|l| l.poll()) {
            match event {
                ClientNetEvent::Connected { .. } => self.up = Some(Instant::now()),
                ClientNetEvent::Disconnected { .. } => over = true,
                ClientNetEvent::Failed(_) => { self.turned_away += 1; over = true; }
                _ => {}
            }
        }
        if over {
            self.link = None;
            self.held.extend(self.up.take().map(|at| at.elapsed()));
            if self.again { self.dial(net, room); }
        }
    }
    fn is_in(&self) -> bool {
        self.up.is_some()
    }
}

/// Seven phones that connect, say nothing and keep coming back do not keep out
/// one who is signed in, then or later, and none of them is banned.
#[test]
fn silent_phones_cannot_keep_a_signed_in_player_out() {
    let net = cfg();
    let link = Link(Arc::new(Mutex::new(host_room(&net, &Identity::ephemeral(), "Guests"))));
    link.0.lock().unwrap().set_nearby_guests(true);
    open(&mut link.0.lock().unwrap());
    let room = listed(&link.0.lock().unwrap());
    let mut host = HostAuthority::new(Box::new(link.clone()), HostConfig { bots: 0, auto_start: false, ..HostConfig::default() });
    let mut silent: Vec<Silent> = (0..7).map(|i| Silent::new(i % 2 == 0)).collect();
    for s in &mut silent {
        s.dial(&net, &room);
    }
    let start = Instant::now();
    let mut players: Vec<ClientSession> = Vec::new();
    let mut last_join = start;
    while host.human_count() < 3 {
        let now = start.elapsed().as_millis() as u64;
        host.update(now);
        for s in &mut silent {
            s.poll(&net, &room);
        }
        for p in &mut players {
            p.update(now, Input::default());
            assert!(!p.phase().is_dead(), "{now} ms: a signed-in player was kept out: {:?}", p.phase());
        }
        // The room is full at first; then one signed-in player every few seconds.
        if host.human_count() == players.len() && last_join.elapsed() > Duration::from_secs(5) {
            last_join = Instant::now();
            players.push(ClientSession::new(Box::new(join_nearby(&net, &approved(), &room)), "Signed", 0));
        }
        assert!(start.elapsed() < WAIT, "{} of 3 players seated", host.human_count());
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(silent.iter().all(|s| !s.held.is_empty()), "every silent phone was let go");
    assert!(silent.iter().flat_map(|s| &s.held).all(|h| *h < Duration::from_secs(14)));
    // Not a ban: one of them asks to play, and is seated.
    let one = silent.pop().unwrap().id;
    drop(silent);
    let mut guest = ClientSession::new(Box::new(join_nearby(&net, &one, &room)), "Back", 0);
    while host.human_count() < 4 {
        let now = start.elapsed().as_millis() as u64;
        host.update(now);
        for p in players.iter_mut().chain([&mut guest]) {
            p.update(now, Input::default());
        }
        assert!(!guest.phase().is_dead(), "{:?}", guest.phase());
        assert!(start.elapsed() < WAIT, "the phone that was let go never got back in");
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// The clock on a silent peer runs in every phase, and is not the game's: here
/// the game's stands still once the phase is reached.
#[test]
fn a_silent_phone_is_let_go_in_every_phase() {
    use race_core::RacePhase;
    use race_session::transport::{LoopClock, LoopbackConfig, LoopbackHub, MuxHostTransport};
    use race_session::HostPhase;
    let run = |what: &'static str, there: fn(&HostAuthority) -> bool| {
        let net = cfg();
        let mut quic = host_room(&net, &Identity::ephemeral(), "Guests");
        quic.set_nearby_guests(true);
        open(&mut quic);
        let room = listed(&quic);
        let (clock, time) = LoopClock::manual();
        let hub = LoopbackHub::new(clock, 1);
        let mux = MuxHostTransport::new(hub.host(), Box::new(quic));
        let mut own = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "Host", 0);
        let mut host = HostAuthority::new(Box::new(mux), HostConfig { bots: 3, laps: 1, auto_start: false, ..HostConfig::default() });
        let (mut now, start) = (0, Instant::now());
        let mut silent = Silent::new(false);
        silent.dial(&net, &room);
        let mut step = |host: &mut HostAuthority, silent: &mut Silent, by: u64| {
            now += by;
            time.store(now, std::sync::atomic::Ordering::Relaxed);
            host.update(now);
            own.update(now, Input::default());
            silent.poll(&net, &room);
            now
        };
        while !(silent.is_in() && host.human_count() == 1) {
            step(&mut host, &mut silent, 1);
            assert!(start.elapsed() < WAIT, "{what}: never set up");
            std::thread::sleep(Duration::from_millis(2));
        }
        if what != "lobby" {
            let at = step(&mut host, &mut silent, 1);
            assert!(host.start_race(at), "{what}: the race starts");
        }
        while !there(&host) {
            step(&mut host, &mut silent, 16);
            assert!(silent.is_in(), "{what}: let go too early (a slow machine fails here)");
        }
        while silent.is_in() {
            step(&mut host, &mut silent, 0);
            assert!(start.elapsed() < WAIT, "{what}: a silent phone kept its place");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(there(&host), "{what}: still there");
        assert_eq!(host.human_count(), 1, "{what}");
        assert!(silent.held[0] > Duration::from_secs(8) && silent.held[0] < Duration::from_secs(20), "{what}: {:?}", silent.held);
    };
    std::thread::scope(|s| {
        s.spawn(|| run("lobby", |h| h.phase() == HostPhase::Lobby));
        s.spawn(|| run("countdown", |h| h.world().is_some_and(|w| w.phase == RacePhase::Countdown)));
        s.spawn(|| run("race", |h| h.phase() == HostPhase::Racing && h.world().is_some_and(|w| w.phase == RacePhase::Racing)));
        s.spawn(|| run("results", |h| h.phase() == HostPhase::Results));
    });
}

/// The same at a virtual (Bluetooth) door, for a phone that never says hello.
/// One that does is the game's to seat or keep waiting: the door leaves it be.
#[test]
fn a_virtual_door_lets_go_of_the_silent_and_not_of_those_who_asked() {
    let net = cfg();
    let (radio, links) = decented_net::virtual_link_queue(8);
    let mut host = host_virtual_room(&net, &Identity::ephemeral(), "Guests", links);
    host.set_nearby_guests(true);
    open(&mut host);
    let dial = |host: &mut QuicHost| {
        let (mine, theirs) = decented_net::virtual_pair("guest", "host", 256);
        radio.try_send(theirs).expect("the host takes the link");
        let mut client = join_virtual(&net, &Identity::ephemeral(), mine);
        let peer = seated(host, &mut client);
        (peer, client)
    };
    let (quiet, _held) = dial(&mut host);
    let (asked, mut asking) = dial(&mut host);
    asking.send_reliable(encode(&ToHost::Hello { proto: PROTO_VERSION, name: "Guest".into(), character: 0 }));
    let (start, mut gone) = (Instant::now(), Vec::new());
    while start.elapsed() < Duration::from_secs(16) {
        while let Some(event) = host.poll() {
            if let HostNetEvent::Left { peer } = event {
                gone.push(peer);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(gone, [quiet]);
    assert!(host.is_guest(asked));
}

/// Who is waiting at the door is link state. A room's checkpoint is the same
/// bytes as before the door kept that list.
#[test]
fn a_room_with_a_silent_phone_has_the_same_checkpoint_bytes() {
    let net = cfg();
    let mut quic = host_room(&net, &Identity::ephemeral(), "Guests");
    quic.set_nearby_guests(true);
    open(&mut quic);
    let room = listed(&quic);
    let cfg = || HostConfig { seed: 7, bots: 3, ..HostConfig::default() };
    let mut plain = HostAuthority::new(Box::new(race_session::NullHostTransport), cfg());
    let mut host = HostAuthority::new(Box::new(quic), cfg());
    let mut silent = Silent::new(false);
    silent.dial(&net, &room);
    let start = Instant::now();
    while !silent.is_in() {
        host.update(1);
        silent.poll(&net, &room);
        assert!(start.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(2));
    }
    for t in 1..40 {
        plain.update(t * 16);
        host.update(t * 16);
    }
    let bytes = |h: &HostAuthority| migration::checkpoint(h).unwrap().1;
    assert_eq!(bytes(&host), bytes(&plain));
    // The size and sum this lobby had before guests existed.
    let sum = bytes(&host).iter().fold(0xcbf29ce484222325u64, |a, x| (a ^ *x as u64).wrapping_mul(0x100000001b3));
    assert_eq!((bytes(&host).len(), sum), (235, 0x088f1b902483db92));
}
