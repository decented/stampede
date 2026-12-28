//! Bluetooth play for the app: the radio, the hosted room's Bluetooth door, and
//! joining a game found over the air. No internet, no Wi-Fi and no sign-in.
//!
//! The room is the same room ([`race_session::HostLink`]: one room, two doors).
//! What is different at this door: the host answers for each person who asks to
//! join, and until then a joiner learns only the room's radio id.

use super::{OnlineSession, SharedHost};
use crate::platform::ble::{Ble, BleAdvert, BleSeen, BleState};
use race_session::host::HOST_NO_ANSWER;
use race_session::{BluetoothStatus, HostAuthority, PeerKey, PendingJoiner, Radio};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// All anyone in range learns of a room: "Bluetooth game 1A2B".
fn room_name(advert: &BleAdvert) -> String {
    format!("Bluetooth game {}", advert.room_label())
}

pub fn bluetooth_room_name(seen: &BleSeen) -> String {
    room_name(&seen.advert)
}

/// The door's radio as the session crate sees it.
struct BleRadio {
    ble: Arc<dyn Ble>,
    advert: BleAdvert,
}

impl Radio for BleRadio {
    fn stop_advertising(&self) {
        self.ble.stop_advertising();
    }
    fn advertising_error(&self) -> Option<String> {
        self.ble.advertising_error()
    }
    fn has_ended(&self) -> bool {
        self.ble.advertising_ended()
    }
    fn room_label(&self) -> String {
        self.advert.room_label()
    }
}

/// A door that lasted this long worked.
const STEADY: Duration = Duration::from_secs(10);
/// A door that ended by itself opens again no sooner than this after it opened,
const REOPEN: Duration = Duration::from_secs(2);
/// and after this many short-lived ones in a row it takes a tap.
const REOPEN_MOST: u8 = 3;
const KEEPS_STOPPING: &str = "Bluetooth keeps stopping on this phone.";

/// Keeps a hosted room's Bluetooth door as the host wants it, as far as the
/// radio can, whatever screen is on top and in the background. It never asks
/// the phone for anything: that takes a tap.
#[derive(Default)]
pub(super) struct Upkeep {
    radio: Option<Arc<dyn Ble>>,
    want: bool,
    /// Why the door did not open. It is tried again after a tap, or once the
    /// radio has been off.
    error: Option<String>,
    /// When the door that should be open now was opened.
    opened: Option<Instant>,
    /// Doors in a row that ended soon, with the radio on all along.
    short: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Stay,
    Close,
    Open,
}

impl Upkeep {
    fn step(&mut self, door: &BluetoothStatus, radio_on: bool, may_open: bool, now: Instant) -> Step {
        if !radio_on {
            // What went wrong went wrong with the radio as it was.
            (self.error, self.opened, self.short) = (None, None, 0);
            return if *door == BluetoothStatus::Off { Step::Stay } else { Step::Close };
        }
        let age = self.opened.map(|at| now.saturating_duration_since(at));
        match door {
            BluetoothStatus::On { .. } if age.is_some_and(|age| age >= STEADY) => self.short = 0,
            BluetoothStatus::Off if self.want && self.error.is_none() && may_open => match age {
                Some(age) if age < REOPEN => {}
                Some(_) if self.short >= REOPEN_MOST => self.error = Some(KEEPS_STOPPING.into()),
                Some(_) => {
                    self.short += 1;
                    return Step::Open;
                }
                None => return Step::Open,
            },
            _ => {}
        }
        Step::Stay
    }
}

impl OnlineSession {
    /// Open this room's Bluetooth door on `radio`: players in range see it on
    /// Nearby, and each waits in [`Self::pending_joiners`] for a yes or no.
    pub fn start_bluetooth(&mut self, radio: Arc<dyn Ble>) -> Result<(), String> {
        let (Some(SharedHost(link)), Some(mig), Some(_)) = (self.link.as_ref(), self.mig.as_ref(), self.host.as_ref()) else {
            return Err("Only the phone that opened the room can turn Bluetooth on.".into());
        };
        match radio.state() {
            BleState::Ready => {}
            BleState::Unsupported => return Err("This device can't play over Bluetooth.".into()),
            BleState::Off => return Err("Bluetooth is off.".into()),
            BleState::NeedsPermission | BleState::PermissionDenied => return Err("Stampede needs the Bluetooth permission.".into()),
        }
        link.may_open_bluetooth()?;
        let advert = BleAdvert::new(race_session::random_room_id(), 0);
        let links = radio.start_advertising(advert)?;
        let mut door = race_session::host_virtual_room(&mig.cfg, &mig.identity, &room_name(&advert), links);
        door.set_nearby_guests(true);
        link.open_bluetooth(Box::new(door), Box::new(BleRadio { ble: radio, advert }))?;
        log::info!("online: Bluetooth on, room {}", advert.room_label());
        Ok(())
    }

    /// Whether the host wants Bluetooth on, and the radio to use. The room sees
    /// to it from then on, in every [`Self::pump`].
    pub fn keep_bluetooth(&mut self, radio: Arc<dyn Ble>, want: bool) {
        self.bt.radio = Some(radio);
        self.bt.want = want;
    }

    /// Why the door would not open, if it was tried.
    pub fn bluetooth_error(&self) -> Option<&str> {
        self.bt.error.as_deref()
    }

    pub(super) fn bluetooth_upkeep(&mut self) {
        let Some(radio) = self.bt.radio.clone().filter(|_| self.host.is_some()) else { return };
        let (door, may_open) = (self.bluetooth(), self.may_have_bluetooth() && self.room_ready());
        match self.bt.step(&door, radio.state() == BleState::Ready, may_open, Instant::now()) {
            Step::Stay => {}
            Step::Close => self.close_bluetooth(),
            Step::Open => match self.start_bluetooth(radio) {
                Ok(()) => self.bt.opened = Some(Instant::now()),
                Err(why) => self.bt.error = Some(why),
            },
        }
    }

    /// Turn Bluetooth off, until the host wants it on again. Players already in
    /// stay; whoever is waiting is told no.
    pub fn stop_bluetooth(&mut self) {
        self.bt = Upkeep::default();
        self.close_bluetooth();
    }

    fn close_bluetooth(&mut self) {
        if let Some(host) = self.host.as_mut() {
            host.drop_waiting(HOST_NO_ANSWER);
        }
        if let Some(SharedHost(link)) = &self.link {
            link.close_bluetooth();
        }
    }

    pub fn bluetooth(&self) -> BluetoothStatus {
        self.link.as_ref().map_or(BluetoothStatus::Off, |l| l.0.bluetooth())
    }

    /// Whether this room could have Bluetooth on now: hosted here on a network,
    /// and neither protected nor about to be.
    pub fn may_have_bluetooth(&self) -> bool {
        self.host.is_some() && self.link.as_ref().is_some_and(|l| !l.0.bluetooth_locked())
    }

    /// The players here who joined by Bluetooth.
    pub fn bluetooth_players(&self) -> usize {
        self.authority().map_or(0, HostAuthority::bluetooth_players)
    }

    /// Who is asking to join by Bluetooth, longest wait first.
    pub fn pending_joiners(&self) -> &[PendingJoiner] {
        self.host.as_ref().map_or(&[], HostAuthority::pending_joiners)
    }

    /// Whether the waiting `peer` showed a valid My Signet approval.
    pub fn pending_signed_in(&self, peer: PeerKey) -> bool {
        self.host.as_ref().is_some_and(|h| h.pending_signed_in(peer))
    }

    pub fn accept(&mut self, peer: PeerKey) -> bool {
        self.host.as_mut().is_some_and(|h| h.accept_pending(peer))
    }

    pub fn decline(&mut self, peer: PeerKey) -> bool {
        self.host.as_mut().is_some_and(|h| h.decline_pending(peer))
    }

    /// Why this room can't be protected as it is: someone here, or waiting,
    /// came by Bluetooth (the session's own words, see `migration::plain_reason`).
    pub fn bluetooth_blocks_backup(&self) -> Option<String> {
        let host = self.host.as_ref()?;
        let seated = self.me.lobby().into_iter().flat_map(|l| &l.seats).find(|s| {
            !s.bot && host.peer_of_seat(s.id).is_some_and(race_session::is_bluetooth_peer)
        });
        let name = seated.map(|s| s.name.as_str()).or((!host.pending_joiners().is_empty()).then_some("a joiner"))?;
        Some(format!("Arming is refused while Bluetooth players are in the room ({name})."))
    }

    /// The Bluetooth door is shut, and stays shut, from the moment a backup is
    /// asked for until the room is ordinary again.
    pub(super) fn lock_bluetooth_while_armed(&mut self) {
        let Some(SharedHost(link)) = &self.link else { return };
        let lock = !matches!(self.role, super::Role::Plain);
        if lock != link.bluetooth_locked() {
            if let Some(host) = self.host.as_mut().filter(|_| lock) {
                host.drop_waiting(HOST_NO_ANSWER);
            }
            link.lock_bluetooth(lock);
            self.bt.opened = None;
        }
    }

    /// Ask to join a Bluetooth game `radio` has heard: no sign-in and no
    /// connection but this one. The player waits ([`race_session::ClientPhase::Waiting`])
    /// until its host says yes.
    pub fn join_bluetooth(radio: &dyn Ble, data_dir: &Path, seen: &BleSeen, name: &str, character: u8) -> Result<OnlineSession, String> {
        let net = crate::platform::net_config(data_dir).lan_only();
        let id = crate::account::identity_for_nearby(&net.data_dir)?;
        let link = radio.connect(&seen.device_id)?;
        log::info!("online: asking to join Bluetooth room {}", seen.advert.room_label());
        let link = race_session::join_virtual(&net, &id, link);
        let mut s = Self::network_client(net, id, link, "", None, name, character);
        s.nearby = true;
        s.autopilot = Self::dev_autopilot(data_dir);
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> BluetoothStatus {
        BluetoothStatus::On { room: "1A2B".into() }
    }

    fn wanted() -> (Upkeep, Instant) {
        (Upkeep { want: true, ..Default::default() }, Instant::now())
    }

    #[test]
    fn a_radio_that_keeps_stopping_is_tried_a_few_times_and_then_said_plainly() {
        let (mut up, mut now) = wanted();
        assert_eq!(up.step(&BluetoothStatus::Off, true, true, now), Step::Open);
        for _ in 0..REOPEN_MOST {
            up.opened = Some(now);
            assert_eq!(up.step(&on(), true, true, now), Step::Stay);
            assert_eq!(up.step(&BluetoothStatus::Off, true, true, now + REOPEN / 2), Step::Stay, "not at once");
            now += REOPEN;
            assert_eq!(up.step(&BluetoothStatus::Off, true, true, now), Step::Open);
        }
        up.opened = Some(now);
        now += REOPEN;
        assert_eq!(up.step(&BluetoothStatus::Off, true, true, now), Step::Stay);
        assert_eq!(up.error.as_deref(), Some(KEEPS_STOPPING));
        assert_eq!(up.step(&BluetoothStatus::Off, true, true, now + STEADY), Step::Stay, "it takes a tap");
        // ...or the radio going off and on, which is a new start.
        assert_eq!(up.step(&BluetoothStatus::Off, false, true, now), Step::Stay);
        assert_eq!(up.step(&BluetoothStatus::Off, true, true, now), Step::Open);
    }

    #[test]
    fn a_door_that_worked_for_a_while_does_not_count_against_the_radio() {
        let (mut up, mut now) = wanted();
        for _ in 0..10 {
            up.opened = Some(now);
            now += STEADY;
            assert_eq!(up.step(&on(), true, true, now), Step::Stay);
            assert_eq!(up.step(&BluetoothStatus::Off, true, true, now), Step::Open);
        }
    }

    #[test]
    fn it_opens_nothing_unwanted_or_not_allowed_and_closes_what_the_radio_dropped() {
        let (mut up, now) = wanted();
        assert_eq!(up.step(&BluetoothStatus::Off, true, false, now), Step::Stay);
        assert_eq!(up.step(&on(), false, true, now), Step::Close);
        assert_eq!(up.step(&BluetoothStatus::Failed("no".into()), false, true, now), Step::Close);
        assert_eq!(up.step(&BluetoothStatus::Failed("no".into()), true, true, now), Step::Stay, "that takes a tap");
        up.want = false;
        assert_eq!(up.step(&BluetoothStatus::Off, true, true, now), Step::Stay);
    }
}
