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
    fn room_label(&self) -> String {
        self.advert.room_label()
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

    /// Turn Bluetooth off. Players already in stay; whoever is waiting is told no.
    pub fn stop_bluetooth(&mut self) {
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
