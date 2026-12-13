//! A single real race. Both ends use the same monotonic clock, so the age
//! of a client's latest state is directly measurable in simulation ticks.
use super::{approved, Shared};
use fray_netlab::shaper::{Profile, Shaper};
use race_core::{bot_input, BotLevel};
use race_session::proto::{decode, LossyToClient};
use race_session::{
    ClientNetEvent, ClientPhase, ClientSession, ClientTransport, HostAuthority, HostConfig,
    HostPhase, QuicClient,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Observe(QuicClient, Arc<AtomicU32>);

impl ClientTransport for Observe {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        let event = self.0.poll();
        if let Some(ClientNetEvent::Lossy(bytes)) = &event {
            if let Some(LossyToClient::Snapshot(s)) = decode(bytes) {
                self.1.fetch_max(s.tick, Ordering::Relaxed);
            }
        }
        event
    }

    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.0.send_lossy(bytes)
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.0.send_reliable(bytes)
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.0.rtt_ms()
    }
    fn link_stats(&self) -> Option<race_session::LinkStats> {
        self.0.link_stats()
    }
    fn close(&mut self) {
        self.0.close()
    }
}

fn measure(queue: usize, cap: u64) -> u64 {
    let mut net = race_session::net_config(std::env::temp_dir()).lan_only();
    net.lan_beacon = false;
    net.host_has_player = false;
    net.lossy_send_queue_bytes = queue;
    let room = Arc::new(Mutex::new(race_session::host_room(
        &net,
        &approved(),
        "Queue test",
    )));
    let mut host = HostAuthority::new_headless(
        Box::new(Shared(room.clone())),
        HostConfig {
            bots: 3,
            seed: 7,
            auto_start: false,
            ..HostConfig::default()
        },
    );
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    let (port, token) = loop {
        host.update(now());
        let link = room.lock().unwrap();
        if link.is_ready() {
            let h = link.handle().unwrap();
            break (h.local_addr().unwrap().port(), h.lan_token());
        }
        drop(link);
        assert!(now() < 10000, "host readiness timeout");
        std::thread::sleep(Duration::from_millis(2));
    };
    let mut profile = Profile::CLEAN;
    profile.up.delay_ms = 20;
    profile.down.delay_ms = 20;
    if cap > 0 {
        profile.down.rate_bytes_per_s = cap;
        profile.down.queue_bytes = 4096;
    }
    let shaper = Shaper::spawn(([127, 0, 0, 1], port).into(), profile, 7).unwrap();
    let newest = Arc::new(AtomicU32::new(0));
    let client_link = decented_net::join_addr(&net, &approved(), shaper.front_addr(), &token);
    let tap = Observe(QuicClient::new(client_link), newest.clone());
    let mut client = ClientSession::new(Box::new(tap), "Bot", 0);
    let mut ready = false;
    let mut sample_start = None;
    let mut ages = Vec::new();
    let mut next = 0;
    let (elapsed, bytes, sent, received, starved) = loop {
        let t = now();
        assert!(t < 45000, "client stalled at {:?}", client.phase());
        host.update(t);
        let input = client
            .view()
            .filter(|v| v.you < v.world.racers.len())
            .map(|v| bot_input(&v.world, v.you, BotLevel::Normal))
            .unwrap_or_default();
        client.update(t, input);
        if !ready && matches!(client.phase(), ClientPhase::Lobby) {
            client.set_ready(true);
            ready = true;
        }
        if host.phase() == HostPhase::Lobby
            && host.lobby_view().seats.iter().any(|s| !s.bot && s.ready)
        {
            host.start_race(t);
        }
        let h = host.stats();
        if h.ticks >= 120 && newest.load(Ordering::Relaxed) > 0 {
            assert!(matches!(client.phase(), ClientPhase::Racing));
            let rx = client.link_stats().unwrap().bytes_received;
            let (at, rx0, sent0, got0, starved0) = *sample_start.get_or_insert((
                t,
                rx,
                h.snapshots_sent,
                client.stats().snapshots,
                h.starved_ticks,
            ));
            if t >= next {
                ages.push(
                    h.ticks
                        .saturating_sub(u64::from(newest.load(Ordering::Relaxed))),
                );
                next = t + 10;
            }
            if t - at >= 15000 {
                break (
                    t - at,
                    rx - rx0,
                    h.snapshots_sent - sent0,
                    client.stats().snapshots - got0,
                    h.starved_ticks - starved0,
                );
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    client.leave();
    host.shutdown();
    assert!(sent > 400 && received > 0 && ages.len() > 1000);
    ages.sort_unstable();
    let age = |p: usize| ages[(ages.len() * p).div_ceil(100) - 1] * 1000 / 60;
    let rate = bytes * 1000 / elapsed;
    println!("queue={queue} cap={cap} bytes_per_s={rate} delivered={received}/{sent} age_ms_p50={} age_ms_p99={} starved_ticks={starved}", age(50), age(99));
    rate
}

#[test]
#[ignore = "wall-clock comparison, run on an idle host with --ignored --nocapture"]
fn compare_snapshot_queues() {
    let default =
        decented_net::NetConfig::new(std::env::temp_dir(), "probe").lossy_send_queue_bytes;
    let rate = measure(default, 0);
    assert!(rate > 0);
    let game = race_session::net_config(std::env::temp_dir()).lossy_send_queue_bytes;
    for queue in [default, 8448, game, game, 8448, default] {
        measure(queue, rate / 2);
    }
    measure(game, 0);
}

#[test]
fn stampede_bounds_only_the_lossy_send_queue() {
    let dir = std::env::temp_dir();
    let game = race_session::net_config(&dir);
    let base = decented_net::NetConfig::new(&dir, race_session::APP_TAG);
    assert_eq!(game.lossy_send_queue_bytes, 3072);
    assert_eq!(game.max_reliable_len, base.max_reliable_len);
    assert_eq!(game.outbound_queue_bytes, base.outbound_queue_bytes);
    assert_eq!(game.lan_only().lossy_send_queue_bytes, 3072);
}
