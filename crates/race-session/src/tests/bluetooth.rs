//! Players on Bluetooth: the host's yes or no, their slower snapshots, and what
//! the traffic comes to. Over the loopback hub, on a virtual clock. The real
//! links (QUIC, the two doors, the host's proof) are in `tests/bluetooth.rs`.

use std::sync::Mutex;

use super::*;
use crate::client::{interp_target_ms, snapshot_gap_ticks, INTERP_DELAY_MAX_MS, INTERP_DELAY_MS, SNAPSHOT_GAP_MS};
use crate::host::{BLUETOOTH_FULL, HELLO_MS, HOST_NO_ANSWER, HOST_SAID_NO, MAX_SILENT, MAX_BLUETOOTH_PLAYERS, MAX_PENDING, PENDING_MS, TOO_MANY_WAITING};
use crate::proto::{encode, LossyToHost, ToHost, PROTO_VERSION};
use crate::transport::{is_bluetooth_peer, ClientNetEvent, ClientTransport, LoopbackClient, PeerKey};

const NEAR: LoopbackConfig = LoopbackConfig { latency_ms: 15, jitter_ms: 10, lossy_loss: 0.0 };

impl Net {
    fn join_bluetooth(&mut self, name: &str, pilot: Pilot) -> usize {
        let c = self.hub.connect_via(NEAR, LinkPath::Bluetooth);
        self.clients.push(TClient { s: ClientSession::new(Box::new(c), name, 2), skew: 5_000_000, pilot });
        self.clients.len() - 1
    }

    fn phase(&self, c: usize) -> &ClientPhase {
        self.clients[c].s.phase()
    }

    fn waiting(&self) -> Vec<PeerKey> {
        self.host.pending_joiners().iter().map(|p| p.peer).collect()
    }

    /// Say yes to everyone waiting until `n` people are seated.
    fn accept_until(&mut self, n: usize) {
        for _ in 0..1000 {
            self.step(5);
            for peer in self.waiting() {
                assert!(self.host.accept_pending(peer));
            }
            if self.host.human_count() == n {
                return;
            }
        }
        panic!("{} seated, not {n}", self.host.human_count());
    }
}

fn lobby() -> Net {
    let mut net = Net::new(HostConfig { auto_start: false, ..Net::cfg(1, 3) });
    net.join("Host", 0, link(0, 0.0), Pilot::Bot(BotLevel::Normal));
    assert!(net.run_until(5, 1000, |n| n.host.human_count() == 1));
    net
}

fn closed(why: &str) -> ClientPhase {
    ClientPhase::Closed(why.into())
}

#[test]
fn a_bluetooth_joiner_waits_and_is_seated_only_when_the_host_says_yes() {
    let mut net = lobby();
    // The Wi-Fi door asks nothing.
    net.join("Wifi", 1, link(5, 0.0), Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| n.host.human_count() == 2));
    let b = net.join_bluetooth("  Blue ", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == ClientPhase::Waiting));
    net.run_for(20, 5000);
    assert_eq!((net.host.human_count(), net.phase(b)), (2, &ClientPhase::Waiting));
    assert!(net.clients[b].s.lobby().is_none(), "nobody waiting is told who is here");
    let [p] = net.host.pending_joiners() else { panic!() };
    assert_eq!((p.name.as_str(), p.character), ("Blue", 2));
    assert!(is_bluetooth_peer(p.peer));
    let peer = p.peer;
    assert!(net.host.accept_pending(peer));
    assert!(!net.host.accept_pending(peer), "once");
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == ClientPhase::Lobby && n.clients[b].s.lobby().is_some()));
    assert_eq!((net.host.human_count(), net.host.bluetooth_players()), (3, 1));
}

#[test]
fn a_no_is_told_and_is_not_a_ban() {
    let mut net = lobby();
    let b = net.join_bluetooth("Blue", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| n.waiting().len() == 1));
    let peer = net.waiting()[0];
    assert!(net.host.decline_pending(peer) && !net.host.decline_pending(peer));
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == closed(HOST_SAID_NO)));
    let again = net.join_bluetooth("Blue", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(again) == ClientPhase::Waiting));
    net.accept_until(2);
}

#[test]
fn a_joiner_nobody_answers_is_let_go_after_a_minute() {
    let mut net = lobby();
    let b = net.join_bluetooth("Blue", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == ClientPhase::Waiting));
    net.run_for(50, PENDING_MS - 2000);
    assert_eq!(net.phase(b), &ClientPhase::Waiting);
    assert!(net.run_until(50, 4000, |n| *n.phase(b) == closed(HOST_NO_ANSWER)));
    assert!(net.waiting().is_empty());
}

/// A host that has stopped altogether cannot say so: the joiner's own limit.
#[test]
fn a_joiner_gives_up_on_a_host_that_has_gone_quiet() {
    let mut net = lobby();
    let b = net.join_bluetooth("Blue", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == ClientPhase::Waiting));
    let start = net.now();
    let mut now = start;
    while *net.phase(b) == ClientPhase::Waiting {
        now += 100;
        assert!(now < start + PENDING_MS + 15_000, "still waiting");
        let c = &mut net.clients[b];
        c.s.update(now + c.skew, Input::default());
    }
    assert_eq!(net.phase(b), &closed(HOST_NO_ANSWER));
    assert!(now > start + PENDING_MS, "the host had its whole minute");
}

#[test]
fn only_so_many_wait_and_only_so_many_play() {
    let mut net = lobby();
    let first: Vec<usize> = (0..MAX_PENDING).map(|i| net.join_bluetooth(&format!("B{i}"), Pilot::Idle)).collect();
    assert!(net.run_until(5, 1000, |n| n.waiting().len() == MAX_PENDING));
    let more = net.join_bluetooth("More", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(more) == closed(TOO_MANY_WAITING)));
    assert_eq!(net.waiting().len(), MAX_PENDING);
    net.accept_until(1 + MAX_BLUETOOTH_PLAYERS);
    let late = net.join_bluetooth("Late", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(late) == closed(BLUETOOTH_FULL)));
    // The Wi-Fi door still has room.
    net.join("Wifi", 1, link(5, 0.0), Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| n.host.human_count() == 2 + MAX_BLUETOOTH_PLAYERS));
    // Someone leaves: there is room for one more.
    net.clients[first[0]].s.leave();
    let last = net.join_bluetooth("Last", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(last) == ClientPhase::Waiting));
}

/// Everything someone sends while they wait is ignored: another Hello (so the
/// name on the card cannot change), a ready, inputs, junk.
#[test]
fn a_waiting_peers_messages_do_nothing() {
    let mut net = lobby();
    let mut raw = net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth);
    let hello = |name: &str| encode(&ToHost::Hello { proto: PROTO_VERSION, name: name.into(), character: 1 });
    raw.send_reliable(hello("Ann"));
    net.run_for(5, 50);
    let before = (net.host.pending_joiners().to_vec(), net.host.lobby_view());
    assert_eq!(before.0.len(), 1);
    for bytes in [
        hello("Your boss"),
        encode(&ToHost::SetReady(true)),
        encode(&ToHost::SetCharacter(5)),
        encode(&ToHost::RematchReady(true)),
        encode(&ToHost::Ping { id: 1, client_t: 1 }),
        vec![0xff; 40],
    ] {
        raw.send_reliable(bytes);
    }
    raw.send_lossy(encode(&LossyToHost::Inputs { race: 0, seq: 1, inputs: vec![[1; 4]] }));
    net.run_for(5, 50);
    assert_eq!((net.host.pending_joiners().to_vec(), net.host.lobby_view()), before);
    let mut heard = Vec::new();
    while let Some(ev) = raw.poll() {
        heard.push(ev);
    }
    assert_eq!(heard.len(), 2, "linked, and told to wait: {heard:?}");
    // They hang up: the card goes.
    raw.close();
    net.run_for(5, 50);
    assert!(net.waiting().is_empty());
}

/// Links that never say hello are let go, not banned, and never keep out
/// anyone real nor disturb whoever is in.
#[test]
fn silent_links_are_dropped_and_never_hold_the_door() {
    let gone = |c: &mut LoopbackClient| {
        std::iter::from_fn(|| c.poll()).any(|ev| matches!(ev, ClientNetEvent::Disconnected { .. }))
    };
    let mut net = lobby();
    let seated = net.join_bluetooth("In", Pilot::Idle);
    net.accept_until(2);
    let mut quiet: Vec<_> = (0..MAX_SILENT).map(|_| net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth)).collect();
    // Talking without saying hello is no better.
    quiet[0].send_reliable(encode(&ToHost::SetReady(true)));
    net.run_for(50, HELLO_MS - 1000);
    assert!(!quiet.iter_mut().any(gone));
    // One more link than we put up with: the oldest goes at once.
    let mut extra = net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth);
    net.run_for(5, 50);
    assert!(gone(&mut quiet[0]) && !quiet[1..].iter_mut().any(gone));
    // A real player is asked about all the same.
    let real = net.join_bluetooth("Real", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(real) == ClientPhase::Waiting));
    net.run_for(50, 2000);
    assert!(quiet[1..].iter_mut().all(gone), "ten seconds are up");
    assert!(!gone(&mut extra));
    net.run_for(50, HELLO_MS);
    assert!(gone(&mut extra));
    assert_eq!((net.phase(seated), net.phase(real)), (&ClientPhase::Lobby, &ClientPhase::Waiting));
    // A burst of links does not push out one that is about to ask.
    let mut slow = net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth);
    let _burst: Vec<_> = (0..2 * MAX_SILENT).map(|_| net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth)).collect();
    net.run_for(5, 1000);
    slow.send_reliable(encode(&ToHost::Hello { proto: PROTO_VERSION, name: "Slow".into(), character: 1 }));
    net.run_for(50, 3000);
    assert_eq!(net.host.pending_joiners().len(), 2);
    assert!(!gone(&mut slow));
}

/// A full race says it is full, to a new joiner and to one who was waiting,
/// and a crowd of silent links does not change what either is told.
#[test]
fn a_joiner_of_a_full_race_is_told_it_is_full() {
    let mut net = lobby();
    let early = net.join_bluetooth("Early", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(early) == ClientPhase::Waiting));
    for i in 1..crate::proto::MAX_SEATS {
        net.join(&format!("W{i}"), 1, link(5, 0.0), Pilot::Idle);
    }
    assert!(net.run_until(5, 2000, |n| n.host.human_count() == crate::proto::MAX_SEATS));
    let _crowd: Vec<_> = (0..2 * MAX_SILENT).map(|_| net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth)).collect();
    let late = net.join_bluetooth("Late", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| *n.phase(late) == closed("lobby full")));
    // Still waiting, whatever the crowd does, until the host tries to let them in.
    net.run_for(50, 3000);
    assert_eq!(net.phase(early), &ClientPhase::Waiting);
    let peer = net.waiting()[0];
    assert!(!net.host.accept_pending(peer));
    assert!(net.run_until(5, 1000, |n| *n.phase(early) == closed("lobby full")));
    assert_eq!(net.host.human_count(), crate::proto::MAX_SEATS);
}

#[test]
fn a_joiner_on_another_version_is_told_so_and_never_waits() {
    let mut net = lobby();
    let mut raw = net.hub.connect_via(LoopbackConfig::PERFECT, LinkPath::Bluetooth);
    raw.send_reliable(encode(&ToHost::Hello { proto: PROTO_VERSION - 1, name: "Old".into(), character: 1 }));
    net.run_for(5, 50);
    assert!(net.waiting().is_empty());
    let told = std::iter::from_fn(|| raw.poll()).any(|ev| match ev {
        ClientNetEvent::Reliable(b) => {
            matches!(crate::proto::decode(&b), Some(crate::proto::ToClient::Closed(why)) if why.starts_with("version mismatch"))
        }
        _ => false,
    });
    assert!(told);
}

#[test]
fn starting_the_race_and_leaving_both_answer_whoever_is_waiting() {
    let mut net = lobby();
    let b = net.join_bluetooth("Blue", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| n.waiting().len() == 1));
    let peer = net.waiting()[0];
    assert!(net.host.start_race(net.now()));
    assert!(net.waiting().is_empty() && !net.host.accept_pending(peer));
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == closed("race in progress")));

    let mut net = lobby();
    let b = net.join_bluetooth("Blue", Pilot::Idle);
    assert!(net.run_until(5, 1000, |n| n.waiting().len() == 1));
    net.host.shutdown();
    assert!(net.run_until(5, 1000, |n| *n.phase(b) == ClientPhase::HostLeft));
}

/// What one client sent and got while the race ran.
#[derive(Default, Clone)]
struct Traffic {
    snapshots: Vec<(u64, usize)>,
    inputs: Vec<usize>,
    reliable_down: usize,
}

struct Counted {
    inner: LoopbackClient,
    t: Arc<AtomicU64>,
    log: Arc<Mutex<Traffic>>,
}

impl ClientTransport for Counted {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        let ev = self.inner.poll()?;
        let mut log = self.log.lock().unwrap();
        match &ev {
            ClientNetEvent::Lossy(b) => log.snapshots.push((self.t.load(Ordering::Relaxed), b.len())),
            ClientNetEvent::Reliable(b) => log.reliable_down += b.len(),
            _ => {}
        }
        Some(ev)
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.inner.send_reliable(bytes);
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.log.lock().unwrap().inputs.push(bytes.len());
        self.inner.send_lossy(bytes);
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.inner.rtt_ms()
    }
    fn close(&mut self) {
        self.inner.close();
    }
}

/// `secs` of a race of `racers` (one on Bluetooth, one on Wi-Fi, bots for the
/// rest): what the two were sent, and the watched Bluetooth player's session.
fn measured_race(racers: u8, track: TrackId, battle: bool, secs: u64) -> (Traffic, Traffic, Net) {
    let mut net = Net::new(HostConfig { auto_start: false, track, ..Net::cfg(racers - 2, 3) });
    if battle {
        assert!(net.host.set_battle(Some(crate::proto::BattleSetup::new(track))));
    }
    let mut logs = Vec::new();
    for (name, path) in [("Blue", LinkPath::Bluetooth), ("Wifi", LinkPath::Lan)] {
        let log = Arc::new(Mutex::new(Traffic::default()));
        let inner = net.hub.connect_via(NEAR, path);
        let link = Counted { inner, t: net.t.clone(), log: log.clone() };
        net.clients.push(TClient { s: ClientSession::new(Box::new(link), name, 0), skew: 1000, pilot: Pilot::Bot(BotLevel::Hard) });
        logs.push(log);
    }
    net.accept_until(2);
    // The clock sync runs in the lobby.
    net.run_for(5, 1500);
    assert!(net.host.start_race(net.now()));
    net.run_for(5, 1000);
    for log in &logs {
        *log.lock().unwrap() = Traffic::default();
    }
    for k in 0..secs * 60 {
        net.step(if k % 3 == 0 { 16 } else { 17 });
    }
    let get = |i: usize| logs[i].lock().unwrap().clone();
    (get(0), get(1), net)
}

fn mean(v: impl Iterator<Item = usize> + Clone) -> f64 {
    v.clone().sum::<usize>() as f64 / v.count().max(1) as f64
}

/// The sizes behind [`MAX_BLUETOOTH_PLAYERS`] and the 15 Hz. Run with
/// `--nocapture` for the table.
#[test]
fn what_a_race_sends_to_a_bluetooth_player() {
    let mut worst_rate = 0.0f64;
    for racers in [2, 4, 8] {
        let mut row = (Vec::new(), Vec::new(), 0usize, 0u64);
        for (track, battle) in [(TrackId::Savanna, false), (TrackId::Dune, false), (TrackId::ARENAS[0], true)] {
            let secs = 40;
            let (blue, wifi, _) = measured_race(racers, track, battle, secs);
            let per_s = |t: &Traffic| t.snapshots.len() as f64 / secs as f64;
            assert!((14.0..=15.5).contains(&per_s(&blue)), "{} a second", per_s(&blue));
            assert!((29.0..=30.5).contains(&per_s(&wifi)), "{} a second", per_s(&wifi));
            row.0.extend(blue.snapshots.iter().map(|s| s.1));
            row.1.extend(blue.inputs);
            row.2 += blue.reliable_down;
            row.3 += secs;
        }
        row.0.sort_unstable();
        let (snaps, inputs) = (&row.0, &row.1);
        let down = mean(snaps.iter().copied()) * 15.0 + row.2 as f64 / row.3 as f64;
        worst_rate = worst_rate.max(down);
        eprintln!(
            "{racers} racers: snapshot mean {:.0} B, p95 {} B, max {} B; inputs mean {:.0} B; events {:.0} B/s; down {:.1} kbit/s at 15 Hz, {:.1} at 30 Hz (payload)",
            mean(snaps.iter().copied()),
            snaps[snaps.len() * 95 / 100],
            snaps.last().unwrap(),
            mean(inputs.iter().copied()),
            row.2 as f64 / row.3 as f64,
            down * 8.0 / 1000.0,
            (down + mean(snaps.iter().copied()) * 15.0) * 8.0 / 1000.0,
        );
    }
    assert!(worst_rate > 0.0);
}

/// The Bluetooth player sees the others move as smoothly as the Wi-Fi one, a
/// little further in the past, and keeps predicting its own bird.
#[test]
fn at_15_hz_the_others_are_drawn_further_back_and_never_run_dry() {
    let (_, _, net) = measured_race(8, TrackId::Savanna, false, 30);
    let blue = net.clients[0].s.stats();
    let wifi = net.clients[1].s.stats();
    assert!((97.0..=125.0).contains(&wifi.interp_delay_ms), "Wi-Fi as before: {}", wifi.interp_delay_ms);
    assert!((130.0..=165.0).contains(&blue.interp_delay_ms), "{}", blue.interp_delay_ms);
    for s in [blue, wifi] {
        assert!(s.interp_starved_frames * 100 < s.interp_frames, "{s:?}");
        assert_eq!(s.interp_frozen_frames, 0);
        assert_eq!(s.hard_snaps, 0);
    }
}

#[test]
fn the_pace_is_read_from_the_snapshots_and_a_lossy_wifi_is_not_a_slow_host() {
    let ticks = |every: u32, lose: &[u32]| (0..30u32).filter(|i| !lose.contains(i)).map(|i| i * every).collect::<Vec<_>>();
    let gap = |t: Vec<u32>| snapshot_gap_ticks(t.into_iter());
    assert_eq!(gap(vec![]), 2);
    assert_eq!(gap(vec![4, 8, 12]), 2, "too few to tell");
    assert_eq!(gap(ticks(2, &[])), 2);
    assert_eq!(gap(ticks(2, &[3, 7, 8, 15, 21, 22])), 2);
    assert_eq!(gap(ticks(4, &[])), 4);
    assert_eq!(gap(ticks(4, &[3, 9, 10])), 4);
    let bluetooth = 2.0 * SNAPSHOT_GAP_MS;
    assert_eq!(interp_target_ms(&[], bluetooth), INTERP_DELAY_MS + SNAPSHOT_GAP_MS);
    assert_eq!(interp_target_ms(&[2000.0; 9], bluetooth), INTERP_DELAY_MAX_MS);
}
