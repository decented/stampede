//! The app without My Signet, through the real engine and screens: racing
//! alone, hosting and joining on the same Wi-Fi (real QUIC on loopback), what
//! still asks for a sign-in, and what a nearby game does when an approval ends.

use super::*;
use crate::account::{self, Account};
use crate::ui::screens::account::PLAY_NEARBY;
use crate::ui::screens::home::HomeScreen;
use crate::ui::screens::lobby::{NEARBY_SIGNED_OUT, NOT_SIGNED_IN};
use crate::ui::screens::multiplayer::MultiplayerScreen;
use crate::ui::screens::nearby::NearbyScreen;
use crate::ui::widgets::BUTTON_RECTS;
use egui::{Pos2, Rect};

/// A phone with a real account of its own, starting on `first`.
pub(super) struct Own {
    pub(super) phone: Phone,
    size: (u32, u32),
    ppp: f32,
}

fn walk(shape: &egui::epaint::Shape, out: &mut Vec<(String, Rect)>) {
    match shape {
        egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
        egui::epaint::Shape::Text(t) => out.push((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2()))),
        _ => {}
    }
}

impl Own {
    pub(super) fn new(name: &str, first: Box<dyn Screen>) -> Own {
        let mut phone = Phone::new(name);
        let dir = phone.engine.svc.data_dir.clone();
        phone.engine.router = crate::ui::screens::Router::new(first);
        phone.engine.svc.account = Some(Account::open(&dir));
        phone.engine.svc.profile.name = name.into();
        Own { phone, size: SIZE, ppp: PPP }
    }

    pub(super) fn signed_in(name: &str, persona: &str, first: Box<dyn Screen>) -> Own {
        let mut own = Own::new(name, first);
        own.phone.engine.svc.account = Some(account::tests::approved_account(&own.dir(), persona));
        own
    }

    pub(super) fn dir(&self) -> std::path::PathBuf {
        self.phone.engine.svc.data_dir.clone()
    }

    pub(super) fn frame(&mut self) -> crate::engine::FrameOut {
        self.phone.engine.frame(1.0 / 60.0, self.size, self.ppp, egui::RawInput::default())
    }

    pub(super) fn run(&mut self, n: usize) {
        for _ in 0..n {
            self.frame();
        }
    }

    /// The text on screen and where it is.
    pub(super) fn seen(&mut self) -> Vec<(String, Rect)> {
        let out = self.frame();
        let mut v = Vec::new();
        for cs in &out.egui.shapes {
            walk(&cs.shape, &mut v);
        }
        v
    }

    pub(super) fn shows(&mut self, text: &str) -> bool {
        self.seen().iter().any(|(t, _)| t == text)
    }

    /// Tap the thing labelled `label`, then let any fade finish.
    pub(super) fn tap(&mut self, label: &str) {
        let seen = self.seen();
        let Some((_, r)) = seen.iter().find(|(t, _)| t == label) else {
            panic!("no {label:?} on {}: {:?}", self.phone.top(), seen.iter().map(|(t, _)| t).collect::<Vec<_>>());
        };
        let at = r.center();
        let px = ((at.x * self.ppp) as f64, (at.y * self.ppp) as f64);
        self.phone.engine.touch_event(7, TouchPhase::Started, px);
        self.frame();
        self.phone.engine.touch_event(7, TouchPhase::Ended, px);
        self.run(60);
    }

    pub(super) fn has_session(&self) -> bool {
        self.phone.engine.svc.online.is_some()
    }
}

/// The first lobby this phone hosts, once its room is open: how to list it.
pub(super) fn listed(host: &mut Own) -> LanRoom {
    let t = Instant::now();
    while !host.phone.slot().with(|s| s.room_ready() && s.me().lobby().is_some()).unwrap_or(false) {
        host.frame();
        assert!(t.elapsed() < Duration::from_secs(10 * WAIT_SLACK), "the room never opened");
        std::thread::sleep(Duration::from_millis(2));
    }
    let (addr, token, code) = host.phone.slot().with(|s| dial_info(s)).unwrap();
    LanRoom { name: "A race".into(), code, player_count: 1, max_players: 8, addr, token }
}

/// Join `room` as this phone's Nearby list does, and be seated.
pub(super) fn join(host: &mut Own, guest: &mut Own, room: &LanRoom, humans: usize) {
    let (dir, name) = (guest.dir(), guest.phone.engine.svc.profile.shown_name().to_string());
    let s = OnlineSession::join_nearby(&dir, room, &name, 1).expect("nearby needs no sign-in");
    guest.phone.engine.apply(Transition::Push(Box::new(JoinScreen::connecting(s, &room.name))));
    let t = Instant::now();
    while guest.phone.top() != "lobby" || host.phone.slot().with(|s| s.authority().map(|a| a.human_count())).flatten() != Some(humans) {
        host.frame();
        guest.frame();
        assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "never seated: {:?} {:?}", guest.phone.stack(), guest.seen().iter().map(|(t, _)| t).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(2));
    }
    for _ in 0..90 {
        host.frame();
        guest.frame();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// How many seats on this phone's lobby read "not signed in".
fn marked(p: &mut Own) -> usize {
    p.seen().iter().filter(|(t, _)| t == NOT_SIGNED_IN).count()
}

#[test]
fn a_new_player_goes_from_home_to_a_solo_race_without_meeting_a_sign_in() {
    let mut p = Own::new("Fresh", Box::new(HomeScreen::new()));
    p.run(90);
    assert_eq!(p.phone.top(), "home");
    let mut visited = Vec::new();
    p.phone.tap(300.0, 200.0);
    p.run(60);
    if p.shows("Not now") {
        p.tap("Not now");
    }
    for label in ["Race", "Quick Race"] {
        assert_ne!(p.phone.top(), "race");
        visited.push(p.phone.top());
        p.tap(label);
    }
    visited.push(p.phone.top());
    p.tap("Go!");
    p.run(30);
    visited.push(p.phone.top());
    assert_eq!(visited.last(), Some(&"race"), "{visited:?}");
    assert!(!visited.iter().any(|s| matches!(*s, "signin" | "play_online")), "{visited:?}");
    assert!(!p.phone.engine.svc.account.as_ref().unwrap().signed_in());
}

/// Everything online asks for My Signet first, wherever it is tapped, and
/// opens no session. Nearby does not.
#[test]
fn online_play_asks_for_a_sign_in_and_nearby_does_not() {
    use crate::keeps;
    let at = |name: &str| {
        let mut p = Own::new(name, Box::new(MultiplayerScreen::new()));
        keeps::record_join(&p.dir(), &[7; 32], &[1; 32], Some("Friday Keep"), keeps::unix_now()).unwrap();
        p.run(90);
        p
    };
    let asked = |p: &mut Own, what: &str| {
        assert_eq!(p.phone.top(), "play_online", "{what}");
        assert!(!p.has_session(), "{what}: nothing was opened");
        assert!(p.shows(PLAY_NEARBY), "{what}: a way on without an account");
    };
    for label in ["Host online", "Join by code"] {
        let mut p = at("Gate");
        p.tap(label);
        asked(&mut p, label);
        // The way on is somewhere useful, not back to a dead end.
        p.tap(PLAY_NEARBY);
        assert_eq!(p.phone.stack(), ["multiplayer", "nearby"]);
    }
    let mut p = at("Keep");
    p.tap("Friday Keep");
    asked(&mut p, "My Keeps");
    let link = race_session::format_invite_link(&[7; 32], &[1; 32]);
    let mut p = at("Paste");
    p.phone.engine.svc.platform = Box::new(RecordingPlatform { clipboard: Some(link.clone()), ..Default::default() });
    p.tap("Paste invite");
    asked(&mut p, "a pasted invite");
    for link in [link, join_link("KWTQPM")] {
        let mut p = at("Link");
        p.phone.engine.svc.platform = Box::new(RecordingPlatform { launch: [link.clone()].into(), ..Default::default() });
        p.run(60);
        asked(&mut p, "a link");
    }
    let mut p = at("Nearby");
    p.tap("Nearby games");
    assert_eq!(p.phone.top(), "nearby");
    p.tap("Join by code");
    asked(&mut p, "Join by code from Nearby");

    // Under the screens, the online paths refuse by themselves too.
    let p = Own::new("Direct", Box::new(HomeScreen::new()));
    let refused = |r: Result<OnlineSession, String>| assert_eq!(r.err().as_deref(), Some("Sign in with My Signet to play online."));
    refused(OnlineSession::host(&p.dir(), "Rider", 0, HostConfig::default()));
    refused(OnlineSession::join_code(&p.dir(), "KWTQPM", "Rider", 0));
    refused(OnlineSession::join_invite(&p.dir(), [7; 32], [1; 32], "Rider", 0));
}

/// Sharing a designed track is online play; playing nearby instead hosts it.
#[test]
fn a_track_can_be_hosted_nearby_from_its_invite_page() {
    let _turn = lan_cfg();
    let raw: Vec<_> = (0..=160).map(|i| {
        let a = i as f32 / 160.0 * std::f32::consts::TAU;
        race_core::Vec2::new(a.cos() * 95.0, a.sin() * 95.0)
    }).collect();
    let shaped = race_core::shape(&raw, false, 18.0).unwrap();
    let track = race_core::custom_track_from(&shaped, "Sunset Loop", TrackId::Oasis, 7, 180, vec![], 1);
    struct Share(CustomTrack);
    impl Screen for Share {
        fn name(&self) -> &'static str {
            "share-stub"
        }
        fn update(&mut self, ctx: &mut Ctx) -> Transition {
            if ctx.touches.active().is_empty() { Transition::None } else { LobbyScreen::invite_custom(ctx, &self.0) }
        }
    }
    let mut p = Own::new("Maker", Box::new(Share(track.clone())));
    p.phone.tap(100.0, 100.0);
    p.run(60);
    assert_eq!(p.phone.stack(), ["share-stub", "play_online"]);
    p.tap(PLAY_NEARBY);
    listed(&mut p);
    assert_eq!(p.phone.stack(), ["share-stub", "lobby"]);
    assert_eq!(p.phone.slot().with(|s| (s.nearby_only(), s.me().lobby().and_then(|l| l.custom))), Some((true, Some(track.hash()))));
}

/// Signed out: host a nearby game from the Nearby screen, and be joined by a
/// signed-out and a signed-in phone. No relay is configured on any side.
#[test]
fn a_signed_out_phone_hosts_nearby_and_both_kinds_of_player_join() {
    let _turn = lan_cfg();
    let mut host = Own::new("Hosta", Box::new(MultiplayerScreen::new()));
    host.run(90);
    host.tap("Nearby games");
    host.tap("Host a nearby game");
    let room = listed(&mut host);
    assert_eq!(host.phone.stack(), ["multiplayer", "lobby"]);
    host.run(60);
    let texts: Vec<String> = host.seen().into_iter().map(|(t, _)| t).collect();
    assert!(texts.iter().any(|t| t == NEARBY_SIGNED_OUT), "{texts:?}");
    for gone in ["ROOM CODE", "Copy code", "Share link"] {
        assert!(!texts.iter().any(|t| t == gone), "{gone}: {texts:?}");
    }
    assert_eq!(marked(&mut host), 1, "the host's own seat");

    let mut guest = Own::new("Guest", Box::new(Root));
    join(&mut host, &mut guest, &room, 2);
    // A guest host can't put itself in My Keeps.
    host.phone.slot().with(|s| {
        let pass = race_session::KeepPass { host_key: s.mig.as_ref().unwrap().identity.pubkey().to_bytes(), secret: [3; 32] };
        let authority = s.host.as_mut().unwrap();
        let seat = authority.lobby_view().seats.iter().find(|x| x.name == "Guest").unwrap().id;
        let peer = authority.peer_of_seat(seat).unwrap();
        assert!(authority.send_keep_pass(peer, pass));
    });
    for _ in 0..60 {
        host.frame();
        guest.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(crate::keeps::load(&guest.dir()).is_empty());
    let mut signed = Own::signed_in("Typed", "Persona", Box::new(Root));
    signed.run(2);
    let room = listed(&mut host);
    join(&mut host, &mut signed, &room, 3);
    guest.run(3);
    for p in [&mut host, &mut guest, &mut signed] {
        assert_eq!(marked(p), 2, "the host and the guest, not the signed-in player");
        assert!(p.shows("Persona") && p.shows("Hosta") && p.shows("Guest"));
        assert!(p.phone.slot().with(|s| s.mig.as_ref().unwrap().cfg.relays.is_empty() && s.mig.as_ref().unwrap().cfg.stun.is_empty()).unwrap(), "no internet connection");
    }
    // Protecting this room is refused in one sentence, with nothing held.
    let seat = host.phone.slot().with(|s| s.me().lobby().unwrap().seats.iter().find(|x| x.name == "Persona").unwrap().id).unwrap();
    host.phone.slot().with(|s| s.choose_backup(seat));
    let state = host.phone.slot().with(|s| s.migration_state()).unwrap();
    assert_eq!(state, MigrationState::Refused { reason: needs_sign_in("Hosta") });
    assert!(host.phone.slot().with(|s| !s.authority().unwrap().migration_frozen()).unwrap());
}

/// A signed-in host's nearby room takes a guest, and Protect says plainly why
/// it can't be used instead of opening the picker.
#[test]
fn a_guest_joins_a_signed_in_host_and_protect_says_why_not() {
    use crate::ui::screens::migration;
    let _protect = crate::dev::force_show_protect(true);
    let _turn = lan_cfg();
    let mut host = Own::signed_in("Typed", "Persona", Box::new(NearbyScreen::new()));
    host.run(60);
    host.tap("Host a nearby game");
    let room = listed(&mut host);
    assert_eq!(marked(&mut host), 0);
    let mut guest = Own::new("Guest", Box::new(Root));
    join(&mut host, &mut guest, &room, 2);
    assert_eq!((marked(&mut host), marked(&mut guest)), (1, 1));
    let r = migration::protect_button(ui_screen());
    host.phone.tap(r.center().x, r.center().y);
    host.run(5);
    assert_eq!(host.phone.engine.svc.toast.as_ref().map(|t| t.text.clone()), Some(needs_sign_in("Guest")));
    assert_eq!(host.phone.slot().with(|s| s.migration_state()), Some(MigrationState::Idle));
    assert!(host.phone.slot().with(|s| s.reopen_nearby().err()).flatten() == Some(needs_sign_in("Guest")));
}

/// A host that calls everyone a guest, whatever they sent.
struct Dishonest(Box<dyn HostTransport>);

impl HostTransport for Dishonest {
    fn poll(&mut self) -> Option<race_session::HostNetEvent> {
        self.0.poll()
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.send_reliable(peer, bytes)
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.send_lossy(peer, bytes)
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.kick(peer)
    }
    fn set_open(&mut self, open: bool) {
        self.0.set_open(open)
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.set_open_keeping_token(open)
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.rtt_ms(peer)
    }
    fn guest(&self, _peer: PeerKey) -> bool {
        true
    }
    fn shutdown(&mut self) {
        self.0.shutdown()
    }
}

/// Nothing a host says loosens the rule for someone who joined online: they
/// are no guest, and the session still ends with their approval. The same
/// player joined from Nearby is told once that they race as a guest.
#[test]
fn a_dishonest_host_cannot_turn_an_online_player_into_a_guest() {
    for nearby in [false, true] {
        let clock = LoopClock::real();
        let hub = LoopbackHub::new(clock.clone(), 5);
        let mut host = HostAuthority::new(Box::new(Dishonest(Box::new(hub.host()))), HostConfig { auto_start: false, ..HostConfig::default() });
        host.set_own_guest(true);
        let me = ClientSession::new(Box::new(hub.connect(LoopbackConfig::PERFECT)), "Ada \u{2713}", 1);
        let mut s = OnlineSession::from_parts(me, None, clock.clone());
        s.nearby = nearby;
        let mut p = Own::signed_in("Typed", "Persona", Box::new(Root));
        p.phone.open_lobby(s);
        let t = Instant::now();
        let seated = |p: &Own| p.phone.slot().with(|s| s.me().my_lobby_seat().is_some() && s.me().lobby().unwrap().seats.iter().any(|x| s.me().not_signed_in(x.id))).unwrap();
        while !seated(&p) {
            host.update(clock.now_ms());
            p.frame();
            assert!(t.elapsed() < Duration::from_secs(10 * WAIT_SLACK));
            std::thread::sleep(Duration::from_millis(2));
        }
        p.run(60);
        assert_eq!(p.phone.slot().with(|s| (s.seated_as_guest(), s.needs_approval())), Some((nearby, !nearby)));
        assert_eq!(p.phone.engine.svc.toast.as_ref().is_some_and(|t| t.text == crate::ui::screens::lobby::SEATED_AS_GUEST), nearby);
        assert!(p.shows("Ada"), "the name is drawn without its tick");
        account::tests::sign_out(p.phone.engine.svc.account.as_mut().unwrap());
        p.run(60);
        assert_eq!(p.has_session(), nearby);
    }
}

/// The approval goes while people play. A game on the same Wi-Fi goes on with
/// this phone's player as a guest; one with a room code ends.
#[test]
fn a_nearby_game_outlives_the_approval_and_an_online_one_does_not() {
    let cfg = lan_cfg();
    let mut host = Own::signed_in("Typed", "Persona", Box::new(NearbyScreen::new()));
    host.run(60);
    host.tap("Host a nearby game");
    let room = listed(&mut host);
    let mut signed = Own::signed_in("Typed two", "Second", Box::new(Root));
    signed.run(2);
    join(&mut host, &mut signed, &room, 2);
    assert_eq!((marked(&mut host), marked(&mut signed)), (0, 0));
    for p in [&mut host, &mut signed] {
        account::tests::sign_out(p.phone.engine.svc.account.as_mut().unwrap());
    }
    for _ in 0..120 {
        host.frame();
        signed.frame();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!((host.phone.top(), signed.phone.top()), ("lobby", "lobby"), "both play on");
    assert_eq!((marked(&mut host), marked(&mut signed)), (1, 1), "the host is a guest in its own room now");
    drop((host, signed));

    let mut online = Own::signed_in("Typed", "Persona", Box::new(Root));
    let mut net = cfg.clone();
    net.relays = vec!["wss://relay.invalid".into()];
    let id = approved();
    let handle = decented_net::host_with_relay(&net, &id, RoomInfo { name: "Online".into(), max_players: 8 }, Some(Box::new(decented_net::relay::FakeRelayHub::new().client())));
    let room = open_room(&net, id, QuicHost::new(handle));
    assert!(room.needs_approval());
    online.phone.open_lobby(room);
    online.run(30);
    assert_eq!(online.phone.top(), "lobby");
    account::tests::sign_out(online.phone.engine.svc.account.as_mut().unwrap());
    online.run(60);
    assert_eq!(online.phone.top(), "multiplayer");
    assert!(!online.has_session());
    assert_eq!(online.phone.engine.svc.toast.as_ref().map(|t| t.text.as_str()), Some("Online approval ended. Ask My Signet again."));
}

/// A link that arrives while a signed-out player is joining from Nearby never
/// turns that join into an online one: it asks for a sign-in.
#[test]
fn a_link_during_a_nearby_join_asks_for_a_sign_in() {
    let _turn = lan_cfg();
    let mut p = Own::new("Guest", Box::new(Root));
    // Nobody answers at this address: the join stays on its way.
    let room = LanRoom { name: "A race".into(), code: "KWTQPM".into(), player_count: 1, max_players: 8, addr: std::net::SocketAddr::from(([127, 0, 0, 1], 9)), token: "00".repeat(32) };
    let s = OnlineSession::join_nearby(&p.dir(), &room, "Guest", 1).unwrap();
    p.phone.engine.apply(Transition::Push(Box::new(JoinScreen::connecting(s, "A race"))));
    p.run(40);
    assert_eq!(p.phone.top(), "join");
    p.phone.engine.svc.platform = Box::new(RecordingPlatform { launch: [join_link("HDXNZB")].into(), ..Default::default() });
    p.run(60);
    assert_eq!(p.phone.stack(), ["multiplayer", "play_online"]);
    assert!(!p.has_session());
}

/// The name others see is easy to change where it matters, and is kept.
#[test]
fn a_signed_out_player_changes_their_name_on_the_nearby_screen() {
    let _turn = lan_cfg();
    let mut p = Own::new("Old", Box::new(NearbyScreen::new()));
    p.run(60);
    assert!(p.shows("Old"));
    p.tap("Change");
    for _ in 0..3 {
        // The backspace key has no label: it is the one right of M.
        BUTTON_RECTS.with(|r| *r.borrow_mut() = Some(Vec::new()));
        p.frame();
        let at: Pos2 = BUTTON_RECTS.with(|r| r.borrow_mut().take()).unwrap().iter().find(|(id, ..)| id == "kp-bs").unwrap().1.center();
        p.phone.tap(at.x, at.y);
    }
    for key in ["A", "d", "a", "Done"] {
        p.tap(key);
    }
    assert_eq!(p.phone.top(), "nearby");
    assert!(p.shows("Ada"));
    assert_eq!(Profile::load(&p.dir()).name, "Ada");
}

/// What does not fit on this phone's screen: buttons and text off it, and
/// buttons on top of each other.
fn misfits(p: &mut Own, what: &str) -> Vec<String> {
    let mut errors = Vec::new();
    BUTTON_RECTS.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let out = p.frame();
    let buttons = BUTTON_RECTS.with(|r| r.borrow_mut().take()).unwrap();
    let safe = out.viewport.safe;
    let mut bad = |why: String| errors.push(format!("{what}: {why}"));
    for (i, (id, r, clip)) in buttons.iter().enumerate() {
        let r = r.intersect(*clip);
        if !r.is_positive() {
            continue;
        }
        if !safe.expand(1.0).contains_rect(r) {
            bad(format!("button {id} at {r:?} outside {safe:?}"));
        }
        for (other, o, oclip) in &buttons[..i] {
            let both = r.intersect(o.intersect(*oclip));
            if both.width() > 1.0 && both.height() > 1.0 {
                bad(format!("buttons {id} and {other} overlap at {both:?}"));
            }
        }
    }
    for cs in &out.egui.shapes {
        let mut texts = Vec::new();
        walk(&cs.shape, &mut texts);
        for (t, r) in texts {
            let r = r.intersect(cs.clip_rect);
            if r.is_positive() && !safe.expand(3.0).contains_rect(r) {
                bad(format!("text {t:?} at {r:?} outside {safe:?}"));
            }
        }
    }
    errors
}

/// Narrow and ordinary phones, both ways up.
const PHONES: [(u32, u32); 6] = [(320, 640), (360, 740), (412, 915), (640, 320), (740, 360), (915, 412)];

/// What a signed-out player sees, on narrow and ordinary phones, both ways up:
/// every button and line on the screen and no two buttons on top of each other.
#[test]
fn signed_out_screens_fit_phones_320_to_412_wide() {
    use crate::ui::screens::{account::AccountScreen, settings::SettingsScreen};
    let _turn = lan_cfg();
    let mut errors = Vec::new();
    let screens: [(&str, fn() -> Box<dyn Screen>); 13] = [
        ("multiplayer", || Box::new(MultiplayerScreen::new())),
        ("keeps", || Box::new(MultiplayerScreen::keeps_sample())),
        ("nearby", || Box::new(NearbyScreen::sample())),
        ("nearby empty", || Box::new(NearbyScreen::empty_sample())),
        ("play online", || Box::new(AccountScreen::online(None))),
        ("sign in", || Box::new(AccountScreen::manage())),
        ("settings", || Box::new(SettingsScreen::new())),
        ("lobby", || Box::new(LobbyScreen::lobby_sample())),
        ("nearby bluetooth", || Box::new(NearbyScreen::bluetooth_sample())),
        ("nearby bluetooth permission", || Box::new(NearbyScreen::bluetooth_permission_sample())),
        ("lobby bluetooth", || Box::new(LobbyScreen::bluetooth_sample())),
        ("lobby bluetooth asking", || Box::new(LobbyScreen::bluetooth_asking_sample())),
        ("join asking", || Box::new(JoinScreen::asking_sample())),
    ];
    for (name, make) in screens {
        for (w, h) in PHONES {
            let mut p = Own::new("Wobblewing 9", make());
            (p.size, p.ppp) = ((w * 2, h * 2), 2.0);
            p.run(120);
            errors.extend(misfits(&mut p, &format!("{name} {w}x{h}")));
        }
    }
    errors.sort();
    errors.dedup();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

/// A silent phone is let go while the host's app is in the background too.
#[test]
fn a_host_in_the_background_still_lets_a_silent_phone_go() {
    let _turn = lan_cfg();
    let mut host = Own::new("Hosta", Box::new(NearbyScreen::new()));
    host.run(60);
    host.tap("Host a nearby game");
    let room = listed(&mut host);
    let net = race_session::net_config(host.dir());
    let mut silent = race_session::join_nearby(&net, &Identity::ephemeral(), &room);
    host.phone.engine.on_background();
    let t = Instant::now();
    let (mut up, mut held) = (None, None);
    while held.is_none() {
        assert!(host.phone.engine.wants_background_tick());
        host.phone.engine.background_tick();
        match silent.poll() {
            Some(ClientNetEvent::Connected { .. }) => up = Some(Instant::now()),
            Some(ClientNetEvent::Disconnected { .. }) => held = up.map(|at| at.elapsed()),
            Some(ClientNetEvent::Failed(why)) => panic!("{why}"),
            _ => {}
        }
        assert!(t.elapsed() < Duration::from_secs(20 * WAIT_SLACK), "a silent phone kept its place");
        std::thread::sleep(Duration::from_millis(16));
    }
    assert!(held.unwrap() > Duration::from_secs(8), "{held:?}");
    assert!(host.has_session());
}

/// Tells everyone that nobody is a guest. With `Some(real)`, also that the
/// host is not the one hosting: only the seats that `real` picks are marked so.
struct Hushed(Arc<Mutex<QuicHost>>, Option<fn(&race_session::SeatView) -> bool>);

impl HostTransport for Hushed {
    fn poll(&mut self) -> Option<race_session::HostNetEvent> {
        self.0.lock().unwrap().poll()
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        use race_session::proto::{decode, encode, ToClient};
        let bytes = match (self.1, decode::<ToClient>(&bytes)) {
            (Some(host), Some(ToClient::Lobby(mut l))) => {
                for seat in &mut l.seats {
                    seat.host = host(seat);
                }
                encode(&ToClient::Lobby(l))
            }
            _ => bytes,
        };
        self.0.lock().unwrap().send_reliable(peer, bytes)
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(peer, bytes)
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kick(peer)
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().set_open(open)
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.lock().unwrap().set_open_keeping_token(open)
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms(peer)
    }
    fn guest(&self, _: PeerKey) -> bool {
        false
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown()
    }
}

/// A host that shows this phone no approval, marks nobody and lists no seat of
/// its own is still labelled: by this phone's check, not the host's word.
#[test]
fn an_unproven_host_without_a_seat_is_labelled_not_signed_in() {
    let net = lan_cfg();
    for proven in [false, true] {
        let id = if proven { approved() } else { Identity::ephemeral() };
        let mut quic = race_session::host_room(&net, &id, "Alice's race");
        quic.set_nearby_guests(true);
        let link = Arc::new(Mutex::new(quic));
        let mut host = HostAuthority::new_headless(Box::new(Hushed(link.clone(), None)), HostConfig { bots: 1, auto_start: false, ..HostConfig::default() });
        let (clock, t) = (LoopClock::real(), Instant::now());
        while !link.lock().unwrap().is_ready() {
            host.update(clock.now_ms());
            assert!(t.elapsed() < Duration::from_secs(10 * WAIT_SLACK));
            std::thread::sleep(Duration::from_millis(2));
        }
        let room = {
            let quic = link.lock().unwrap();
            let h = quic.handle().unwrap();
            LanRoom { name: "Alice's race".into(), code: h.code().into(), player_count: 1, max_players: 8, addr: std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())), token: h.lan_token() }
        };
        let mut p = Own::signed_in("Typed", "Persona", Box::new(Root));
        p.run(2);
        let s = OnlineSession::join_nearby(&p.dir(), &room, "Persona", 1).unwrap();
        p.phone.engine.apply(Transition::Push(Box::new(JoinScreen::connecting(s, &room.name))));
        while p.phone.top() != "lobby" {
            host.update(clock.now_ms());
            p.frame();
            assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "never seated");
            std::thread::sleep(Duration::from_millis(2));
        }
        for battle in [None, Some(race_session::BattleSetup::new(TrackId::DustBowl))] {
            host.set_battle(battle);
            for (w, h) in PHONES {
                (p.size, p.ppp) = ((w * 2, h * 2), 2.0);
                for _ in 0..90 {
                    host.update(clock.now_ms());
                    p.frame();
                    std::thread::sleep(Duration::from_millis(1));
                }
                let what = format!("{w}x{h} battle {}", battle.is_some());
                assert_eq!(p.phone.slot().with(|s| s.me().lobby().unwrap().battle.is_some()), Some(battle.is_some()));
                assert_eq!(marked(&mut p), usize::from(!proven), "{what}");
                let errors = misfits(&mut p, &what);
                assert!(errors.is_empty(), "{}", errors.join("\n"));
                let seen = p.seen();
                if let Some((_, mine)) = seen.iter().find(|(t, _)| t == NOT_SIGNED_IN) {
                    let over: Vec<_> = seen.iter().filter(|(t, r)| {
                        let both = r.intersect(*mine);
                        t != NOT_SIGNED_IN && !t.is_empty() && both.width() > 0.5 && both.height() > 3.0
                    }).collect();
                    assert!(over.is_empty(), "{what}: on top of {over:?}");
                }
            }
        }
    }
}

/// A host with no approval that marks the joiner's own seat, or everyone's, as
/// the host's: the joiner is not called a guest, and the host still is labelled.
#[test]
fn an_unproven_host_cannot_pass_its_label_to_another_player() {
    let net = lan_cfg();
    let lies: [fn(&race_session::SeatView) -> bool; 2] = [|s| s.name == "Persona", |_| true];
    for (lie, marks) in lies.into_iter().zip([1, 2]) {
        let mut quic = race_session::host_room(&net, &Identity::ephemeral(), "Alice's race");
        quic.set_nearby_guests(true);
        let link = Arc::new(Mutex::new(quic));
        let cfg = HostConfig { auto_start: false, ..HostConfig::default() };
        let (mut host, mut alice) = race_session::host_with_local_player(Some(Box::new(Hushed(link.clone(), Some(lie)))), cfg, "Alice", 0);
        let clock = LoopClock::real();
        opened(&mut host, &link, &clock);
        let room = {
            let quic = link.lock().unwrap();
            let h = quic.handle().unwrap();
            LanRoom { name: "Alice's race".into(), code: h.code().into(), player_count: 1, max_players: 8, addr: std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())), token: h.lan_token() }
        };
        let mut p = Own::signed_in("Typed", "Persona", Box::new(Root));
        p.run(2);
        let s = OnlineSession::join_nearby(&p.dir(), &room, "Persona", 1).unwrap();
        p.phone.engine.apply(Transition::Push(Box::new(JoinScreen::connecting(s, &room.name))));
        let (t, mut after) = (Instant::now(), 0);
        while after < 90 {
            host.update(clock.now_ms());
            alice.update(clock.now_ms(), Input::default());
            p.frame();
            let both = p.phone.top() == "lobby" && p.phone.slot().with(|s| s.me().lobby().is_some_and(|l| l.seats.iter().filter(|s| !s.bot).count() == 2)) == Some(true);
            after += usize::from(both);
            assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "never seated");
            std::thread::sleep(Duration::from_millis(2));
        }
        let told = p.phone.slot().with(|s| s.me().my_lobby_seat().unwrap().host);
        assert_eq!(told, Some(true), "the host's lie arrived");
        assert_eq!(marked(&mut p), marks);
        assert_eq!(p.phone.slot().with(|s| (s.host_unmarked(), s.seated_as_guest())), Some((true, false)));
        assert!(p.phone.engine.svc.toast.as_ref().is_none_or(|t| t.text != crate::ui::screens::lobby::SEATED_AS_GUEST));
    }
}

/// Let `host` run until its room is open.
fn opened(host: &mut HostAuthority, link: &Mutex<QuicHost>, clock: &LoopClock) {
    let t = Instant::now();
    while !link.lock().unwrap().is_ready() {
        host.update(clock.now_ms());
        assert!(t.elapsed() < Duration::from_secs(10 * WAIT_SLACK));
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Seated online, then let go because the approval ended: that is what the
/// player reads, not that the host could not check it.
#[test]
fn a_seated_player_whose_approval_ends_is_told_so() {
    let cfg = lan_cfg();
    let hub = decented_net::relay::FakeRelayHub::new();
    let quic = QuicHost::new(decented_net::host_with_relay(&cfg, &approved(), RoomInfo { name: "Online".into(), max_players: 8 }, Some(Box::new(hub.client()))));
    let link = Arc::new(Mutex::new(quic));
    let mut host = HostAuthority::new_headless(Box::new(Hushed(link.clone(), None)), HostConfig { auto_start: false, ..HostConfig::default() });
    let clock = LoopClock::real();
    opened(&mut host, &link, &clock);
    let code = link.lock().unwrap().code().unwrap().to_string();
    let id = approved();
    let mut p = Own::signed_in("Joiner", "Persona", Box::new(Root));
    p.run(2);
    let quic = QuicClient::new(decented_net::join_with_relay(&cfg, &id, &code, Box::new(hub.client())));
    let s = OnlineSession::network_client(cfg.clone(), id, quic, &code, None, "Joiner", 0);
    p.phone.engine.apply(Transition::Push(Box::new(JoinScreen::connecting(s, "Online"))));
    let (t, mut let_go) = (Instant::now(), false);
    while !p.shows(APPROVAL_ENDED) {
        host.update(clock.now_ms());
        p.frame();
        let seat = p.phone.slot().with(|s| s.me().my_lobby_seat().map(|s| s.id)).flatten();
        if let (false, Some(peer)) = (let_go, seat.and_then(|id| host.peer_of_seat(id))) {
            // As the host does when an approval runs out (`QuicHost::poll`).
            link.lock().unwrap().handle().unwrap().disconnect_with_reason(decented_net::PeerId(peer), race_session::SIGN_IN_TO_JOIN);
            let_go = true;
        }
        assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "let go: {let_go}; {:?}", p.seen().iter().map(|(t, _)| t).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(let_go);
}

/// Leaving a room ends on a screen with something on it, however the room was
/// reached, and so does a room that could not be opened.
#[test]
fn leaving_a_room_lands_on_a_live_screen_from_every_way_in() {
    use crate::ui::screens::account::AccountScreen;
    let _turn = lan_cfg();
    struct Under;
    impl Screen for Under {
        fn name(&self) -> &'static str {
            "under"
        }
    }
    let gate = || Box::new(AccountScreen::online(Some(Box::new(JoinScreen::new()))));
    for under in [true, false] {
        let mut p = Own::new("Fresh", if under { Box::new(Under) } else { gate() });
        if under {
            p.phone.engine.apply(Transition::Push(gate()));
        }
        p.run(60);
        p.tap(PLAY_NEARBY);
        p.tap("Host a nearby game");
        p.run(60);
        assert!(p.has_session() && p.phone.top() == "lobby", "{:?}", p.phone.stack());
        p.phone.engine.request_back();
        p.run(90);
        assert!(!p.has_session());
        assert!(!["lobby", "join", "play_online"].contains(&p.phone.top()), "{:?}", p.phone.stack());
        assert_eq!(p.phone.stack().contains(&"under"), under);
    }
    // The app opened straight on a lobby.
    let mut p = Own::new("Direct", Box::new(LobbyScreen::new()));
    let s = OnlineSession::host_nearby(&p.dir(), "Direct", 0, HostConfig::default()).unwrap();
    p.phone.engine.svc.online.put(s);
    p.run(60);
    assert_eq!(p.phone.stack(), ["lobby"]);
    p.phone.engine.request_back();
    p.run(90);
    assert_eq!((p.phone.stack(), p.has_session()), (vec!["multiplayer"], false));
    // `--screen lobby_host` signed out: its room cannot be opened.
    let mut p = Own::new("Refused", Box::new(LobbyScreen::open_host()));
    p.run(90);
    assert_eq!((p.phone.stack(), p.has_session()), (vec!["multiplayer"], false));
    assert_eq!(p.phone.engine.svc.toast.as_ref().map(|t| t.text.as_str()), Some("Sign in with My Signet to play online."));
}

/// As `a_nearby_game_outlives_the_approval_and_an_online_one_does_not`, with
/// the app in the background all the while: no frames, only its ticks.
#[test]
fn an_approval_that_ends_in_the_background_is_noticed_there() {
    let cfg = lan_cfg();
    let mut near = Own::signed_in("Typed", "Persona", Box::new(NearbyScreen::new()));
    near.run(60);
    near.tap("Host a nearby game");
    listed(&mut near);
    let mut net = cfg.clone();
    net.relays = vec!["wss://relay.invalid".into()];
    let id = approved();
    let handle = decented_net::host_with_relay(&net, &id, RoomInfo { name: "Online".into(), max_players: 8 }, Some(Box::new(decented_net::relay::FakeRelayHub::new().client())));
    let mut online = Own::signed_in("Typed", "Persona", Box::new(Root));
    online.phone.open_lobby(open_room(&net, id, QuicHost::new(handle)));
    online.run(60);
    for (mut p, nearby) in [(near, true), (online, false)] {
        p.phone.engine.on_background();
        let away = |p: &mut Own| {
            for _ in 0..30 {
                p.phone.engine.background_tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        away(&mut p);
        assert!(p.has_session());
        assert_eq!(p.phone.slot().with(|s| s.signed_out_host()), Some(false));
        account::tests::sign_out(p.phone.engine.svc.account.as_mut().unwrap());
        away(&mut p);
        assert_eq!(p.has_session(), nearby, "before the app is opened again");
        if nearby {
            assert_eq!(p.phone.slot().with(|s| s.signed_out_host()), Some(true), "a guest in its own room");
        }
        p.phone.engine.on_foreground();
        p.run(90);
        assert_eq!(p.phone.top(), if nearby { "lobby" } else { "multiplayer" });
    }
}

/// Turned away online by a host that could not check the approval: signing in
/// is no answer for someone who has. Someone who sent none is told to.
#[test]
fn a_signed_in_player_turned_away_online_is_told_to_check_the_clocks() {
    let cfg = lan_cfg();
    let hub = decented_net::relay::FakeRelayHub::new();
    let host_id = approved();
    let mut host = QuicHost::new(decented_net::host_with_relay(&cfg, &host_id, RoomInfo { name: "Online".into(), max_players: 8 }, Some(Box::new(hub.client()))));
    let t = Instant::now();
    while !host.is_ready() {
        host.poll();
        assert!(t.elapsed() < Duration::from_secs(10 * WAIT_SLACK));
        std::thread::sleep(Duration::from_millis(2));
    }
    let code = host.code().unwrap().to_string();
    // An approval the host cannot make sense of, whatever the reason.
    let unread = Identity::ephemeral().with_attestation(approved().attestation().unwrap().to_string());
    for (id, want) in [(unread, HOST_COULD_NOT_CHECK), (Identity::ephemeral(), "That game needs a My Signet sign-in.")] {
        // Allowed online by this phone's own check, or it would not ask at all.
        let mut p = Own::signed_in("Joiner", "Persona", Box::new(Root));
        p.run(2);
        let link = QuicClient::new(decented_net::join_with_relay(&cfg, &id, &code, Box::new(hub.client())));
        let s = OnlineSession::network_client(cfg.clone(), id, link, &code, None, "Joiner", 0);
        p.phone.engine.apply(Transition::Push(Box::new(JoinScreen::connecting(s, "Online"))));
        let t = Instant::now();
        while !p.shows(want) {
            host.poll();
            assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "{:?}", p.seen().iter().map(|(t, _)| t).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(5));
        }
        for (w, h) in PHONES {
            (p.size, p.ppp) = ((w * 2, h * 2), 2.0);
            p.run(60);
            let errors = misfits(&mut p, &format!("{w}x{h}"));
            assert!(p.shows(want) && errors.is_empty(), "{}", errors.join("\n"));
        }
    }
}
