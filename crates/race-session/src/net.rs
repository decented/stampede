//! [`HostTransport`] / [`ClientTransport`] over `decented-net` (QUIC), plus the
//! three ways in: host a room (online code and Nearby beacon at once), join by
//! room code, join a room found on the LAN.
//!
//! ```ignore
//! let net = race_session::net_config(data_dir);          // app tag "stampede"
//! let id = race_session::load_identity(&net.data_dir)?;
//! let host = race_session::net::host_room(&net, &id, "Friday race"); // code via host.code()
//! let client = race_session::net::join_code(&net, &id, "ABCDEF");
//! let mut browser = race_session::net::browse_nearby(&net);            // browser.poll() -> Vec<LanRoom>
//! let client = race_session::net::join_nearby(&net, &id, &room);
//! ```
//!
//! Playing online needs a My Signet approval on both sides; playing nearby
//! does not. Who counts as nearby is never the joiner's word: the host goes by
//! the admission token the joiner proved (or by being a virtual host itself),
//! the joiner by how it dialled. See [`QuicHost::set_nearby_guests`].

use std::path::Path;
use std::time::Instant;

pub use decented_net::{Admission, InviteId};
use decented_net::{
    Bytes, ClientEvent, ClientHandle, DisconnectReason, FailReason, HostEvent, HostHandle,
    Identity, JoinStage, LanBrowser, LanRoom, NetConfig, PathKind, PeerId, RoomInfo,
};

use crate::proto::{decode, encode, shown_name, ToClient, ToHost};
use crate::transport::{
    ClientNetEvent, ClientTransport, HostIdentity, HostNetEvent, HostProof, HostTransport, LinkPath, LinkStats, PeerKey,
};
use crate::waiting::{LetGo, Waiting, HELLO, MAX_SILENT};

/// The app tag that namespaces Stampede's room codes, QUIC ALPN and LAN beacon.
pub const APP_TAG: &str = "stampede";

/// Network settings for Stampede with the data dir where the identity key lives.
pub fn net_config(data_dir: impl AsRef<Path>) -> NetConfig {
    let mut net = NetConfig::new(data_dir.as_ref(), APP_TAG);
    // Each racer gets one current snapshot at a time. Inputs also repeat
    // recent samples. Prefer fresh state if either direction falls behind.
    net.lossy_send_queue_bytes = 3072;
    net
}

/// This install's network identity (created on first use, stored in `data_dir`).
pub fn load_identity(data_dir: impl AsRef<Path>) -> Result<Identity, String> {
    Identity::load_or_create(data_dir.as_ref())
}

/// Start hosting a room. The same room is reachable by its room code online
/// and shows up to Nearby browsers on the LAN. Read the code from
/// [`QuicHost::code`] once `is_ready()`. Whoever connects and does not ask to
/// play is let go again (see [`crate::waiting`]).
pub fn host_room(cfg: &NetConfig, id: &Identity, room_name: &str) -> QuicHost {
    let room = RoomInfo { name: room_name.chars().take(24).collect(), max_players: crate::proto::MAX_SEATS as u8 };
    QuicHost { waiting: Some(Waiting::new(places(cfg))), says_full: cfg.host_has_player, ..QuicHost::new(decented_net::host(cfg, id, room)) }
}

/// Host a room over virtual links (Bluetooth), with no socket of its own. The
/// listener is known to be virtual because it was made here, so everyone who
/// reaches it is nearby. As for any room, guests are let in only after
/// [`QuicHost::set_nearby_guests`].
///
/// Anyone in radio range gets this host's welcome before the player has said
/// yes to them, so the welcome gives nothing away: it is signed by a door key
/// made for this opening, carries no approval, and names the room `room_name`,
/// which must be the radio id and never the host's name. The lasting key and
/// the approval follow in a [`HostProof`] once the joiner is let in.
pub fn host_virtual_room(cfg: &NetConfig, id: &Identity, room_name: &str, links: decented_net::VirtualLinkReceiver) -> QuicHost {
    // More links than seats: silent and waiting peers (both are
    // limited) never fill the door against someone who may still be let in.
    let links_max = (crate::proto::MAX_SEATS + crate::host::MAX_PENDING + 4 * MAX_SILENT) as u8;
    let room = RoomInfo { name: room_name.chars().take(24).collect(), max_players: links_max };
    let cfg = bluetooth_door(cfg, links_max);
    let handle = decented_net::host_virtual(&cfg, id, room, links);
    let proof = handle.door_key().map(|door| prove_host(id, &door));
    let waiting = Waiting::new(usize::from(links_max) - usize::from(cfg.host_has_player)).at_most(MAX_SILENT);
    QuicHost { proof, waiting: Some(waiting), ..QuicHost::over_radio(handle) }
}

/// `cfg` for a Bluetooth door. Fray leaves the approval out of any welcome
/// signed by a door key; it is withheld here as well, whatever `cfg` says, so
/// that neither guard rests on the other.
fn bluetooth_door(cfg: &NetConfig, links_max: u8) -> NetConfig {
    NetConfig { lossy_send_queue_bytes: BLUETOOTH_LOSSY_QUEUE, max_room_players: links_max, virtual_door_key: true, withhold_host_attestation: Some(true), ..cfg.clone() }.lan_only()
}

/// A fresh id for a Bluetooth room, shown as "1A2B" to anyone in range.
pub fn random_room_id() -> [u8; 4] {
    let mut id = [0u8; 4];
    let _ = getrandom::fill(&mut id);
    id
}

/// Lossy bytes held for a Bluetooth peer: one full snapshot, two small ones. On a slow link an old
/// one waiting only delays the new one behind it.
const BLUETOOTH_LOSSY_QUEUE: usize = 2048;

/// Domain separator of a host's signature over its Bluetooth door key.
const HOST_KEY_DOMAIN: &[u8] = b"stampede-host-key-v1";

/// What a host's lasting key signs to say that `door`, the key that signed a
/// Bluetooth welcome, is its own: `SHA-256(domain, door, key)`.
pub fn host_key_digest(door: &[u8; 32], key: &[u8; 32]) -> [u8; 32] {
    use nostr::hashes::{sha256, Hash, HashEngine};
    let mut engine = sha256::Hash::engine();
    engine.input(HOST_KEY_DOMAIN);
    engine.input(door);
    engine.input(key);
    sha256::Hash::from_engine(engine).to_byte_array()
}

fn prove_host(id: &Identity, door: &[u8; 32]) -> HostProof {
    let key = id.pubkey().to_bytes();
    let sig = id.keys().sign_schnorr(host_key_digest(door, &key));
    HostProof { key, sig: sig.to_bytes(), attestation: id.attestation().map(str::to_string) }
}

fn proves_host(door: &[u8; 32], key: &[u8; 32], sig: &[u8; 64]) -> bool {
    use nostr::secp256k1::{schnorr::Signature, Message, XOnlyPublicKey};
    let (Ok(key_point), Ok(sig)) = (XOnlyPublicKey::from_slice(key), Signature::from_slice(sig)) else { return false };
    nostr::SECP256K1.verify_schnorr(&sig, &Message::from_digest(host_key_digest(door, key)), &key_point).is_ok()
}

/// How many connections a room takes: the host's own player needs none.
fn places(cfg: &NetConfig) -> usize {
    crate::proto::MAX_SEATS.min(cfg.max_room_players as usize) - usize::from(cfg.host_has_player)
}

/// Join by room code (online, through the relays).
pub fn join_code(cfg: &NetConfig, id: &Identity, code: &str) -> QuicClient {
    QuicClient::new(decented_net::join(cfg, id, code))
}

/// Join a room found by [`browse_nearby`]. Only its own address on this
/// network is dialled, with no relay or other internet connection whatever
/// `cfg` says, and the host may be a guest (not signed in).
pub fn join_nearby(cfg: &NetConfig, id: &Identity, room: &LanRoom) -> QuicClient {
    QuicClient { nearby: true, ..QuicClient::new(decented_net::join_lan(&cfg.clone().lan_only(), id, room)) }
}

/// Join a host over a virtual link (Bluetooth) this phone opened. As
/// [`join_nearby`], the host may be a guest. Until it lets us in the host is a
/// stranger: see [`BluetoothDoor`].
pub fn join_virtual(cfg: &NetConfig, id: &Identity, link: decented_net::VirtualLink) -> QuicClient {
    QuicClient {
        nearby: true,
        door: Some(BluetoothDoor::default()),
        ..QuicClient::new(decented_net::join_virtual(&NetConfig { lossy_send_queue_bytes: BLUETOOTH_LOSSY_QUEUE, ..cfg.clone() }.lan_only(), id, link))
    }
}

/// Go back to a nearby host this phone was already playing with, at the same
/// local address. If it cannot show an approval now, it must still be
/// `host_key`: nobody else at that address is taken for it.
pub(crate) fn rejoin_nearby(cfg: &NetConfig, id: &Identity, addr: std::net::SocketAddr, token: &str, host_key: [u8; 32]) -> QuicClient {
    QuicClient {
        nearby: crate::migration::is_lan_ip(addr.ip()),
        guest_host_key: Some(host_key),
        ..QuicClient::new(decented_net::join_addr(cfg, id, addr, token))
    }
}

/// What a host tells someone it turns away for want of a My Signet approval.
/// The joiner's app compares it whole; it never shows a host's own words here.
pub const SIGN_IN_TO_JOIN: &str = "Sign in with My Signet to join this room.";

/// Join by invite (online, through the relays): the Keep's runtime public key
/// and the invite's secret are the two halves of an invite link (see
/// [`crate::parse_invite_link`]). Only a host whose key is `host_key` is joined.
pub fn join_invite(cfg: &NetConfig, id: &Identity, secret: &[u8; 32], host_key: [u8; 32]) -> QuicClient {
    QuicClient { invite: true, ..QuicClient::new(decented_net::join_invite(cfg, id, secret, host_key)) }
}

/// What a Keep that does not answer an invite join, or turns it away, means
/// to the player. Fray words those for a room code join; an
/// invite has no code, and a revoked invite gets no answer at all.
pub const INVITE_NO_ANSWER: &str = "The Keep didn't answer. The invite may have been revoked, or the Keep is offline.";
pub const INVITE_NOT_ADMITTED: &str = "The Keep didn't let us in. The invite may have been revoked.";

/// A failed join's text: the reason, then the stage in brackets.
pub fn join_failure_text(reason: &FailReason, stage: JoinStage, invite: bool) -> String {
    match (reason, stage, invite) {
        (FailReason::NoAnswer, _, true) => format!("{INVITE_NO_ANSWER} [{stage:?}]"),
        (FailReason::Network(detail), JoinStage::FindingHost, true)
            if detail.starts_with("A relay rejected a join offer and no host answered.") =>
        {
            format!("{INVITE_NO_ANSWER} [{stage:?}]")
        }
        (FailReason::NotAdmitted, _, true) => format!("{INVITE_NOT_ADMITTED} [{stage:?}]"),
        _ => format!("{reason} [{stage:?}]"),
    }
}

/// Listen for Nearby rooms; `poll()` returns the current list.
pub fn browse_nearby(cfg: &NetConfig) -> LanBrowser {
    decented_net::lan_browse(cfg)
}

/// A joiner that passed the persona check, as an [`AdmissionGate`] sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JoinInfo {
    pub peer: PeerKey,
    /// Which admission token the joiner proved.
    pub admitted_by: Admission,
    /// The joiner's persona public key, from the attestation just verified.
    pub persona: [u8; 32],
    pub path: LinkPath,
}

/// Decides, once the persona check has passed, whether a joiner is let in
/// (`Err` carries why, for logs). A refused peer is disconnected (not banned: it may come back with
/// a valid invite) and never reaches the host as `Joined`. A host with no gate (the phone app) admits as before.
pub type AdmissionGate = Box<dyn FnMut(&JoinInfo) -> Result<(), String> + Send>;

/// A hosted room as a [`HostTransport`]. Room-level events (`Ready`, `Failed`)
/// are kept for the app to read via [`QuicHost::code`] / [`QuicHost::failure`].
pub struct QuicHost {
    handle: Option<HostHandle>,
    ready: bool,
    failure: Option<String>,
    approved: std::collections::HashMap<PeerKey, u64>,
    /// How each approved peer reached this host (Fray's join path).
    paths: std::collections::HashMap<PeerKey, LinkPath>,
    /// Which admission token each approved peer proved.
    admitted: std::collections::HashMap<PeerKey, Admission>,
    gate: Option<AdmissionGate>,
    /// Peers seated with no valid approval (see [`QuicHost::set_nearby_guests`]).
    guests: std::collections::HashSet<PeerKey>,
    nearby_guests: bool,
    /// Set only by [`host_virtual_room`]: never inferred from a peer's path.
    virtual_host: bool,
    /// What a [`host_virtual_room`] shows the people it lets in.
    proof: Option<HostProof>,
    /// Peers that have not said hello yet, and the clock on them. Only for a
    /// room players walk into: a listener bound to one armed session has none.
    waiting: Option<Waiting>,
    /// Told to close while every place was taken: see [`QuicHost::closes_later`].
    close_later: bool,
    /// A phone's room, where a joiner should read that a full room is full.
    says_full: bool,
}

/// Whether someone without a My Signet approval may be seated. `admitted_by`
/// is the token Fray checked: a joiner's `path` is its own claim, so it has no
/// say. A virtual host has no local-network token, but everyone who reaches
/// it came over a link it opened.
fn takes_guest(nearby_guests: bool, gated: bool, virtual_host: bool, admitted_by: Admission) -> bool {
    nearby_guests && !gated && (virtual_host || admitted_by == Admission::Lan)
}

/// The words the host itself uses when every seat is taken.
fn tell_full(h: &HostHandle, peer: PeerId) {
    h.send_reliable(peer, Bytes::from(encode(&ToClient::Closed("lobby full".into()))));
}

impl QuicHost {
    pub fn new(handle: HostHandle) -> Self {
        QuicHost {
            handle: Some(handle),
            ready: false,
            failure: None,
            approved: Default::default(),
            paths: Default::default(),
            admitted: Default::default(),
            gate: None,
            guests: Default::default(),
            nearby_guests: false,
            virtual_host: false,
            proof: None,
            waiting: None,
            close_later: false,
            says_full: false,
        }
    }

    /// As [`Self::new`], for a listener made by `decented_net::host_virtual`:
    /// it has no socket, so everyone who reaches it came over a radio link.
    pub fn over_radio(handle: HostHandle) -> Self {
        QuicHost { virtual_host: true, ..QuicHost::new(handle) }
    }

    /// Is this a [`Self::over_radio`] listener? Never worked out from a peer's claim.
    pub fn is_radio(&self) -> bool {
        self.virtual_host
    }

    /// Let people nearby in without a My Signet approval, as guests: those who
    /// proved this room's local-network token, or anyone on a
    /// [`host_virtual_room`]. Off by default, and only the app's own rooms
    /// turn it on. Joins by code or invite always need an approval, and a room
    /// with an [`AdmissionGate`] takes no guests at all.
    pub fn set_nearby_guests(&mut self, on: bool) {
        self.nearby_guests = on;
    }

    /// Whether this seated peer is a guest: no approval, or one that ended.
    pub fn is_guest(&self, peer: PeerKey) -> bool {
        self.guests.contains(&peer)
    }

    /// The listener now takes one armed session's players only. They are known
    /// already and say no hello.
    pub(crate) fn expect_no_hello(&mut self) {
        self.waiting = None;
        self.close_later = false;
    }

    /// A lobby closes its door when it fills. Closed, the listener turns a
    /// newcomer away as if their code were out of date, or does not answer at
    /// all. Full, it says "Room full.", and lets in just as few. So a phone's
    /// room with every place taken stays as it is, and closes when one is free
    /// (unless it was opened again by then). The token stays the same then: an
    /// armed switch may have handed it to the players who are leaving. Opening
    /// changes it as ever.
    fn closes_later(&mut self, open: bool) -> bool {
        let taken = self.handle.as_ref().map_or(0, |h| h.peer_count());
        self.close_later = !open && self.says_full && self.waiting.as_ref().is_some_and(|w| w.full(taken));
        self.close_later
    }

    fn seated(&self, peer: PeerKey) -> bool {
        self.approved.contains_key(&peer) || self.guests.contains(&peer)
    }

    /// Put a gate in front of admission (see [`AdmissionGate`]). The Keep uses
    /// it to apply its invite rules; the app does not set one.
    pub fn set_admission_gate(&mut self, gate: AdmissionGate) {
        self.gate = Some(gate);
    }

    /// The connected, approved peers that came in by this invite.
    pub fn peers_admitted_by(&self, invite: InviteId) -> Vec<PeerKey> {
        let mut peers: Vec<PeerKey> = self
            .admitted
            .iter()
            .filter(|(_, by)| **by == Admission::Invite(invite))
            .map(|(&peer, _)| peer)
            .collect();
        peers.sort_unstable();
        peers
    }

    /// How an approved peer reached this host, while it is connected.
    pub fn peer_path(&self, peer: PeerKey) -> Option<LinkPath> {
        self.paths.get(&peer).copied()
    }

    /// The room code to show (valid once `is_ready`).
    pub fn code(&self) -> Option<&str> {
        self.handle.as_ref().map(|h| h.code())
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    pub fn handle(&self) -> Option<&HostHandle> {
        self.handle.as_ref()
    }

    /// The listener handle, for calls that need `&mut` (a Keep rotating the
    /// room's code with [`HostHandle::rotate_code`] while its players stay).
    pub fn handle_mut(&mut self) -> Option<&mut HostHandle> {
        self.handle.as_mut()
    }

    /// Move the listener out, leaving a closed shell here: the armed switch
    /// takes the room's listener to pin it, while the lobby authority's own
    /// transport still points at this one. The shell polls and sends nothing.
    pub fn take_listener(&mut self) -> QuicHost {
        std::mem::replace(
            self,
            QuicHost {
                handle: None,
                ready: false,
                failure: None,
                approved: Default::default(),
                paths: Default::default(),
                admitted: Default::default(),
                gate: None,
                guests: Default::default(),
                nearby_guests: false,
                virtual_host: false,
                proof: None,
                waiting: None,
                close_later: false,
                says_full: false,
            },
        )
    }

    /// A currently admitted, live runtime key for migration setup. Never infer
    /// this from a seat name or a previously received raw attestation.
    pub fn migration_peer_key(&self, peer: PeerKey) -> decented_net::migration::Result<[u8; 32]> {
        use decented_net::migration::Error;
        let until = self.approved.get(&peer).ok_or(Error::Unauthorized)?;
        if *until <= unix_now() { return Err(Error::Unauthorized); }
        self.handle.as_ref().and_then(|h| h.peer_key(PeerId(peer)))
            .map(|key| key.to_bytes()).ok_or(Error::Unauthorized)
    }
    /// Attach framing only after the unchanged game admission check.
    pub fn migration_channel(&self, peer: PeerKey) -> decented_net::migration::Result<decented_net::migration::Channel> {
        self.migration_peer_key(peer)?;
        self.handle.as_ref().ok_or(decented_net::migration::Error::Closed)?
            .migration_channel(PeerId(peer)).map_err(|_| decented_net::migration::Error::Unauthorized)
    }
}

impl HostTransport for QuicHost {
    fn poll(&mut self) -> Option<HostNetEvent> {
        let now = unix_now();
        while let Some(peer) = self.approved.iter().find_map(|(&peer, &until)| (until <= now).then_some(peer)) {
            self.approved.remove(&peer);
            // Someone nearby plays on, as a guest. Someone online has to go,
            // but not for good: they may sign in again and come back.
            if self.admitted.get(&peer).is_some_and(|&by| takes_guest(self.nearby_guests, self.gate.is_some(), self.virtual_host, by)) {
                log::info!("[net] peer {peer}'s approval ended; playing on as a guest");
                self.guests.insert(peer);
                continue;
            }
            self.paths.remove(&peer);
            self.admitted.remove(&peer);
            if let Some(h) = &self.handle {
                h.disconnect_with_reason(PeerId(peer), SIGN_IN_TO_JOIN);
            }
            return Some(HostNetEvent::Left { peer });
        }
        let h = self.handle.as_ref()?;
        loop {
            let Some(event) = h.poll() else {
                // Everything that arrived has been read: see who is still silent.
                if let Some(w) = &mut self.waiting {
                    for (peer, why) in w.overdue(Instant::now(), h.peer_count()) {
                        log::info!("[net] peer {peer} never said hello: let go ({why:?})");
                        if why == LetGo::PlaceNeeded {
                            tell_full(h, PeerId(peer));
                        }
                        h.disconnect(PeerId(peer));
                    }
                    if self.close_later && !w.full(h.peer_count()) {
                        self.close_later = false;
                        h.set_open_keeping_token(false);
                    }
                }
                return None;
            };
            match event {
                HostEvent::Ready { .. } => self.ready = true,
                HostEvent::Failed { reason } => self.failure = Some(reason),
                HostEvent::PeerJoined { peer, path, pubkey, attestation, admitted_by, .. } => {
                    // An approval that does not check out goes no further than
                    // here: a guest is seated exactly as if it had sent none.
                    let info = verify_persona(attestation.as_deref(), &nostr::PublicKey::from_byte_array(pubkey.to_bytes()), now).ok();
                    if info.is_none() && !takes_guest(self.nearby_guests, self.gate.is_some(), self.virtual_host, admitted_by) {
                        log::info!("[net] {peer} refused: no valid My Signet approval");
                        // Not a ban: the same phone may sign in, or join nearby.
                        h.disconnect_with_reason(peer, SIGN_IN_TO_JOIN);
                        continue;
                    }
                    let path = match path {
                        PathKind::Lan => LinkPath::Lan,
                        PathKind::Direct => LinkPath::Direct,
                        PathKind::Relayed => LinkPath::Relayed,
                        PathKind::Virtual => LinkPath::Lan,
                    };
                    // The path is the joiner's word. What kind of door this is
                    // is not: a "virtual" peer of a network listener is on the
                    // network, and everyone at a virtual host is on Bluetooth.
                    let path = if self.virtual_host { LinkPath::Bluetooth } else { path };
                    if let (Some(gate), Some(info)) = (self.gate.as_mut(), info.as_ref()) {
                        let join = JoinInfo { peer: peer.0, admitted_by, persona: info.persona.to_bytes(), path };
                        if let Err(why) = gate(&join) {
                            log::info!("[net] {peer} refused: {why}");
                            // Not a ban: the person may come back with the right invite.
                            h.disconnect(peer);
                            continue;
                        }
                    }
                    if let Some(w) = &mut self.waiting {
                        if !w.arrived(peer.0, pubkey.to_bytes(), HELLO, Instant::now(), h.peer_count()) {
                            log::info!("[net] {peer} refused the last place: it lately held one and said nothing");
                            tell_full(h, peer);
                            h.disconnect(peer);
                            continue;
                        }
                    }
                    match info {
                        Some(info) => { self.approved.insert(peer.0, info.valid_until); }
                        None => { self.guests.insert(peer.0); }
                    }
                    self.admitted.insert(peer.0, admitted_by);
                    self.paths.insert(peer.0, path);
                    return Some(HostNetEvent::Joined { peer: peer.0, path });
                }
                HostEvent::PeerLeft { peer, reason } => {
                    if let Some(w) = &mut self.waiting { w.left(peer.0, Instant::now()); }
                    self.paths.remove(&peer.0);
                    self.admitted.remove(&peer.0);
                    let seated = self.guests.remove(&peer.0) | self.approved.remove(&peer.0).is_some();
                    if !seated { continue; }
                    log::info!("[net] {peer} left: {reason:?}");
                    return Some(HostNetEvent::Left { peer: peer.0 });
                }
                HostEvent::Reliable { peer, bytes } => {
                    if !self.seated(peer.0) { continue; }
                    if let Some(w) = &mut self.waiting {
                        if w.is_waiting(peer.0) && matches!(decode::<ToHost>(&bytes), Some(ToHost::Hello { .. })) { w.done(peer.0); }
                    }
                    return Some(HostNetEvent::Reliable { peer: peer.0, bytes: bytes.to_vec() })
                }
                HostEvent::Lossy { peer, bytes } => {
                    if !self.seated(peer.0) { continue; }
                    return Some(HostNetEvent::Lossy { peer: peer.0, bytes: bytes.to_vec() });
                }
            }
        }
    }

    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_reliable(PeerId(peer), Bytes::from(bytes));
        }
    }

    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_lossy(PeerId(peer), Bytes::from(bytes));
        }
    }

    fn kick(&mut self, peer: PeerKey) {
        if let Some(h) = &self.handle {
            h.kick(PeerId(peer));
        }
    }

    fn disconnect(&mut self, peer: PeerKey) {
        if let Some(h) = &self.handle {
            h.disconnect(PeerId(peer));
        }
    }

    fn confirm_timeout(&mut self, peer: PeerKey) {
        if let Some(h) = &self.handle {
            h.confirm_timeout(PeerId(peer));
        }
    }

    fn set_open(&mut self, open: bool) {
        if self.closes_later(open) { return; }
        if let Some(h) = &self.handle {
            if h.is_open() != open {
                h.set_open(open);
            }
        }
    }

    fn set_open_keeping_token(&mut self, open: bool) {
        if self.closes_later(open) { return; }
        if let Some(h) = &self.handle {
            if h.is_open() != open {
                h.set_open_keeping_token(open);
            }
        }
    }

    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.handle.as_ref()?.rtt_ms(PeerId(peer))
    }

    fn guest(&self, peer: PeerKey) -> bool {
        self.is_guest(peer)
    }

    fn silent_peers(&self) -> Vec<PeerKey> {
        self.waiting.as_ref().map_or_else(Vec::new, Waiting::silent)
    }

    fn host_proof(&self, peer: PeerKey) -> Option<HostProof> {
        self.proof.clone().filter(|_| self.seated(peer))
    }

    fn shutdown(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown();
        }
    }
}

/// A Bluetooth join, seen from the joiner. The link's welcome proves a one-time
/// door key and nothing else. Who the host is comes after it says yes, in
/// `HostAttestation` pieces and one `HostKey` that ties its lasting key to the
/// door key. Until that checks out, the host may only ask us to wait or turn
/// us away: nothing else it sends gets past [`QuicClient::poll`].
#[derive(Default)]
struct BluetoothDoor {
    /// The key that signed the welcome.
    welcome: Option<[u8; 32]>,
    room: String,
    attestation: String,
    /// The host's lasting key, once proved.
    key: Option<[u8; 32]>,
}

/// A Bluetooth host that let us in without showing which phone it is.
pub const HOST_NOT_PROVED: &str = "The host couldn't show it is who it says.";

/// A join (by code or LAN) as a [`ClientTransport`].
pub struct QuicClient {
    handle: Option<ClientHandle>,
    allowed_until: Option<u64>,
    path: Option<LinkPath>,
    failed: Option<(JoinStage, FailReason)>,
    /// Joined by invite, so a failure is worded for a Keep, not a code.
    invite: bool,
    /// This phone dialled the host over the local network or a virtual link
    /// itself, so the host need not be signed in. Set by the nearby joins
    /// above and nothing else: never by a code, a link or an invite, even when
    /// one of those finds the host on this network.
    nearby: bool,
    /// The one key a host without an approval may have (a nearby rejoin).
    guest_host_key: Option<[u8; 32]>,
    /// Set by [`join_virtual`] alone: this link's welcome names no host.
    door: Option<BluetoothDoor>,
}

impl QuicClient {
    pub fn new(handle: ClientHandle) -> Self {
        QuicClient {
            handle: Some(handle),
            allowed_until: None,
            path: None,
            failed: None,
            invite: false,
            nearby: false,
            guest_host_key: None,
            door: None,
        }
    }

    /// Connected to a host whose approval checked out and still holds. False
    /// for a nearby host playing as a guest.
    pub fn host_signed_in(&self) -> bool {
        self.allowed_until.is_some_and(|until| until > unix_now())
    }

    /// Where and why the join failed, once its `Failed` event was polled.
    pub fn failed_join(&self) -> Option<&(JoinStage, FailReason)> {
        self.failed.as_ref()
    }

    /// How this join reached the host, once connected.
    pub fn link_path(&self) -> Option<LinkPath> {
        self.path
    }

    /// Both sides of the current admitted connection, for explicit lobby
    /// consent. A stored host name or expired approval cannot authorize it.
    pub fn migration_keys(&self) -> decented_net::migration::Result<([u8; 32], [u8; 32])> {
        use decented_net::migration::Error;
        if self.allowed_until.is_none_or(|until| until <= unix_now()) {
            return Err(Error::Unauthorized);
        }
        if self.door.is_some() {
            return Err(Error::Unauthorized); // A Bluetooth link never arms.
        }
        let handle = self.handle.as_ref().ok_or(Error::Closed)?;
        Ok((handle.runtime_key(), handle.host_key().ok_or(Error::Unauthorized)?))
    }

    /// Attach framing to an admitted host without replacing its UTC expiry.
    pub fn migration_channel(&self, policy: &decented_net::migration::EndpointPolicy) -> decented_net::migration::Result<decented_net::migration::Channel> {
        self.migration_keys()?;
        self.handle.as_ref().ok_or(decented_net::migration::Error::Closed)?
            .migration_channel(policy).map_err(|_| decented_net::migration::Error::Unauthorized)
    }

    /// A reliable message from a Bluetooth host that has not proved itself.
    /// `Ok(None)`: taken in, nothing for the session.
    fn from_unproved_host(&mut self, bytes: Vec<u8>) -> Result<Option<ClientNetEvent>, ()> {
        let Some(door) = self.door.as_mut() else { return Ok(Some(ClientNetEvent::Reliable(bytes))) };
        if bytes.len() > crate::proto::MAX_RELIABLE_LEN {
            return Ok(None);
        }
        match crate::proto::decode::<ToClient>(&bytes) {
            Some(ToClient::Waiting | ToClient::Closed(_)) => Ok(Some(ClientNetEvent::Reliable(bytes))),
            Some(ToClient::HostAttestation(piece)) => {
                if door.attestation.len() + piece.len() > MAX_ATTESTATION {
                    return Err(());
                }
                door.attestation.push_str(&piece);
                Ok(None)
            }
            Some(ToClient::HostKey { key, sig }) => {
                let welcome = door.welcome.ok_or(())?;
                let pubkey = decented_net::PublicKey::from_slice(&key).map_err(|_| ())?;
                if !proves_host(&welcome, &key, &sig) {
                    return Err(());
                }
                // An approval that does not check out counts as none, as for a
                // host on the Wi-Fi: this phone dialled it, so it may be a guest.
                let attestation = std::mem::take(&mut door.attestation);
                let approved = (!attestation.is_empty()).then_some(attestation.as_str());
                self.allowed_until = check_persona(approved, &nostr::PublicKey::from_byte_array(key), unix_now()).ok();
                door.key = Some(key);
                Ok(Some(ClientNetEvent::HostProven {
                    host: HostIdentity { name: door.room.clone(), pubkey: pubkey.to_hex(), npub: decented_net::npub_of(&pubkey) },
                }))
            }
            Some(ToClient::Welcome { .. }) => Err(()),
            _ => Ok(None),
        }
    }

    fn reject(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = std::thread::Builder::new().name("stampede-persona-close".into()).spawn(move || handle.shutdown());
        }
    }
}

/// Join an armed room as a human player on its term-0 Fray player route.
/// The original host's key (`root.host`) is pinned before Identify is sent.
pub fn join_player_route(
    cfg: &NetConfig,
    id: &Identity,
    addr: std::net::SocketAddr,
    token: &str,
    descriptor: &decented_net::migration::Descriptor,
) -> Result<QuicClient, String> {
    use decented_net::migration::LinkRole;
    session_join(
        cfg,
        id,
        addr,
        token,
        descriptor,
        LinkRole::Player,
        LinkRole::Original,
        descriptor.root.host,
    )
}

/// Prepare a roster player's `ControlPlayer` link to the armed standby's
/// passive listener. The standby's key (`root.standby`) is pinned before
/// Identify is sent.
pub fn join_standby_route(
    cfg: &NetConfig,
    id: &Identity,
    addr: std::net::SocketAddr,
    token: &str,
    descriptor: &decented_net::migration::Descriptor,
) -> Result<QuicClient, String> {
    use decented_net::migration::LinkRole;
    session_join(
        cfg,
        id,
        addr,
        token,
        descriptor,
        LinkRole::ControlPlayer,
        LinkRole::Standby,
        descriptor.root.standby,
    )
}

#[allow(clippy::too_many_arguments)]
fn session_join(
    cfg: &NetConfig,
    id: &Identity,
    addr: std::net::SocketAddr,
    token: &str,
    descriptor: &decented_net::migration::Descriptor,
    client: decented_net::migration::LinkRole,
    server: decented_net::migration::LinkRole,
    key: [u8; 32],
) -> Result<QuicClient, String> {
    let root = &descriptor.root;
    let binding = decented_net::migration::ConnectionBinding {
        session: root.session,
        descriptor: root.digest().map_err(|e| e.to_string())?,
        term: 0,
        client,
        server,
    };
    let key = decented_net::PublicKey::from_slice(&key).map_err(|e| e.to_string())?;
    decented_net::join_session_addr(cfg, id, addr, token, binding, key).map(QuicClient::new)
}

/// What one [`PinnedJoin::poll`] produced.
pub enum PinnedJoinPoll {
    /// Still connecting, or waiting to retry.
    Pending,
    /// The transport is up (its `Connected` event was consumed here).
    Connected(QuicClient),
    /// Refused after the transport was up, or out of attempts. Final.
    Failed(String),
}

/// A session-bound join to a pinned listener (a player route to the original,
/// or a prepared control link to the standby), retried with a bounded,
/// doubling backoff, as Twang's. A pinned Fray listener runs at most two
/// unauthenticated handshakes at once and refuses the rest at the QUIC layer,
/// so concurrent joins can be refused for concurrency alone. A failure while
/// still connecting, or an attempt that has not connected by its deadline, is
/// retried on a fresh connection. A refusal once the transport is up
/// (admission, host identity, a closed room) is final, and so is running out
/// of attempts.
///
/// [`PinnedJoin::until`] is the armed switch's variant: the client re-dials
/// as soon as it closed its ordinary link, while the original may not have
/// pinned its listener yet (it waits for every ordinary link to leave). An
/// unpinned listener refuses a session-bound join with `BAD_HELLO` (a session
/// binding it does not expect), which the joiner sees as a handshake-stage
/// `FailReason::Network`, not `RoomClosed`. So that refusal is retried too, as
/// is `RoomClosed` (`CLOSED`: the pin closing a handshake still pending on the
/// unpinned listener), and the join is bounded by one overall deadline
/// instead of an attempt count.
pub struct PinnedJoin {
    dial: Box<dyn FnMut() -> Result<QuicClient, String>>,
    link: Option<QuicClient>,
    attempt_started: std::time::Instant,
    attempt_deadline: std::time::Duration,
    retry_at: Option<std::time::Instant>,
    attempts: u32,
    failed: Option<String>,
    /// [`PinnedJoin::until`]: the overall deadline.
    until: Option<std::time::Instant>,
}

impl PinnedJoin {
    /// Attempts, the first one included ([`PinnedJoin::new`]).
    pub const MAX_ATTEMPTS: u32 = 6;
    /// The wait before the second attempt; it doubles for each later one
    /// (plus up to 15 ms of jitter), so six attempts back off for under 1 s.
    pub const FIRST_BACKOFF: std::time::Duration = std::time::Duration::from_millis(25);
    /// The longest wait between two attempts of [`PinnedJoin::until`].
    pub const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(400);

    /// `dial` opens one fresh connection (for example
    /// [`join_player_route`]). The first attempt starts on the first poll.
    /// `attempt_deadline` must be finite (a few seconds at most): it is the
    /// only bound on an attempt whose handshake hangs with no event, so the
    /// whole join is bounded by six deadlines plus the backoff.
    pub fn new(
        attempt_deadline: std::time::Duration,
        dial: impl FnMut() -> Result<QuicClient, String> + 'static,
    ) -> Self {
        PinnedJoin {
            dial: Box::new(dial),
            link: None,
            attempt_started: std::time::Instant::now(),
            attempt_deadline,
            retry_at: None,
            attempts: 0,
            failed: None,
            until: None,
        }
    }

    /// As [`PinnedJoin::new`], retried (a closed-room refusal and a transient
    /// handshake failure included) until `deadline`, with the backoff capped
    /// at [`PinnedJoin::MAX_BACKOFF`]. An identity, admission or version
    /// refusal stays final.
    pub fn until(
        deadline: std::time::Instant,
        attempt_deadline: std::time::Duration,
        dial: impl FnMut() -> Result<QuicClient, String> + 'static,
    ) -> Self {
        PinnedJoin {
            until: Some(deadline),
            ..Self::new(attempt_deadline, dial)
        }
    }

    /// Connections opened so far.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn poll(&mut self) -> PinnedJoinPoll {
        if let Some(why) = &self.failed {
            return PinnedJoinPoll::Failed(why.clone());
        }
        let now = std::time::Instant::now();
        if self.link.is_none() {
            if self.retry_at.is_some_and(|at| now < at) {
                return PinnedJoinPoll::Pending;
            }
            if self.until.is_some_and(|until| now >= until) {
                let why = format!(
                    "no connection before the deadline (after {} attempts)",
                    self.attempts
                );
                self.failed = Some(why.clone());
                return PinnedJoinPoll::Failed(why);
            }
            self.attempts += 1;
            self.attempt_started = now;
            self.retry_at = None;
            match (self.dial)() {
                Ok(link) => self.link = Some(link),
                Err(why) => return self.retry(why),
            }
        }
        let Some(link) = self.link.as_mut() else {
            return PinnedJoinPoll::Pending;
        };
        while let Some(event) = link.poll() {
            match event {
                ClientNetEvent::Connected { .. } => {
                    return self
                        .link
                        .take()
                        .map_or(PinnedJoinPoll::Pending, PinnedJoinPoll::Connected)
                }
                ClientNetEvent::Failed(why)
                    if Self::retryable(link.failed_join(), self.until.is_some()) =>
                {
                    return self.retry(why)
                }
                ClientNetEvent::Failed(why) | ClientNetEvent::Disconnected { reason: why, .. } => {
                    if let Some(mut link) = self.link.take() {
                        link.close();
                    }
                    self.failed = Some(why.clone());
                    return PinnedJoinPoll::Failed(why);
                }
                _ => {}
            }
        }
        if now.duration_since(self.attempt_started) >= self.attempt_deadline {
            return self.retry("no connection before the attempt deadline".into());
        }
        PinnedJoinPoll::Pending
    }

    /// While switching, a handshake-stage `Network` is what an unpinned
    /// listener's `BAD_HELLO` looks like, and `RoomClosed` what the pin gives
    /// a handshake it preempts: both mean "not pinned yet", so both retry.
    fn retryable(failed: Option<&(JoinStage, FailReason)>, switching: bool) -> bool {
        match failed {
            Some((JoinStage::Connecting, _)) => true,
            Some((JoinStage::Handshake, FailReason::RoomClosed | FailReason::Network(_))) => {
                switching
            }
            _ => false,
        }
    }

    fn retry(&mut self, why: String) -> PinnedJoinPoll {
        if let Some(mut link) = self.link.take() {
            link.close();
        }
        let now = std::time::Instant::now();
        let out = match self.until {
            Some(until) => now >= until,
            None => self.attempts >= Self::MAX_ATTEMPTS,
        };
        if out {
            let why = format!("{why} (after {} attempts)", self.attempts);
            self.failed = Some(why.clone());
            return PinnedJoinPoll::Failed(why);
        }
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos() as u64 % 16);
        let mut backoff = Self::FIRST_BACKOFF * (1u32 << (self.attempts - 1).min(8));
        if self.until.is_some() {
            backoff = backoff.min(Self::MAX_BACKOFF);
        }
        self.retry_at = Some(now + backoff + std::time::Duration::from_millis(jitter));
        PinnedJoinPoll::Pending
    }
}

fn stage_text(stage: JoinStage) -> &'static str {
    match stage {
        JoinStage::Preparing => "Getting ready...",
        JoinStage::FindingHost => "Finding host...",
        JoinStage::Connecting => "Connecting...",
        JoinStage::Handshake => "Joining...",
    }
}

impl ClientTransport for QuicClient {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        if self.nearby && self.allowed_until.is_some_and(|until| until <= unix_now()) {
            // The host is still the one this phone found nearby: play on.
            log::info!("[net] the nearby host's approval ended; it plays on as a guest");
            self.allowed_until = None;
        }
        if self.allowed_until.is_some_and(|until| until <= unix_now()) {
            self.reject();
            return Some(ClientNetEvent::Disconnected { host_left: false, reason: "The host's My Signet approval expired.".into() });
        }
        // Looped, not recursive: a host may send any number of messages we skip.
        let event = loop { match self.handle.as_ref()?.poll()? {
            ClientEvent::Connected { host_name, host_pubkey, .. } if self.door.is_some() => {
                let door = self.door.get_or_insert_default();
                door.welcome = Some(host_pubkey.to_bytes());
                door.room = host_name;
                self.path = Some(LinkPath::Bluetooth);
                return Some(ClientNetEvent::Connected { host: None });
            }
            ClientEvent::Reliable(b) if self.door.as_ref().is_some_and(|d| d.key.is_none()) => {
                match self.from_unproved_host(b.to_vec()) {
                    Ok(Some(event)) => return Some(event),
                    Ok(None) => {}
                    Err(()) => {
                        log::warn!("[net] the Bluetooth host did not prove its key");
                        self.reject();
                        return Some(ClientNetEvent::Failed(HOST_NOT_PROVED.into()));
                    }
                }
            }
            ClientEvent::Lossy(_) if self.door.as_ref().is_some_and(|d| d.key.is_none()) => {}
            event => break event,
        } };
        Some(match event {
            ClientEvent::Progress { stage } => ClientNetEvent::Progress(stage_text(stage).into()),
            ClientEvent::Connected { path, host_name, host_pubkey, attestation, .. } => {
                self.path = Some(match path {
                    PathKind::Lan => LinkPath::Lan,
                    PathKind::Direct => LinkPath::Direct,
                    PathKind::Relayed => LinkPath::Relayed,
                    PathKind::Virtual => LinkPath::Bluetooth,
                });
                match check_persona(attestation.as_deref(), &nostr::PublicKey::from_byte_array(host_pubkey.to_bytes()), unix_now()) {
                    Ok(until) => self.allowed_until = Some(until),
                    Err(_) if self.nearby && self.guest_host_key.is_none_or(|key| key == host_pubkey.to_bytes()) => {
                        log::info!("[net] the nearby host is not signed in");
                        self.allowed_until = None;
                    }
                    Err(_) => {
                        self.reject();
                        return Some(ClientNetEvent::Failed("Couldn't confirm the host's My Signet approval.".into()));
                    }
                }
                ClientNetEvent::Connected {
                host: Some(HostIdentity {
                    // Left empty when the host gave none: the app has its own words for that.
                    name: if host_name.trim().is_empty() { String::new() } else { shown_name(&host_name) },
                    pubkey: host_pubkey.to_hex(),
                    npub: decented_net::npub_of(&host_pubkey),
                }),
            }},
            ClientEvent::Failed { stage, reason } => {
                log::info!("[net] join failed at {stage:?}: {reason:?}");
                let text = join_failure_text(&reason, stage, self.invite);
                self.failed = Some((stage, reason));
                ClientNetEvent::Failed(text)
            }
            ClientEvent::Reliable(b) => ClientNetEvent::Reliable(b.to_vec()),
            ClientEvent::Lossy(b) => ClientNetEvent::Lossy(b.to_vec()),
            ClientEvent::Disconnected { reason } => ClientNetEvent::Disconnected {
                host_left: reason == DisconnectReason::HostLeft,
                reason: match reason {
                    DisconnectReason::KickedWith(why) if why == SIGN_IN_TO_JOIN => why,
                    reason => format!("{reason:?}"),
                },
            },
        })
    }

    fn send_reliable(&mut self, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_reliable(Bytes::from(bytes));
        }
    }

    fn send_lossy(&mut self, bytes: Vec<u8>) {
        if let Some(h) = &self.handle {
            h.send_lossy(Bytes::from(bytes));
        }
    }

    fn rtt_ms(&self) -> Option<u32> {
        self.handle.as_ref()?.rtt_ms()
    }

    fn link_stats(&self) -> Option<LinkStats> {
        let s = self.handle.as_ref()?.link_stats()?;
        Some(LinkStats {
            rtt_us: s.rtt_us,
            cwnd_bytes: s.cwnd_bytes,
            congestion_events: s.congestion_events,
            sent_packets: s.sent_packets,
            lost_packets: s.lost_packets,
            bytes_sent: s.bytes_sent,
            bytes_received: s.bytes_received,
            mtu: s.mtu,
            max_lossy_len: s.max_lossy_len,
            lossy_sent: s.lossy_sent,
            lossy_received: s.lossy_received,
            lossy_send_queue_bytes: s.lossy_send_queue_bytes,
            lossy_send_overflows: s.lossy_send_overflows,
            lossy_send_refused: s.lossy_send_refused,
            lossy_inbound_dropped: s.lossy_inbound_dropped,
        })
    }

    fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown();
        }
    }
}

/// The longest approval Fray itself carries.
const MAX_ATTESTATION: usize = 2048;

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0)
}

fn verify_persona(
    attestation: Option<&str>,
    runtime: &nostr::PublicKey,
    now: u64,
) -> Result<decented_signet::attestation::PersonaInfo, String> {
    let json = attestation.ok_or("Missing My Signet approval")?;
    decented_signet::verify_attestation(APP_TAG, json.as_bytes(), runtime, now).map_err(|e| e.to_string())
}

fn check_persona(attestation: Option<&str>, runtime: &nostr::PublicKey, now: u64) -> Result<u64, String> {
    verify_persona(attestation, runtime, now).map(|info| info.valid_until)
}

#[cfg(test)]
mod failure_text_tests {
    use super::*;

    #[test]
    fn invite_join_failures_use_keep_wording() {
        let no_answer = join_failure_text(&FailReason::NoAnswer, JoinStage::FindingHost, true);
        assert_eq!(no_answer, format!("{INVITE_NO_ANSWER} [FindingHost]"));
        let refused = join_failure_text(&FailReason::NotAdmitted, JoinStage::Connecting, true);
        assert_eq!(refused, format!("{INVITE_NOT_ADMITTED} [Connecting]"));
        let rejection = FailReason::Network("A relay rejected a join offer and no host answered. Check that both peers use a relay that accepts Fray room-code events.".into());
        assert_eq!(join_failure_text(&rejection, JoinStage::FindingHost, true), no_answer);
        assert_eq!(
            join_failure_text(&rejection, JoinStage::FindingHost, false),
            "Network problem: A relay rejected a join offer and no host answered. Check that both peers use a relay that accepts Fray room-code events. [FindingHost]"
        );
        assert_eq!(join_failure_text(&FailReason::RoomFull, JoinStage::Connecting, true), "Room full. [Connecting]");
    }

    #[test]
    fn room_code_failures_keep_frays_wording() {
        assert_eq!(
            join_failure_text(&FailReason::NoAnswer, JoinStage::FindingHost, false),
            "No host answered. Check the code, that the room is open and that both peers share a relay. [FindingHost]"
        );
        assert_eq!(
            join_failure_text(&FailReason::NotAdmitted, JoinStage::Connecting, false),
            "The host didn't let us in (the code may be out of date). [Connecting]"
        );
    }
}

#[cfg(test)]
mod persona_tests {
    use super::*;
    use nostr::Keys;
    #[test]
    fn network_approval_is_signed_for_this_game_and_the_proven_runtime_key() {
        let persona = Keys::generate();
        let runtime = Keys::generate();
        let now = unix_now();
        let attest = |app, key: &nostr::PublicKey, at| {
            let event = decented_signet::attestation::unsigned_attestation(app, &persona.public_key(), key, at)
                .sign_with_keys(&persona).unwrap();
            serde_json::to_string(&event).unwrap()
        };
        let valid = attest(APP_TAG, &runtime.public_key(), now);
        assert!(check_persona(Some(&valid), &runtime.public_key(), now).is_ok());
        assert!(check_persona(None, &runtime.public_key(), now).is_err());
        assert!(check_persona(Some("{}"), &runtime.public_key(), now).is_err());
        assert!(check_persona(Some(&valid), &Keys::generate().public_key(), now).is_err());
        assert!(check_persona(Some(&attest("twangthang", &runtime.public_key(), now)), &runtime.public_key(), now).is_err());
        assert!(check_persona(Some(&valid), &runtime.public_key(), now + 100 * 86400).is_err());
        let tampered = valid.replace("stampede", "stampede-edited");
        assert!(check_persona(Some(&tampered), &runtime.public_key(), now).is_err());
    }
}

#[cfg(test)]
mod door_key_tests {
    use super::*;

    #[test]
    fn a_host_key_is_proved_only_for_the_door_it_signed() {
        let id = Identity::ephemeral();
        let (door, other) = ([3; 32], [4; 32]);
        let proof = prove_host(&id, &door);
        assert_eq!((proof.key, &proof.attestation), (id.pubkey().to_bytes(), &None));
        assert!(proves_host(&door, &proof.key, &proof.sig));
        assert!(!proves_host(&other, &proof.key, &proof.sig), "another opening, or a replay");
        assert!(!proves_host(&door, &Identity::ephemeral().pubkey().to_bytes(), &proof.sig), "another host's key");
        assert!(!proves_host(&door, &proof.key, &[0; 64]));
        assert!(!proves_host(&door, &[0xff; 32], &proof.sig), "not a key at all");
    }
}

#[cfg(test)]
mod guest_tests {
    use super::*;

    #[test]
    fn a_bluetooth_door_keeps_both_guards_on_who_the_host_is() {
        let asked = NetConfig { withhold_host_attestation: Some(false), virtual_door_key: false, ..net_config(std::env::temp_dir()) };
        let door = bluetooth_door(&asked, 27);
        assert_eq!((door.virtual_door_key, door.withhold_host_attestation, door.max_room_players), (true, Some(true), 27));
    }

    /// Going back to a nearby host that cannot show an approval: only the one
    /// this phone was playing with will do, whoever answers at its address.
    #[test]
    fn a_nearby_rejoin_takes_only_the_same_host() {
        let mut cfg = net_config(std::env::temp_dir()).lan_only();
        cfg.lan_port = 0;
        let id = Identity::ephemeral();
        let mut host = host_room(&cfg, &id, "Rejoin");
        host.set_nearby_guests(true);
        let start = Instant::now();
        let wait = |host: &mut QuicHost| {
            host.poll();
            assert!(start.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        while !host.is_ready() { wait(&mut host); }
        let h = host.handle().unwrap();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port()));
        let token = h.lan_token();
        for (key, taken) in [([9u8; 32], false), (id.pubkey().to_bytes(), true)] {
            let mut client = rejoin_nearby(&cfg, &Identity::ephemeral(), addr, &token, key);
            let got = loop {
                wait(&mut host);
                match client.poll() {
                    Some(ClientNetEvent::Connected { .. }) => break true,
                    Some(ClientNetEvent::Failed(_)) => break false,
                    _ => {}
                }
            };
            assert_eq!(got, taken);
        }
    }

    #[test]
    fn only_people_nearby_are_guests_and_only_where_the_room_takes_them() {
        let invite = Admission::Invite(InviteId::of(&[1; 32]));
        let all = [Admission::Code, Admission::Lan, invite, Admission::Other];
        let taken = |on, gated, virtual_host| all.map(|by| takes_guest(on, gated, virtual_host, by));
        assert_eq!(taken(true, false, false), [false, true, false, false]);
        // Whoever reaches a virtual host came over its own radio link.
        assert_eq!(taken(true, false, true), [true; 4]);
        for virtual_host in [false, true] {
            assert_eq!(taken(false, false, virtual_host), [false; 4], "off by default");
            assert_eq!(taken(true, true, virtual_host), [false; 4], "a gated room (a Keep)");
        }
    }
}
