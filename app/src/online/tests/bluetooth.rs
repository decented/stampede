//! Bluetooth play through the real engine and screens, on the in-memory radio
//! (`platform::ble_fake`): finding a game, the host's yes or no, what the phone
//! is asked for and when, and that every way out closes the room.

use super::nearby::{join, listed, Own};
use super::*;
use crate::platform::ble::{Ble, BleAdvert, BleSeen, BleState, HostLinks, LinkChannels};
use crate::platform::ble_fake::{FakeAir, FakeBle};
use crate::ui::screens::bluetooth::ASK_H;
use crate::ui::screens::join::ASKED_HOST;
use crate::ui::screens::multiplayer::MultiplayerScreen;
use crate::ui::screens::nearby::NearbyScreen;
use race_session::BluetoothStatus;

/// A fake radio that writes down what it is asked to do, and can fail to.
struct Radio {
    fake: FakeBle,
    calls: Mutex<Vec<&'static str>>,
    broken: Mutex<Option<&'static str>>,
}

impl Radio {
    fn new(air: &Arc<FakeAir>) -> Arc<Radio> {
        Arc::new(Radio { fake: FakeBle::new(air.clone()), calls: Mutex::default(), broken: Mutex::default() })
    }

    fn calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }

    fn call(&self, what: &'static str) -> Result<(), String> {
        self.calls.lock().unwrap().push(what);
        self.broken.lock().unwrap().filter(|b| *b == what).map_or(Ok(()), |b| Err(format!("{b} failed.")))
    }
}

impl Ble for Radio {
    fn state(&self) -> BleState {
        self.fake.state()
    }
    fn request_permission(&self) {
        let _ = self.call("permission");
        self.fake.request_permission();
    }
    fn request_enable(&self) {
        let _ = self.call("enable");
        self.fake.request_enable();
    }
    fn open_settings(&self) {
        let _ = self.call("settings");
    }
    fn start_advertising(&self, ad: BleAdvert) -> Result<HostLinks, String> {
        self.call("advertise")?;
        self.fake.start_advertising(ad)
    }
    fn stop_advertising(&self) {
        let _ = self.call("stop advertising");
        self.fake.stop_advertising();
    }
    fn advertising_ended(&self) -> bool {
        self.fake.advertising_ended()
    }
    fn start_scan(&self) -> Result<(), String> {
        self.call("scan")?;
        self.fake.start_scan()
    }
    fn stop_scan(&self) {
        let _ = self.call("stop scan");
        self.fake.stop_scan();
    }
    fn seen(&self) -> Vec<BleSeen> {
        self.fake.seen()
    }
    fn connect(&self, device_id: &str) -> Result<LinkChannels, String> {
        self.call("connect")?;
        self.fake.connect(device_id)
    }
}

fn phone(mut own: Own, air: &Arc<FakeAir>) -> (Own, Arc<Radio>) {
    let radio = Radio::new(air);
    own.phone.engine.svc.radio = radio.clone();
    (own, radio)
}

/// Rooms on the air, as a phone that only listens hears them.
fn on_air(air: &Arc<FakeAir>) -> usize {
    let ear = FakeBle::new(air.clone());
    ear.start_scan().unwrap();
    ear.seen().len()
}

fn until(phones: &mut [&mut Own], what: &str, mut done: impl FnMut(&mut [&mut Own]) -> bool) {
    let t = Instant::now();
    while !done(phones) {
        for p in phones.iter_mut() {
            p.frame();
        }
        assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "never: {what} ({:?})", phones.iter().map(|p| p.phone.stack()).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn frames(phones: &mut [&mut Own], n: usize) {
    for _ in 0..n {
        for p in phones.iter_mut() {
            p.frame();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn waiting(p: &Own) -> usize {
    p.phone.slot().with(|s| s.pending_joiners().len()).unwrap_or(0)
}

fn humans(p: &Own) -> usize {
    p.phone.slot().with(|s| s.authority().map_or(0, |a| a.human_count())).unwrap_or(0)
}

fn door_on(p: &Own) -> bool {
    p.phone.slot().with(|s| matches!(s.bluetooth(), BluetoothStatus::On { .. })).unwrap_or(false)
}

/// A phone hosting a nearby race with Bluetooth on, through its screens.
fn hosting(own: Own, air: &Arc<FakeAir>) -> (Own, Arc<Radio>) {
    let (mut host, radio) = phone(own, air);
    host.phone.engine.svc.profile.bluetooth_host = true;
    host.run(90);
    host.tap("Host a nearby game");
    until(&mut [&mut host], "the door opens", |p| door_on(p[0]));
    (host, radio)
}

fn host_on_nearby(name: &str) -> Own {
    Own::new(name, Box::new(NearbyScreen::new()))
}

/// From Nearby, ask to join the only Bluetooth game in range.
fn ask(host: &mut Own, guest: &mut Own) {
    guest.run(60);
    if !guest.phone.engine.svc.profile.bluetooth_look {
        guest.tap("Look");
    }
    until(&mut [host, guest], "the game is listed", |p| p[1].shows("Ask"));
    guest.tap("Ask");
    until(&mut [host, guest], "the host is asked", |p| waiting(p[0]) == 1 && p[1].shows(ASKED_HOST));
}

#[test]
fn a_guest_finds_a_bluetooth_game_asks_and_the_host_says_yes_no_and_goodbye() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut host, _) = phone(Own::new("Hosta", Box::new(MultiplayerScreen::new())), &air);
    host.run(90);
    assert!(host.shows("Host or find games on the same Wi-Fi or over Bluetooth. No code and no sign-in."));
    host.tap("Nearby games");
    host.tap("Host a nearby game");
    listed(&mut host);
    host.run(30);
    assert_eq!(on_air(&air), 0, "off until the host turns it on");
    host.tap("Turn on");
    until(&mut [&mut host], "on the air", |p| door_on(p[0]));
    assert_eq!(on_air(&air), 1);

    let (mut guest, radio) = phone(Own::new("Guest", Box::new(MultiplayerScreen::new())), &air);
    guest.run(90);
    guest.tap("Nearby games");
    ask(&mut host, &mut guest);
    let calls = radio.calls();
    assert!(calls.contains(&"stop scan") && calls.last() == Some(&"connect") || calls.last() == Some(&"stop scan"), "{calls:?}");
    let label = host.phone.slot().with(|s| match s.bluetooth() { BluetoothStatus::On { room } => room, _ => String::new() }).unwrap();
    let texts: Vec<String> = guest.seen().into_iter().map(|(t, _)| t).collect();
    assert!(texts.iter().any(|t| t.contains(&format!("Bluetooth game {label}"))), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("Hosta")), "the host's name is not told before a yes: {texts:?}");
    frames(&mut [&mut host, &mut guest], 60);
    assert!(host.shows("Guest wants to join") && host.shows("by Bluetooth, not signed in"));
    host.tap("Decline");
    until(&mut [&mut host, &mut guest], "the guest is told no", |p| p[1].shows("The host said no this time. You can ask again."));
    assert!(!guest.has_session());
    guest.phone.engine.request_back();
    guest.run(60);
    assert_eq!(guest.phone.stack(), ["multiplayer"]);

    // No ban: the same phone asks again and is let in.
    guest.tap("Nearby games");
    ask(&mut host, &mut guest);
    frames(&mut [&mut host, &mut guest], 60);
    host.tap("Accept");
    until(&mut [&mut host, &mut guest], "seated", |p| humans(p[0]) == 2 && p[1].phone.top() == "lobby");
    frames(&mut [&mut host, &mut guest], 60);
    assert!(guest.shows("Hosta") && host.shows("Guest"));
    assert_eq!(guest.phone.stack(), ["multiplayer", "lobby"]);
    assert_eq!(host.phone.slot().with(|s| s.bluetooth_players()), Some(1));
    assert!(guest.phone.slot().with(|s| !s.needs_approval()).unwrap());

    // The host leaves: the room and its door close, and both land on a live screen.
    host.phone.engine.request_back();
    host.run(60);
    assert_eq!((host.phone.stack(), host.has_session()), (vec!["multiplayer"], false));
    assert_eq!(on_air(&air), 0);
    until(&mut [&mut guest], "the guest is told", |p| !p[0].has_session() || p[0].phone.slot().with(|s| s.dead_reason().is_some()).unwrap());
    guest.phone.engine.request_back();
    guest.run(60);
    assert_eq!((guest.phone.stack(), guest.has_session()), (vec!["multiplayer"], false));
}

/// The router can only pop to a screen that is there: with Nearby, the lobby or
/// the join screen first, leaving still closes the room and shows a live screen.
#[test]
fn every_way_out_closes_the_room_and_lands_on_a_live_screen() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let check = |p: &mut Own, how: &str| {
        p.run(90);
        assert!(!p.has_session(), "{how}: still in a room, {:?}", p.phone.stack());
        assert!(!matches!(p.phone.top(), "lobby" | "join" | "race"), "{how}: on {:?}", p.phone.stack());
    };
    // Hosting from a Nearby that is the first screen; Back.
    let (mut host, radio) = hosting(host_on_nearby("Hosta"), &air);
    // ...joined from a Nearby that is the first screen; the guest leaves by Back.
    let (mut guest, _) = phone(host_on_nearby("Guest"), &air);
    ask(&mut host, &mut guest);
    guest.phone.engine.request_back();
    check(&mut guest, "giving up while waiting");
    until(&mut [&mut host], "nobody waits", |p| waiting(p[0]) == 0);
    guest.phone.engine.router = crate::ui::screens::Router::new(Box::new(NearbyScreen::new()));
    ask(&mut host, &mut guest);
    frames(&mut [&mut host, &mut guest], 60);
    host.tap("Accept");
    until(&mut [&mut host, &mut guest], "seated", |p| p[1].phone.top() == "lobby");
    frames(&mut [&mut host, &mut guest], 40);
    guest.phone.engine.request_back();
    check(&mut guest, "the guest leaves the lobby");
    until(&mut [&mut host], "the seat is free", |p| humans(p[0]) == 1);
    radio.calls();
    host.phone.engine.request_back();
    check(&mut host, "the host leaves the lobby");
    assert_eq!(on_air(&air), 0);
    assert!(radio.calls().contains(&"stop advertising"));

    // The host's phone goes while the guest is in a race.
    let (mut host, _) = hosting(host_on_nearby("Hosta"), &air);
    guest.phone.engine.router = crate::ui::screens::Router::new(Box::new(NearbyScreen::new()));
    ask(&mut host, &mut guest);
    frames(&mut [&mut host, &mut guest], 60);
    host.tap("Accept");
    until(&mut [&mut host, &mut guest], "seated", |p| p[1].phone.top() == "lobby");
    for p in [&host, &guest] {
        p.phone.slot().with(|s| s.me.set_ready(true));
    }
    host.phone.slot().with(|s| {
        let now = s.now_ms();
        s.host.as_mut().unwrap().start_race(now)
    });
    until(&mut [&mut host, &mut guest], "both race", |p| p.iter().all(|x| x.phone.top() == "race"));
    // Off the screen it came from, the host's room still ends with it.
    host.phone.engine.svc.online.leave();
    check(&mut host, "the host's race ends");
    until(&mut [&mut guest], "the guest is out", |p| !matches!(p[0].phone.top(), "race" | "lobby" | "join") || p[0].phone.slot().with(|s| s.dead_reason().is_some()).unwrap_or(true));
    guest.phone.engine.svc.online.leave();
    check(&mut guest, "the guest's race ends");
    assert_eq!(on_air(&air), 0);
}

/// Nothing is asked of the phone or its radio until the player taps for it, and
/// a remembered choice never brings up a question by itself.
#[test]
fn the_radio_and_its_permission_are_left_alone_until_the_player_asks() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    for state in [BleState::NeedsPermission, BleState::Off, BleState::Ready] {
        let (mut p, radio) = phone(host_on_nearby("Player"), &air);
        radio.fake.set_state(state);
        p.run(120);
        p.tap("Host a nearby game");
        listed(&mut p);
        p.run(60);
        p.phone.engine.request_back();
        p.run(60);
        assert_eq!(radio.calls(), [""; 0], "{state:?}");

        // Turned on another day: used only if it needs no question.
        p.phone.engine.svc.profile.bluetooth_look = true;
        p.phone.engine.svc.profile.bluetooth_host = true;
        p.phone.engine.router = crate::ui::screens::Router::new(Box::new(NearbyScreen::new()));
        p.run(60);
        p.tap("Host a nearby game");
        listed(&mut p);
        p.run(60);
        let calls = radio.calls();
        assert_eq!(door_on(&p), state == BleState::Ready);
        assert!(!calls.contains(&"permission") && !calls.contains(&"enable"), "{calls:?}");
        assert_eq!(calls.iter().filter(|c| **c == "scan").count(), usize::from(state == BleState::Ready));
        // A tap asks, and the door then opens without another.
        let (tap, asked) = match state {
            BleState::NeedsPermission => ("Allow", "permission"),
            BleState::Off => ("Switch on", "enable"),
            _ => continue,
        };
        p.tap(tap);
        p.run(30);
        assert!(radio.calls().contains(&asked) && door_on(&p), "{state:?}");
    }
}

#[test]
fn a_phone_without_bluetooth_shows_none_of_it() {
    let _turn = lan_cfg();
    let mut p = host_on_nearby("Player");
    p.phone.engine.svc.profile.bluetooth_look = true;
    p.phone.engine.svc.profile.bluetooth_host = true;
    p.run(60);
    let mut texts: Vec<String> = p.seen().into_iter().map(|(t, _)| t).collect();
    p.tap("Host a nearby game");
    listed(&mut p);
    p.run(60);
    texts.extend(p.seen().into_iter().map(|(t, _)| t));
    assert!(!texts.iter().any(|t| t.contains("Bluetooth")), "{texts:?}");
}

/// A radio that will not scan or advertise, or goes off, says so and can be tried again.
#[test]
fn radio_trouble_is_said_plainly_and_tried_again_only_on_a_tap() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut p, radio) = phone(host_on_nearby("Player"), &air);
    *radio.broken.lock().unwrap() = Some("scan");
    p.run(60);
    p.tap("Look");
    assert!(p.shows("scan failed."));
    p.run(60);
    assert_eq!(radio.calls(), ["scan"], "not tried every frame");
    *radio.broken.lock().unwrap() = None;
    p.tap("Try again");
    assert!(p.shows("Looking for Bluetooth games too. Stay close to the host."));
    p.tap("Stop");
    p.run(30);
    assert_eq!(radio.calls(), ["scan", "stop scan"]);

    *radio.broken.lock().unwrap() = Some("advertise");
    p.tap("Host a nearby game");
    listed(&mut p);
    p.run(30);
    p.tap("Turn on");
    p.run(30);
    assert!(p.shows("advertise failed."));
    assert_eq!(radio.calls().iter().filter(|c| **c == "advertise").count(), 1);
    *radio.broken.lock().unwrap() = None;
    p.tap("Try again");
    p.run(30);
    assert!(door_on(&p));
    radio.fake.set_state(BleState::Off);
    p.run(30);
    assert!(!door_on(&p) && p.shows("This phone's Bluetooth is off."));
    radio.fake.set_state(BleState::PermissionDenied);
    p.run(5);
    p.tap("Settings");
    assert!(radio.calls().contains(&"settings"));
    radio.fake.set_state(BleState::Ready);
    p.run(30);
    assert!(door_on(&p), "back by itself: the host had it on");
    p.tap("Turn off");
    p.run(30);
    assert!(!door_on(&p) && !Profile::load(&p.dir()).bluetooth_host);
}

/// Every seat taken by players on Wi-Fi: someone who asks by Bluetooth reads
/// that the room is full, not that the race has started.
#[test]
fn asking_to_join_a_full_room_by_bluetooth_says_it_is_full() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut host, _) = hosting(host_on_nearby("Hosta"), &air);
    let room = listed(&mut host);
    let net = race_session::net_config(host.dir());
    let mut wifi: Vec<race_session::ClientSession> = Vec::new();
    let start = Instant::now();
    let step = |host: &mut Own, wifi: &mut Vec<race_session::ClientSession>| {
        host.frame();
        let now = start.elapsed().as_millis() as u64;
        wifi.iter_mut().for_each(|c| c.update(now, race_core::Input::default()));
        std::thread::sleep(Duration::from_millis(2));
    };
    for seated in 2..=race_session::proto::MAX_SEATS {
        let link = race_session::join_nearby(&net, &Identity::ephemeral(), &room);
        wifi.push(race_session::ClientSession::new(Box::new(link), "Wifi", 0));
        while humans(&host) < seated {
            step(&mut host, &mut wifi);
            assert!(start.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "{seated} never seated");
        }
    }
    let (mut late, _) = phone(host_on_nearby("Late"), &air);
    late.run(60);
    late.tap("Look");
    until(&mut [&mut late], "the game is listed", |p| p[0].shows("Ask"));
    late.tap("Ask");
    let asked = Instant::now();
    while !late.shows("Room full. Ask the host to make space, or start your own game.") {
        step(&mut host, &mut wifi);
        late.frame();
        assert!(asked.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "never told: {:?}", late.seen().into_iter().map(|(t, _)| t).collect::<Vec<_>>());
    }
    assert_eq!((waiting(&host), humans(&host)), (0, race_session::proto::MAX_SEATS));
}

/// Bluetooth goes off: a phone that has linked and not asked yet goes at once,
/// so nobody's card comes up after that.
#[test]
fn turning_bluetooth_off_takes_a_phone_that_has_only_linked() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut host, _) = hosting(host_on_nearby("Hosta"), &air);
    host.run(30);
    let ear = FakeBle::new(air.clone());
    ear.start_scan().unwrap();
    let link = ear.connect(&ear.seen()[0].device_id).unwrap();
    let mut silent = race_session::join_virtual(&race_session::net_config(host.dir()), &Identity::ephemeral(), link);
    let links = |p: &Own| p.phone.slot().with(|s| s.link.as_ref().unwrap().0.bluetooth_links()).unwrap();
    until(&mut [&mut host], "it is linked", |p| links(p[0]) == 1);
    host.tap("Turn off");
    let off = Instant::now();
    while links(&host) > 0 {
        assert!(off.elapsed() < Duration::from_secs(1), "it only ran out of time");
        host.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    until(&mut [&mut host], "it is told", |_| matches!(silent.poll(), Some(ClientNetEvent::Disconnected { .. })));
    assert_eq!(waiting(&host), 0);
}

/// Where a host's phone may be while its room is open.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Host {
    InTheLobby,
    Racing,
    Away,
}

impl Host {
    /// A phone hosting with Bluetooth on, there.
    fn go(self, air: &Arc<FakeAir>) -> (Own, Arc<Radio>) {
        let (mut p, radio) = hosting(host_on_nearby("Hosta"), air);
        match self {
            Host::InTheLobby => {}
            Host::Racing => {
                p.phone.slot().with(|s| {
                    let now = s.now_ms();
                    assert!(s.host.as_mut().unwrap().start_race(now));
                });
                until(&mut [&mut p], "the race", |p| p[0].phone.top() == "race");
            }
            Host::Away => p.phone.engine.on_background(),
        }
        (p, radio)
    }

    fn step(self, p: &mut Own) {
        if self == Host::Away { p.phone.engine.background_tick(); } else { p.frame(); }
        std::thread::sleep(Duration::from_millis(2));
    }

    fn until(self, p: &mut Own, what: &str, done: impl Fn(&Own) -> bool) {
        let t = Instant::now();
        while !done(p) {
            self.step(p);
            assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "{self:?}, never: {what}");
        }
    }

    fn wait(self, p: &mut Own, long: Duration) {
        let t = Instant::now();
        while t.elapsed() < long {
            self.step(p);
        }
    }
}

const PLACES: [Host; 3] = [Host::InTheLobby, Host::Racing, Host::Away];

/// Bluetooth goes off and on again, seen or too quick to be seen, wherever the
/// host is: the room is on the air again without a tap, as the number it shows.
#[test]
fn a_room_is_on_the_air_again_after_the_radio_was_off() {
    let _turn = lan_cfg();
    for place in PLACES {
        let air = FakeAir::new();
        let (mut p, radio) = place.go(&air);
        for quick in [false, true] {
            radio.fake.set_state(BleState::Off);
            assert_eq!(on_air(&air), 0);
            if !quick {
                place.until(&mut p, "the room knows it is off", |p| !door_on(p));
            }
            radio.fake.set_state(BleState::Ready);
            place.until(&mut p, "on the air again", |p| door_on(p) && on_air(&air) == 1);
            let ear = FakeBle::new(air.clone());
            ear.start_scan().unwrap();
            let BluetoothStatus::On { room } = p.phone.slot().with(|s| s.bluetooth()).unwrap() else { panic!("{place:?}") };
            assert_eq!(ear.seen()[0].advert.room_label(), room, "{place:?}");
        }
        assert!(!radio.calls().iter().any(|c| ["permission", "enable"].contains(c)), "{place:?}: asked for nothing");
    }
}

/// ...but never once the host has turned it off, or left the room.
#[test]
fn a_radio_that_returns_opens_no_door_the_host_has_shut() {
    let _turn = lan_cfg();
    // Longer than a door waits before it opens again.
    let long = Duration::from_millis(2600);
    for place in PLACES {
        let air = FakeAir::new();
        let (mut p, radio) = hosting(host_on_nearby("Hosta"), &air);
        p.run(30);
        p.tap("Turn off");
        p.run(5);
        match place {
            Host::InTheLobby => {}
            Host::Racing => {
                p.phone.slot().with(|s| {
                    let now = s.now_ms();
                    assert!(s.host.as_mut().unwrap().start_race(now));
                });
                until(&mut [&mut p], "the race", |p| p[0].phone.top() == "race");
            }
            Host::Away => p.phone.engine.on_background(),
        }
        radio.fake.set_state(BleState::Off);
        place.wait(&mut p, Duration::from_millis(50));
        radio.fake.set_state(BleState::Ready);
        place.wait(&mut p, long);
        assert_eq!((door_on(&p), on_air(&air)), (false, 0), "{place:?}: turned off");

        // The radio has just gone and come back, and the host leaves.
        let (mut p, radio) = place.go(&air);
        radio.fake.set_state(BleState::Off);
        radio.fake.set_state(BleState::Ready);
        p.phone.engine.svc.online.leave();
        place.wait(&mut p, long);
        assert_eq!((p.has_session(), on_air(&air)), (false, 0), "{place:?}: left");
    }
    // The radio has just gone and come back, and the host turns it off.
    let air = FakeAir::new();
    let (mut p, radio) = hosting(host_on_nearby("Hosta"), &air);
    p.run(30);
    radio.fake.set_state(BleState::Off);
    radio.fake.set_state(BleState::Ready);
    p.tap("Turn off");
    Host::InTheLobby.wait(&mut p, long);
    assert_eq!((door_on(&p), on_air(&air)), (false, 0));
    assert!(p.shows("Bluetooth is off. Turn it on for phones with no Wi-Fi."));
}

/// A game that can't be reached is said to be so, and the search goes on.
#[test]
fn a_failed_connection_leaves_the_player_on_nearby_and_looking() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (_host, _) = hosting(host_on_nearby("Hosta"), &air);
    let (mut p, radio) = phone(host_on_nearby("Player"), &air);
    p.run(60);
    p.tap("Look");
    p.run(5);
    *radio.broken.lock().unwrap() = Some("connect");
    p.tap("Ask");
    assert_eq!(p.phone.engine.svc.toast.as_ref().map(|t| t.text.as_str()), Some("connect failed."));
    assert_eq!((p.phone.top(), p.has_session()), ("nearby", false));
    assert_eq!(radio.calls(), ["scan", "connect", "stop scan", "scan"]);
    assert!(p.shows("Ask"));
}

/// Leaving Nearby in any way, or the app going to the background, stops the scan.
#[test]
fn the_scan_stops_when_nearby_is_left() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    for (how, leave) in [
        ("back", (|p: &mut Own| p.phone.engine.request_back()) as fn(&mut Own)),
        ("host", |p| p.tap("Host a nearby game")),
        ("code", |p| p.tap("Join by code")),
        ("background", |p| p.phone.engine.on_background()),
    ] {
        let (mut p, radio) = phone(Own::new("Player", Box::new(Root)), &air);
        p.phone.engine.svc.profile.bluetooth_look = true;
        p.phone.engine.router.apply(Transition::Push(Box::new(NearbyScreen::new())));
        p.run(60);
        assert_eq!(radio.calls(), ["scan"], "{how}");
        leave(&mut p);
        if how != "background" {
            p.run(60);
        }
        assert_eq!(radio.calls(), ["stop scan"], "{how}");
    }
}

#[test]
fn a_host_in_the_background_keeps_its_bluetooth_players_and_whoever_asks() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut host, _) = hosting(host_on_nearby("Hosta"), &air);
    let (mut a, _) = phone(host_on_nearby("Ana"), &air);
    ask(&mut host, &mut a);
    frames(&mut [&mut host, &mut a], 60);
    host.tap("Accept");
    until(&mut [&mut host, &mut a], "Ana is in", |p| p[1].phone.top() == "lobby");
    host.phone.engine.on_background();
    let (mut b, _) = phone(host_on_nearby("Bo"), &air);
    b.run(60);
    b.tap("Look");
    b.run(5);
    b.tap("Ask");
    let t = Instant::now();
    while waiting(&host) == 0 {
        host.phone.engine.background_tick();
        a.frame();
        b.frame();
        assert!(t.elapsed() < Duration::from_secs(15 * WAIT_SLACK), "Bo is never heard");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!((humans(&host), door_on(&host), a.phone.top()), (2, true, "lobby"));
    host.phone.engine.on_foreground();
    frames(&mut [&mut host, &mut a, &mut b], 60);
    assert!(host.shows("Bo wants to join"));
    host.tap("Accept");
    until(&mut [&mut host, &mut a, &mut b], "Bo is in", |p| p[2].phone.top() == "lobby");
    assert_eq!(humans(&host), 3);
}

/// A tap on its way to one person's card never answers for the next.
#[test]
fn a_card_that_has_just_changed_takes_no_answer() {
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut host, _) = hosting(host_on_nearby("Hosta"), &air);
    let (mut a, _) = phone(host_on_nearby("Ana"), &air);
    ask(&mut host, &mut a);
    let (mut b, _) = phone(host_on_nearby("Bo"), &air);
    b.run(60);
    b.tap("Look");
    until(&mut [&mut host, &mut a, &mut b], "listed", |p| p[2].shows("Ask"));
    b.tap("Ask");
    until(&mut [&mut host, &mut a, &mut b], "both wait", |p| waiting(p[0]) == 2);
    frames(&mut [&mut host, &mut a, &mut b], 60);
    assert!(host.shows("+1 more"));
    let at = host.seen().iter().find(|(t, _)| t == "Accept").unwrap().1.center();
    host.phone.tap(at.x, at.y);
    host.frame();
    host.phone.tap(at.x, at.y);
    host.run(5);
    assert_eq!((waiting(&host), humans(&host)), (1, 1 + 1), "the second tap was too soon");
    assert!(ASK_H > 0.0);
    host.run(60);
    host.phone.tap(at.x, at.y);
    host.run(5);
    assert_eq!(waiting(&host), 0);
}

/// "Protect this room" says why it can't be used while someone is here by
/// Bluetooth, and shuts the door while a backup is being asked.
#[test]
fn protecting_a_room_and_bluetooth_keep_out_of_each_others_way() {
    use crate::ui::screens::migration;
    let _protect = crate::dev::force_show_protect(true);
    let _turn = lan_cfg();
    let air = FakeAir::new();
    let (mut host, _) = hosting(Own::signed_in("Typed", "Persona", Box::new(NearbyScreen::new())), &air);
    let room = listed(&mut host);
    let mut wifi = Own::signed_in("Typed", "Wilma", Box::new(Root));
    wifi.run(2);
    join(&mut host, &mut wifi, &room, 2);
    let (mut blue, _) = phone(host_on_nearby("Blue"), &air);
    ask(&mut host, &mut blue);
    let protect = migration::protect_button(ui_screen());
    let refused = |host: &mut Own, why: &str| {
        host.phone.tap(protect.center().x, protect.center().y);
        host.run(5);
        assert_eq!(host.phone.engine.svc.toast.as_ref().map(|t| t.text.as_str()), Some(why));
        let seat = host.phone.slot().with(|s| s.me().lobby().unwrap().seats.iter().find(|x| x.name == "Wilma").unwrap().id).unwrap();
        host.phone.slot().with(|s| s.choose_backup(seat));
        assert!(matches!(host.phone.slot().with(|s| s.migration_state()), Some(MigrationState::Refused { reason }) if reason.contains("Bluetooth")));
        assert!(host.phone.slot().with(|s| s.reopen_nearby().is_err() && !s.authority().unwrap().migration_frozen()).unwrap());
    };
    refused(&mut host, "Someone is joining by Bluetooth. A backup needs everyone on the same Wi-Fi.");
    frames(&mut [&mut host, &mut wifi, &mut blue], 60);
    host.tap("Accept");
    until(&mut [&mut host, &mut wifi, &mut blue], "Blue is in", |p| p[2].phone.top() == "lobby");
    refused(&mut host, "Blue joined by Bluetooth. A backup needs everyone on the same Wi-Fi.");
    blue.phone.engine.request_back();
    until(&mut [&mut host, &mut wifi, &mut blue], "Blue has gone", |p| humans(p[0]) == 2);
    assert!(door_on(&host), "a refusal leaves Bluetooth as it was");

    // Choosing a backup: the door shuts, and stays shut.
    let seat = host.phone.slot().with(|s| s.me().lobby().unwrap().seats.iter().find(|x| x.name == "Wilma").unwrap().id).unwrap();
    host.phone.slot().with(|s| s.choose_backup(seat));
    assert_eq!(host.phone.slot().with(|s| s.migration_state()), Some(MigrationState::Asking));
    assert!(!door_on(&host) && on_air(&air) == 0);
    frames(&mut [&mut host, &mut wifi], 30);
    let radio = host.phone.engine.svc.radio.clone();
    assert!(!door_on(&host) && host.phone.slot().with(|s| s.start_bluetooth(radio).is_err()).unwrap());
}
