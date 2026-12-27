//! Bluetooth on the screens: the one-line strip Nearby and the host's lobby
//! show (what the radio is doing, and the one thing the player can do about
//! it), and the card that asks a host about someone who wants to join.
//!
//! Nothing here asks the phone for permission, or uses its radio, before the
//! player taps something that needs it. A device without Bluetooth games shows none of it.

use super::Ctx;
use crate::platform::ble::{Ble, BleState};
use crate::ui::art;
use crate::ui::icons::{self, Icon};
use crate::ui::widgets::{self, Btn, S2};
use crate::ui::{feedback, theme};
use egui::{pos2, vec2, Align2, Rect, Stroke, Ui};
use race_session::BluetoothStatus;

/// Height of the strip.
pub const STRIP_H: f32 = 42.0;
/// Height of the question about a joiner.
pub const ASK_H: f32 = 112.0;
/// A card this new does not take a tap: it was meant for what was there before.
const ASK_GUARD_SECS: f32 = 0.5;

/// Can this device play over Bluetooth at all?
pub fn available(radio: &dyn Ble) -> bool {
    radio.state() != BleState::Unsupported
}

/// What a tap on the strip asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    On,
    Off,
    Allow,
    Settings,
    SwitchOn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// Bluetooth is working now.
    pub on: bool,
    pub tap: Option<(&'static str, Do)>,
}

fn line(text: impl Into<String>, on: bool, tap: impl Into<Option<(&'static str, Do)>>) -> Line {
    Line { text: text.into(), on, tap: tap.into() }
}

/// The radio is wanted and not ready: why, and what to do.
fn not_ready(state: BleState) -> Option<Line> {
    match state {
        BleState::NeedsPermission => Some(line("Stampede needs your permission to use Bluetooth.", false, ("Allow", Do::Allow))),
        BleState::PermissionDenied => Some(line("Bluetooth is blocked for Stampede in the phone's settings.", false, ("Settings", Do::Settings))),
        BleState::Off => Some(line("This phone's Bluetooth is off.", false, ("Switch on", Do::SwitchOn))),
        BleState::Ready | BleState::Unsupported => None,
    }
}

/// The host's strip. `None` on a device with no Bluetooth games.
pub fn host_line(door: &BluetoothStatus, state: BleState, want: bool, error: Option<&str>) -> Option<Line> {
    if state == BleState::Unsupported {
        return None;
    }
    if !want {
        return Some(line("Bluetooth is off. Turn it on for phones with no Wi-Fi.", false, ("Turn on", Do::On)));
    }
    if let BluetoothStatus::On { room } = door {
        return Some(line(format!("Bluetooth is on: game {room}. You choose who joins."), true, ("Turn off", Do::Off)));
    }
    if let Some(l) = not_ready(state) {
        return Some(l);
    }
    Some(match (door, error) {
        (BluetoothStatus::Failed(why), _) => line(why.clone(), false, ("Try again", Do::On)),
        (_, Some(why)) => line(why, false, ("Try again", Do::On)),
        _ => line("Turning Bluetooth on...", false, None),
    })
}

/// Nearby's strip. `None` on a device with no Bluetooth games.
pub fn look_line(state: BleState, looking: bool, error: Option<&str>) -> Option<Line> {
    if state == BleState::Unsupported {
        return None;
    }
    if !looking {
        return Some(line("No Wi-Fi? Look for Bluetooth games close by.", false, ("Look", Do::On)));
    }
    not_ready(state).or_else(|| {
        Some(match error {
            Some(why) => line(why, false, ("Try again", Do::On)),
            None => line("Looking for Bluetooth games too. Stay close to the host.", true, ("Stop", Do::Off)),
        })
    })
}

/// Draw the strip; what was tapped.
pub fn strip(ui: &mut Ui, r: Rect, l: &Line, salt: &str) -> Option<Do> {
    let p = ui.painter().clone();
    widgets::well(&p, r, 14.0);
    icons::draw(&p, Icon::Bluetooth, pos2(r.left() + 20.0, r.center().y), 21.0, if l.on { theme::MINT } else { theme::SAND });
    let bw = if l.tap.is_some() { 92.0 } else { 0.0 };
    let g = p.layout(l.text.clone(), theme::ui_medium(11.5), theme::TEXT, r.width() - 38.0 - bw - 10.0);
    p.galley(pos2(r.left() + 38.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
    let (label, act) = l.tap?;
    let b = Rect::from_min_max(pos2(r.right() - bw, r.top()), r.max);
    widgets::button(ui, b, salt, &Btn::new(label).size(14.0)).clicked().then_some(act)
}

/// Do what needs the phone: a permission question, its settings, its radio.
pub fn ask_phone(ctx: &mut Ctx, act: Do) {
    feedback::select(ctx);
    match act {
        Do::Allow => ctx.radio.request_permission(),
        Do::Settings => ctx.radio.open_settings(),
        Do::SwitchOn => ctx.radio.request_enable(),
        // The player has just asked for Bluetooth: what it needs is asked for now.
        Do::On => match ctx.radio.state() {
            BleState::NeedsPermission => ctx.radio.request_permission(),
            BleState::Off => ctx.radio.request_enable(),
            _ => {}
        },
        Do::Off => {}
    }
}

/// Someone at the Bluetooth door, as the card shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asking {
    pub peer: race_session::PeerKey,
    pub name: String,
    pub signed_in: bool,
    /// Others waiting behind them.
    pub more: usize,
}

/// "Mo wants to join": yes or no. `age` is how long this card has been up.
pub fn ask_card(ui: &mut Ui, r: Rect, a: &Asking, age: f32, time: f32) -> Option<bool> {
    let p = ui.painter().clone();
    widgets::panel_solid(&p, r, 18.0);
    let pulse = 0.55 + 0.45 * (0.5 + 0.5 * (time * 4.0).sin());
    p.rect_stroke(r, 18.0, Stroke::new(2.0_f32, theme::GOLD.gamma_multiply(pulse)), egui::StrokeKind::Inside);
    icons::draw(&p, Icon::Bluetooth, pos2(r.left() + 24.0, r.top() + 27.0), 25.0, theme::GOLD);
    let tx = r.left() + 46.0;
    let right = r.right() - 14.0 - if a.more > 0 { 66.0 } else { 0.0 };
    let who = format!("{} wants to join", a.name);
    let size = art::fit_size(&p, &who, theme::title, 20.0, right - tx);
    p.text(pos2(tx, r.top() + 19.0), Align2::LEFT_CENTER, who, theme::title(size), theme::TEXT);
    let (said, col) = if a.signed_in { ("by Bluetooth, signed in with My Signet", theme::MINT) } else { ("by Bluetooth, not signed in", theme::TEXT_DIM) };
    p.text(pos2(tx, r.top() + 40.0), Align2::LEFT_CENTER, said, theme::ui_medium(11.5), col);
    if a.more > 0 {
        widgets::pill(&p, pos2(r.right() - 42.0, r.top() + 20.0), &format!("+{} more", a.more), theme::ACCENT, theme::OUTLINE, 10.5);
    }
    let bw = (r.width() - 28.0 - S2) / 2.0;
    let b = |i: f32| Rect::from_min_size(pos2(r.left() + 14.0 + i * (bw + S2), r.bottom() - 12.0 - 42.0), vec2(bw, 42.0));
    let no = widgets::button(ui, b(0.0), "bluetooth-decline", &Btn::new("Decline").size(17.0)).clicked();
    let yes = widgets::button(ui, b(1.0), "bluetooth-accept", &Btn::primary("Accept").size(17.0)).clicked();
    (age >= ASK_GUARD_SECS && (yes || no)).then_some(yes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strips_say_what_stands_in_the_way_and_offer_the_way_past_it() {
        let off = BluetoothStatus::Off;
        let tap = |l: Option<Line>| l.and_then(|l| l.tap).map(|t| t.1);
        assert_eq!(host_line(&off, BleState::Unsupported, true, None), None);
        assert_eq!(look_line(BleState::Unsupported, true, None), None);
        for state in [BleState::NeedsPermission, BleState::PermissionDenied, BleState::Off, BleState::Ready] {
            // Until the player asks, only the offer: not a word about permissions.
            assert_eq!(tap(host_line(&off, state, false, None)), Some(Do::On));
            assert_eq!(tap(look_line(state, false, None)), Some(Do::On));
        }
        for (state, act) in [(BleState::NeedsPermission, Do::Allow), (BleState::PermissionDenied, Do::Settings), (BleState::Off, Do::SwitchOn)] {
            assert_eq!(tap(host_line(&off, state, true, None)), Some(act));
            assert_eq!(tap(look_line(state, true, None)), Some(act));
        }
        let on = BluetoothStatus::On { room: "1A2B".into() };
        let l = host_line(&on, BleState::Ready, true, None).unwrap();
        assert!(l.on && l.text.contains("1A2B") && l.tap == Some(("Turn off", Do::Off)));
        assert!(look_line(BleState::Ready, true, None).unwrap().on);
        let failed = BluetoothStatus::Failed("No room on the radio.".into());
        for l in [
            host_line(&failed, BleState::Ready, true, None),
            host_line(&off, BleState::Ready, true, Some("No room on the radio.")),
            look_line(BleState::Ready, true, Some("No room on the radio.")),
        ] {
            assert_eq!(l, Some(line("No room on the radio.", false, ("Try again", Do::On))));
        }
    }
}
