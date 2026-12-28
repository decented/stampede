//! My Signet: signing in, and approving online play. Reached from something
//! online, or from Settings. Nothing else in the game needs it, so from an
//! online action there is always a way on to a game on the same Wi-Fi.

use super::{common, Ctx, Screen, Transition};
use crate::online::OnlineSession;
use crate::ui::{feedback, theme, widgets::{self, Btn}};
use egui::{pos2, vec2, Rect};
use race_core::CustomTrack;

/// The way on without an account, under the sign-in button.
pub const PLAY_NEARBY: &str = "Play nearby without signing in";
const BUTTON_H: f32 = 44.0;

pub struct AccountScreen {
    /// On the way to something online (else the account page).
    online: bool,
    /// What opens once online play is approved (else back to the screen below).
    next: Option<Box<dyn Screen>>,
    /// The track being hosted: playing nearby instead hosts the same one.
    track: Option<Box<CustomTrack>>,
    t: f32,
    confirm_signout: bool,
}

impl AccountScreen {
    pub fn online(next: Option<Box<dyn Screen>>) -> Self { Self { online: true, next, track: None, t: 0.0, confirm_signout: false } }
    /// The account page: sign in, or see and leave the persona signed in.
    pub fn manage() -> Self { Self { online: false, ..Self::online(None) } }

    /// Play on the same Wi-Fi instead: the room this was for, or the list.
    fn play_nearby(&mut self, ctx: &mut Ctx) -> Transition {
        feedback::select(ctx);
        let Some(track) = self.track.as_deref() else {
            return Transition::Replace(Box::new(super::nearby::NearbyScreen::new()));
        };
        match OnlineSession::host_nearby_custom(ctx.data_dir, ctx.profile.shown_name(), ctx.profile.character, track) {
            Ok(s) => {
                ctx.online.put(s);
                Transition::Replace(Box::new(super::lobby::LobbyScreen::new()))
            }
            Err(e) => { ctx.say(e); Transition::None }
        }
    }
}

impl Screen for AccountScreen {
    fn name(&self) -> &'static str { if self.online { "play_online" } else { "signin" } }
    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        common::begin(ctx, &mut self.t);
        if self.online && ctx.account.as_ref().is_some_and(|a| a.online_allowed()) {
            return self.next.take().map_or(Transition::Pop, Transition::Replace);
        }
        Transition::None
    }
    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        if let Some(account) = ctx.account.as_mut() {
            if account.busy() && !account.signing_out() { account.cancel(); }
        }
        Transition::Pop
    }
    fn draw(&mut self, ctx: &mut Ctx, egui: &egui::Context) -> Transition {
        let safe = ctx.viewport.safe;
        let mut out = Transition::None;
        common::page(ctx.viewport.screen, ctx.time as f32, egui, 0.1, |ui, _| {
            let signed_in = ctx.account.as_ref().is_some_and(|a| a.signed_in());
            let title = if self.online { "Play online" } else if signed_in { "My Signet account" } else { "Sign in with My Signet" };
            let hd = widgets::header(ui, safe, title, widgets::enter(self.t, 0));
            if hd.back.clicked() { out = self.back(ctx); }
            let body = hd.body;
            let card = Rect::from_center_size(body.center(), vec2(body.width().min(610.0), body.height()));
            let p = ui.painter().clone();
            let persona;
            let copy = if !signed_in {
                "Online play needs a My Signet login. Choose your persona in My Signet, approve the sign-in and come back here. Your secret key stays in My Signet. Racing solo and with friends on the same Wi-Fi needs no login."
            } else if self.online {
                "Other racers will know your My Signet persona plays Stampede. My Signet approves online play; a dependant's guardian answers on their own phone. Racing solo or nearby needs none of this."
            } else {
                let name = ctx.account.as_ref().and_then(|a| a.name()).unwrap_or_else(|| "your persona".into());
                let allowed = ctx.account.as_ref().is_some_and(|a| a.online_allowed());
                persona = format!("Signed in as {name}. {} Sign out to choose another persona. Signing out ends your room.", if allowed { "Online play is approved." } else { "Ask My Signet before playing online." });
                persona.as_str()
            };
            let g = p.layout(copy.into(), theme::ui_medium(17.0), theme::TEXT, card.width() - 32.0);
            let message = ctx.account.as_ref().map(|a| a.message.as_str()).unwrap_or("");
            let status = p.layout(message.into(), theme::ui_medium(14.0), theme::SAND, card.width() - 32.0);
            // On a panel: the sun behind the page would wash the words out.
            let text_h = 24.0 + g.size().y + if message.is_empty() { 0.0 } else { 8.0 + status.size().y };
            widgets::panel(&p, Rect::from_min_size(card.min, vec2(card.width(), text_h)), 18.0);
            let status_at = card.min + vec2(16.0, 20.0 + g.size().y);
            p.galley(card.min + vec2(16.0, 12.0), g, theme::TEXT);
            p.galley(status_at, status, theme::SAND);
            let busy = ctx.account.as_ref().is_some_and(|a| a.busy());
            let link_ready = ctx.account.as_ref().is_some_and(|a| a.link_ready);
            let label = if busy && link_ready { "Open My Signet" } else if busy { "Connecting…" } else if signed_in { "Ask My Signet" } else { "Sign in with My Signet" };
            // Two rows of the same size: neither is a footnote to the other.
            let row = |i: f32| Rect::from_center_size(pos2(card.center().x, card.bottom() - BUTTON_H / 2.0 - i * (BUTTON_H + 10.0)), vec2(card.width().min(340.0), BUTTON_H));
            let rect = row(1.0);
            if widgets::button(ui, rect, "signet-action", &Btn::primary(label).enabled(!busy || link_ready)).clicked() {
                if let Some(account) = ctx.account.as_mut() {
                    if busy { account.reopen(); } else if signed_in { account.ask_online(); } else { account.sign_in(); }
                }
            }
            if busy {
                if widgets::button(ui, row(0.0), "signet-cancel", &Btn::new("Cancel")).clicked() {
                    if let Some(account) = ctx.account.as_mut() { account.cancel(); }
                }
            } else if self.online {
                if widgets::button(ui, row(0.0), "play-nearby", &Btn::new(PLAY_NEARBY).size(17.0)).clicked() { out = self.play_nearby(ctx); }
            } else if signed_in {
                let label = if self.confirm_signout { "Confirm sign out" } else { "Sign out" };
                if widgets::button(ui, row(0.0), "signet-signout", &Btn::new(label)).clicked() {
                    if self.confirm_signout {
                        self.confirm_signout = false;
                        ctx.online.leave();
                        if let Some(account) = ctx.account.as_mut() { account.sign_out(); }
                    } else { self.confirm_signout = true; }
                }
            }
        });
        out
    }
}

/// Whether something online has to wait for My Signet.
pub fn needs_sign_in(ctx: &Ctx) -> bool {
    ctx.account.as_ref().is_some_and(|a| !a.online_allowed())
}

/// A tap to host online or use an invite keeps its screen underneath while
/// approval is requested.
pub fn gate(ctx: &Ctx) -> Option<Transition> {
    needs_sign_in(ctx).then(|| Transition::Push(Box::new(AccountScreen::online(None))))
}

/// As [`gate`], for a room on `track`.
pub fn gate_track(ctx: &Ctx, track: &CustomTrack) -> Option<Transition> {
    needs_sign_in(ctx).then(|| Transition::Push(Box::new(AccountScreen { track: Some(Box::new(track.clone())), ..AccountScreen::online(None) })))
}
