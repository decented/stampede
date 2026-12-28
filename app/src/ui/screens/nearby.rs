//! Nearby games: rooms heard on this Wi-Fi's beacon, live, and Bluetooth games
//! in range once the player asks for those. Tap one to join it directly (no
//! internet needed). The Wi-Fi multicast lock is held while the list is open
//! (Android drops multicast packets without it), and the Bluetooth scan runs
//! only then.
//!
//! Nobody here has to be signed in, to join a game or to host one ("Host a
//! nearby game": a room with no online code). Someone who is not plays as a
//! guest under the name typed at the top. "Join by code" is online play and
//! keeps its sign-in.

use super::bluetooth::{self, Do, STRIP_H};
use super::common;
use super::join::JoinScreen;
use super::lobby::LobbyScreen;
use super::settings::{self, Keypad};
use super::{Ctx, Screen, Transition};
use crate::online::{self, OnlineSession};
use crate::platform::ble::{BleAdvert, BleSeen, BleState};
use crate::ui::art::{self, rgba};
use crate::ui::icons::{self, Icon};
use crate::ui::widgets::{self, Btn, S2, S3};
use crate::ui::{feedback, theme};
use decented_net::{LanBrowser, LanRoom};
use egui::{pos2, vec2, Align2, Rect, Stroke};
use race_session::{proto::shown_name, HostConfig};

/// A Bluetooth signal weaker than this (dBm) may not carry a race.
const WEAK_RSSI: i32 = -75;

/// Who can walk in, said where a game is hosted.
pub const ANYONE_HERE: &str = "Anyone on this Wi-Fi can join a game you host.";
/// ...on a phone that can host over Bluetooth too.
pub const ANYONE_HERE_BLUETOOTH: &str = "Anyone on this Wi-Fi can join a game you host. Over Bluetooth, if you turn it on, you choose who.";

pub struct NearbyScreen {
    browser: Option<LanBrowser>,
    rooms: Vec<LanRoom>,
    started: bool,
    /// Holding the multicast lock.
    locked: bool,
    listening: bool,
    t: f32,
    scroll: f32,
    /// Changing the name the others will see.
    keypad: Option<Keypad>,
    /// Bluetooth games in range.
    seen: Vec<BleSeen>,
    scanning: bool,
    scan_error: Option<String>,
    /// On the way to another screen: listen for nothing more.
    leaving: bool,
    /// Screenshots: a radio in this state, and nothing is listened for.
    sample: Option<BleState>,
}

/// One row of the list.
enum Row {
    Wifi(LanRoom),
    Bluetooth(BleSeen),
}

impl Default for NearbyScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl NearbyScreen {
    pub fn new() -> NearbyScreen {
        NearbyScreen { browser: None, rooms: Vec::new(), started: false, locked: false, listening: true, t: 0.0, scroll: 0.0, keypad: None, seen: Vec::new(), scanning: false, scan_error: None, leaving: false, sample: None }
    }

    /// A fixed list (screenshots).
    pub fn sample() -> NearbyScreen {
        let room = |name: &str, code: &str, n: u8, last: u8| LanRoom {
            name: name.into(),
            code: code.into(),
            player_count: n,
            max_players: 8,
            addr: std::net::SocketAddr::from(([192, 168, 1, last], 41000 + last as u16)),
            token: "00".into(),
        };
        NearbyScreen { rooms: vec![room("Mo's race", "KWTQPM", 2, 24), room("Friday race", "HDXNZB", 5, 31), room("Rider's race", "PCRVAS", 1, 40)], started: true, ..NearbyScreen::new() }
    }

    /// Nothing nearby yet (screenshots).
    pub fn empty_sample() -> NearbyScreen {
        NearbyScreen { started: true, ..NearbyScreen::new() }
    }

    /// Wi-Fi and Bluetooth games together (screenshots).
    pub fn bluetooth_sample() -> NearbyScreen {
        let seen = |id: &str, room: [u8; 4], rssi: i32| BleSeen { device_id: id.into(), advert: BleAdvert::new(room, 0), rssi, last_seen: std::time::Instant::now() };
        let mut s = NearbyScreen { sample: Some(BleState::Ready), seen: vec![seen("a", [0x1A, 0x2B, 0, 0], -48), seen("b", [0x7C, 0x03, 0, 0], -80)], ..NearbyScreen::sample() };
        s.rooms.truncate(2);
        s
    }

    /// Nothing nearby, on a phone that has not been asked about Bluetooth (screenshots).
    pub fn bluetooth_permission_sample() -> NearbyScreen {
        NearbyScreen { sample: Some(BleState::NeedsPermission), ..NearbyScreen::empty_sample() }
    }

    fn radio_state(&self, ctx: &Ctx) -> BleState {
        self.sample.unwrap_or_else(|| ctx.radio.state())
    }

    /// Listen for Bluetooth games exactly while the player wants to and the radio can.
    fn scan(&mut self, ctx: &mut Ctx) {
        if self.sample.is_some() {
            return;
        }
        if self.leaving || !ctx.profile.bluetooth_look || ctx.radio.state() != BleState::Ready {
            self.stop_scan(ctx);
            return;
        }
        // A scan that would not start is reported, not tried again every frame.
        if !self.scanning && self.scan_error.is_none() {
            match ctx.radio.start_scan() {
                Ok(()) => self.scanning = true,
                Err(e) => self.scan_error = Some(e),
            }
        }
        if self.scanning {
            self.seen = ctx.radio.seen();
            if let Some(e) = ctx.radio.scan_error() {
                self.stop_scan(ctx);
                self.scan_error = Some(e);
            }
        }
    }

    fn stop_scan(&mut self, ctx: &mut Ctx) {
        if std::mem::take(&mut self.scanning) {
            ctx.radio.stop_scan();
        }
        self.seen.clear();
    }

    fn stop(&mut self, ctx: &mut Ctx) {
        self.leaving = true;
        if self.sample.is_none() {
            self.stop_scan(ctx);
        }
        self.browser = None;
        if self.locked {
            self.locked = false;
            ctx.platform.set_multicast_lock(false);
        }
    }
}

impl Screen for NearbyScreen {
    fn name(&self) -> &'static str {
        "nearby"
    }

    fn on_background(&mut self, ctx: &mut Ctx) {
        feedback::on_background();
        // Release the Wi-Fi multicast lock and the LAN port while away; the list
        // starts again on the next frame back.
        if !self.leaving {
            self.stop(ctx);
            (self.started, self.leaving) = (false, false);
        }
        self.scan_error = None;
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        common::begin(ctx, &mut self.t);
        if let Some(k) = self.keypad.as_mut() {
            k.tick(ctx.dt);
        }
        if !self.started {
            self.started = true;
            ctx.platform.set_multicast_lock(true);
            self.locked = true;
            let net = crate::platform::net_config(ctx.data_dir).lan_only();
            let b = race_session::browse_nearby(&net);
            self.listening = b.is_listening();
            log::info!("nearby: browsing (listening {})", self.listening);
            self.browser = Some(b);
        }
        if let Some(b) = self.browser.as_mut() {
            let rooms = b.poll();
            if rooms.len() != self.rooms.len() {
                log::info!("nearby: {} room(s) in range", rooms.len());
            }
            self.rooms = rooms;
        }
        self.scan(ctx);
        Transition::None
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        feedback::back(ctx);
        if self.keypad.take().is_some() {
            return Transition::None;
        }
        self.stop(ctx);
        Transition::Pop
    }

    fn draw(&mut self, ctx: &mut Ctx, ui: &egui::Context) -> Transition {
        let safe = ctx.viewport.safe;
        let (t, tm) = (self.t, ctx.time as f32);
        let rows: Vec<Row> = self.rooms.iter().cloned().map(Row::Wifi).chain(self.seen.iter().cloned().map(Row::Bluetooth)).collect();
        let radio = self.radio_state(ctx);
        let looking = ctx.profile.bluetooth_look || self.sample.is_some();
        let bt = bluetooth::look_line(radio, looking, self.scan_error.as_deref());
        let anyone = if bt.is_some() { ANYONE_HERE_BLUETOOTH } else { ANYONE_HERE };
        let mut bt_act = None;
        let listening = self.listening;
        let mut join: Option<usize> = None;
        let (mut leave, mut by_code, mut host, mut rename) = (false, false, false, false);
        // The name can be changed here unless it is a My Signet persona's.
        let name = ctx.profile.shown_name().to_string();
        let own_name = ctx.profile.persona.is_none();
        let mut keypad = self.keypad.take();
        let typing = keypad.is_some();
        let mut scroll = self.scroll;
        common::page(ctx.viewport.screen, tm, ui, 0.30, |ui, _| {
            let hd = widgets::header(ui, safe, "Nearby games", widgets::enter(t, 0));
            if hd.back.clicked() {
                leave = true;
            }
            let body = hd.body;
            let portrait = common::Layout::new(safe).portrait;
            let p = ui.painter().clone();
            let btn_h = 46.0;
            let note_h = if portrait && bt.is_some() { 34.0 } else { 22.0 };
            let foot_h = if portrait { note_h + 2.0 * btn_h + S2 } else { btn_h };
            // ── who you are here ──
            // Sideways, the Bluetooth line sits beside the name; upright, under it.
            let beside = bt.is_some() && !portrait;
            let bar = Rect::from_min_size(body.min, vec2(if beside { (body.width() - S2) * 0.44 } else { body.width() }, 46.0));
            widgets::well(&p, bar, 14.0);
            let change_w = if own_name { 92.0 } else { 0.0 };
            let tx = bar.left() + 14.0;
            let room = bar.right() - 14.0 - change_w - S2 - tx;
            p.text(pos2(tx, bar.top() + 13.0), Align2::LEFT_CENTER, "You race as", theme::ui_medium(11.0), theme::TEXT_DIM);
            let size = art::fit_size(&p, &name, theme::title, 19.0, room);
            p.text(pos2(tx, bar.top() + 31.0), Align2::LEFT_CENTER, &name, theme::title(size), theme::TEXT);
            if own_name && widgets::button(ui, Rect::from_min_max(pos2(bar.right() - change_w, bar.top()), bar.max), "nearby-name", &Btn::new("Change").size(15.0)).clicked() {
                rename = true;
            }
            let mut above = bar.bottom();
            if let Some(line) = &bt {
                let r = if beside {
                    Rect::from_min_max(pos2(bar.right() + S2, bar.top()), pos2(body.right(), bar.bottom()))
                } else {
                    above += S2 + STRIP_H;
                    Rect::from_min_max(pos2(body.left(), above - STRIP_H), pos2(body.right(), above))
                };
                bt_act = bluetooth::strip(ui, r, line, "nearby-bluetooth");
            }
            let list = Rect::from_min_max(pos2(body.left(), above + S2), pos2(body.right(), body.bottom() - foot_h - S3));
            // ── the rows ──
            let row_h = 62.0;
            let gap = S2;
            if rows.is_empty() {
                let card = Rect::from_center_size(list.center(), vec2(list.width().min(520.0), list.height().min(150.0)));
                widgets::panel(&p, card, 22.0);
                // radar sweep
                let c = pos2(card.left() + 70.0, card.center().y);
                for k in 0..3 {
                    let ph = ((tm * 0.8 + k as f32 / 3.0) % 1.0).clamp(0.0, 1.0);
                    p.circle_stroke(c, 12.0 + ph * 36.0, Stroke::new(2.0_f32, rgba(0xF7, 0x93, 0x1A, 0.7 * (1.0 - ph))));
                }
                icons::draw(&p, Icon::Nearby, c, 34.0, theme::SAND);
                let tx = card.left() + 130.0;
                let (head, sub) = if listening && bt.as_ref().is_some_and(|l| l.on) {
                    ("Looking for games...", "Be on the same Wi-Fi as a friend, or close to one who hosts with Bluetooth on. Or host a game here.")
                } else if listening {
                    ("Looking for games...", "Both phones need to be on the same Wi-Fi. Ask a friend to host a nearby game, or host one here.")
                } else {
                    ("Can't listen on this network", "Something else is using the Nearby port, or Wi-Fi is off. Check it and come back.")
                };
                let size = art::fit_size(&p, head, theme::title, 22.0, card.right() - tx - 16.0);
                p.text(pos2(tx, card.center().y - 27.0), Align2::LEFT_CENTER, head, theme::title(size), theme::TEXT);
                let g = p.layout(sub.to_string(), theme::ui_medium(12.5), theme::TEXT_DIM, card.right() - 24.0 - tx);
                p.galley(pos2(tx, card.center().y - 7.0), g, theme::TEXT_DIM);
            } else {
                let total = rows.len() as f32 * (row_h + gap);
                let max_scroll = (total - list.height()).max(0.0);
                let drag = ui.interact(list, egui::Id::new("nearby-list"), egui::Sense::drag());
                if drag.dragged() {
                    scroll = (scroll - drag.drag_delta().y).clamp(0.0, max_scroll);
                }
                let clip = p.with_clip_rect(list.expand(4.0));
                // The Join buttons too: a row half off the list never lies over the buttons below.
                let page_clip = ui.clip_rect();
                ui.set_clip_rect(list.expand(4.0).intersect(page_clip));
                for (i, row) in rows.iter().enumerate() {
                    let r = Rect::from_min_size(pos2(list.left(), list.top() + i as f32 * (row_h + gap) - scroll), vec2(list.width(), row_h));
                    if r.bottom() < list.top() || r.top() > list.bottom() {
                        continue;
                    }
                    let e = widgets::enter(t, 1 + i);
                    widgets::staged(ui, e, vec2(0.0, 28.0), |ui, off| {
                        let r = r.translate(off);
                        let full = matches!(row, Row::Wifi(room) if room.player_count >= room.max_players);
                        let resp = ui.interact(r.intersect(list), egui::Id::new(("nearby-row", i)), egui::Sense::click());
                        let (scale, _) = widgets::press_fx(ui, egui::Id::new(("nearby-row", i)), &resp);
                        let rr = Rect::from_center_size(r.center(), r.size() * scale);
                        widgets::panel(&clip, rr, 18.0);
                        let (icon, name, under) = match row {
                            Row::Wifi(room) => (Icon::Nearby, shown_name(&room.name), format!("Wi-Fi  \u{b7}  {}  \u{b7}  {}", online::spaced_code(&room.code), room.addr.ip())),
                            Row::Bluetooth(seen) => (Icon::Bluetooth, online::bluetooth_room_name(seen), if seen.rssi < WEAK_RSSI { "Get closer. The host says who joins.".into() } else { "The host says who joins.".to_string() }),
                        };
                        icons::draw(&clip, icon, pos2(rr.left() + 34.0, rr.center().y), 30.0, theme::SAND);
                        let name_size = art::fit_size(&clip, &name, theme::title, 21.0, rr.width() - if matches!(row, Row::Wifi(_)) { 210.0 } else { 166.0 });
                        clip.text(pos2(rr.left() + 66.0, rr.center().y - 10.0), Align2::LEFT_CENTER, &name, theme::title(name_size), theme::TEXT);
                        let under_size = art::fit_size(&clip, &under, theme::ui_medium, 11.5, rr.width() - if matches!(row, Row::Wifi(_)) { 210.0 } else { 166.0 });
                        clip.text(pos2(rr.left() + 66.0, rr.center().y + 13.0), Align2::LEFT_CENTER, &under, theme::ui_medium(under_size), theme::TEXT_DIM);
                        if let Row::Wifi(room) = row {
                            let count = format!("{}/{}", room.player_count, room.max_players);
                            clip.text(pos2(rr.right() - 100.0, rr.center().y), Align2::RIGHT_CENTER, count, theme::numbers(22.0), if full { theme::LASER } else { theme::GOLD });
                            clip.text(pos2(rr.right() - 100.0, rr.center().y + 17.0), Align2::RIGHT_CENTER, "racers", theme::ui_medium(9.5), theme::TEXT_DIM);
                        }
                        let jb = Rect::from_center_size(pos2(rr.right() - 52.0, rr.center().y), vec2(78.0, 38.0));
                        let b = match row {
                            _ if full => Btn::new("Full").enabled(false),
                            Row::Wifi(_) => Btn::primary("Join"),
                            Row::Bluetooth(_) => Btn::primary("Ask"),
                        };
                        if widgets::button(ui, jb, &format!("nearby-join-{i}"), &b.size(17.0)).clicked() || (resp.clicked() && !full) {
                            join = Some(i);
                        }
                    });
                }
                ui.set_clip_rect(page_clip);
            }
            // ── the foot ──
            let foot = Rect::from_min_max(pos2(body.left(), body.bottom() - foot_h), body.max);
            let (note, host_r, code_r) = if portrait {
                let at = |i: f32| Rect::from_min_size(pos2(foot.left(), foot.top() + note_h + i * (btn_h + S2)), vec2(foot.width(), btn_h));
                (Rect::from_min_size(foot.min, vec2(foot.width(), note_h - 6.0)), at(0.0), at(1.0))
            } else {
                let code_r = Rect::from_min_max(pos2(foot.right() - 170.0, foot.top()), foot.max);
                let host_r = Rect::from_min_max(pos2(code_r.left() - S2 - 230.0, foot.top()), pos2(code_r.left() - S2, foot.bottom()));
                (Rect::from_min_max(foot.min, pos2(host_r.left() - S3, foot.bottom())), host_r, code_r)
            };
            let g = p.layout(anyone.into(), theme::ui_medium(11.5), theme::TEXT_DIM, note.width() - 4.0);
            p.galley(pos2(note.left() + 4.0, note.center().y - g.size().y / 2.0), g, theme::TEXT_DIM);
            if widgets::button(ui, host_r, "nearby-host", &Btn::primary("Host a nearby game").icon(Icon::Host).size(17.0)).clicked() {
                host = true;
            }
            if widgets::button(ui, code_r, "nearby-code", &Btn::new("Join by code").icon(Icon::Join).size(16.0)).clicked() {
                by_code = true;
            }
            if let Some(k) = keypad.as_mut() {
                let mut close = None;
                settings::draw_keypad(ctx, ui, safe, k, &mut close);
                if let Some(done) = close {
                    if done {
                        k.name_into(ctx.profile);
                        ctx.save_profile();
                        feedback::select(ctx);
                    } else {
                        feedback::back(ctx);
                    }
                    keypad = None;
                }
            }
        });
        self.scroll = scroll;
        let _ = art::hash01(0);
        self.keypad = keypad;
        if typing {
            // The keypad covers the page: a tap is for its keys only.
            return Transition::None;
        }
        if rename {
            feedback::tap(ctx);
            self.keypad = Some(Keypad::new(&ctx.profile.name));
            return Transition::None;
        }
        if leave {
            return self.back(ctx);
        }
        if let Some(act) = bt_act.filter(|_| self.sample.is_none()) {
            self.scan_error = None;
            if matches!(act, Do::On | Do::Off) {
                ctx.profile.bluetooth_look = act == Do::On;
                ctx.save_profile();
            }
            bluetooth::ask_phone(ctx, act);
        }
        if by_code {
            feedback::select(ctx);
            self.stop(ctx);
            return Transition::Replace(Box::new(JoinScreen::new()));
        }
        if host {
            feedback::select(ctx);
            self.stop(ctx);
            match OnlineSession::host_nearby(ctx.data_dir, ctx.profile.shown_name(), ctx.profile.character, HostConfig::default()) {
                Ok(s) => {
                    ctx.online.put(s);
                    return Transition::Replace(Box::new(LobbyScreen::new()));
                }
                Err(e) => {
                    // Still here: listen again.
                    (self.started, self.leaving) = (false, false);
                    ctx.say(e);
                    return Transition::None;
                }
            }
        }
        if let Some(i) = join {
            let (name, character) = (ctx.profile.shown_name().to_string(), ctx.profile.character);
            let joined = match rows.get(i) {
                Some(Row::Wifi(room)) => {
                    feedback::select(ctx);
                    OnlineSession::join_nearby(ctx.data_dir, room, &name, character).map(|s| JoinScreen::connecting(s, &shown_name(&room.name)))
                }
                Some(Row::Bluetooth(seen)) if self.sample.is_none() => {
                    feedback::select(ctx);
                    OnlineSession::join_bluetooth(ctx.radio.as_ref(), ctx.data_dir, seen, &name, character).map(|s| JoinScreen::asking(s, &online::bluetooth_room_name(seen)))
                }
                _ => return Transition::None,
            };
            match joined {
                Ok(screen) => {
                    self.stop(ctx);
                    return Transition::Replace(Box::new(screen));
                }
                Err(e) => {
                    // Connecting ends a scan: start it again.
                    if self.sample.is_none() {
                        self.stop_scan(ctx);
                    }
                    ctx.say(e);
                }
            }
        }
        Transition::None
    }
}
