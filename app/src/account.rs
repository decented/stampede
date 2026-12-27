//! My Signet owns sign-in and online approval, and only online play needs
//! either. Racing alone, the track designer and games on the same Wi-Fi work
//! signed out, under the name the player typed.
//!
//! Signed out, nothing here connects to anything: what is stored is read over
//! [`NoRelays`], and My Signet's relays are dialled only for a signed-in player
//! or a sign-in under way.

use decented_net::Identity;
use decented_signet::relay::{Connector, PublishAck, Relay, Subscription, WsConnector};
use decented_signet::{PermissionAsk, PermissionEvent, SignIn, SignInEvent, Signet, SignetConfig, SignOutOutcome, Task};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const APP_ID: &str = "stampede";

// Signet Play 0.8 uses nostr 0.44, while Fray uses 0.45. Reuse the same
// per-install runtime key without serialising it or touching the key file.
fn signet_keys(identity: &Identity) -> nostr::Keys {
    let key = nostr::SecretKey::from_slice(identity.keys().secret_key().as_secret_bytes())
        .expect("a validated Fray runtime key");
    nostr::Keys::new(key)
}

fn config(dir: &Path) -> SignetConfig {
    let mut cfg = SignetConfig::new(dir, APP_ID, "Stampede", Some("stampede://signin".into()));
    // A dependant's guardian has ten minutes to answer in My Signet.
    cfg.pairing_timeout = cfg.permission_wait;
    cfg.signin_origin = Some("https://decented.org".into());
    // My Signet answers on relay.primal.net now; older builds still use nos.lol.
    cfg.signin_relays = ["wss://relay.primal.net", "wss://nos.lol", "wss://relay.damus.io"].map(String::from).to_vec();
    cfg.relays = crate::platform::relays();
    cfg.permission_reason = Some("Stampede shows the other racers that it's really you.".into());
    cfg
}

/// A relay layer that goes nowhere, for reading what is stored on this phone.
/// It sends nothing and says so: a write over it never counts as delivered.
struct NoRelays;

impl Connector for NoRelays {
    fn connect(&self, _: &[String]) -> Arc<dyn Relay> { Arc::new(NoRelays) }
}

impl Relay for NoRelays {
    fn publish(&self, _: &nostr::Event) {}
    fn publish_acked(&self, _: &nostr::Event) -> PublishAck { PublishAck::unknown() }
    fn subscribe(&self, _: Vec<nostr::Filter>) -> Subscription { Subscription::new(tokio::sync::mpsc::channel(1).1, 0, None) }
    fn urls(&self) -> Vec<String> { Vec::new() }
}

/// What this phone has stored about its account, read without connecting.
fn stored(dir: &Path, identity: &Identity) -> Signet {
    Signet::with_connector(config(dir), signet_keys(identity), Arc::new(NoRelays))
}

pub struct Account {
    dir: PathBuf,
    /// How My Signet's relays are reached (tests count and answer here).
    connector: Arc<dyn Connector>,
    /// Open, and so connected, only while signed in or signing in.
    signet: Option<Signet>,
    login: Option<SignIn>,
    permission: Option<PermissionAsk>,
    signing_out: Option<Task<SignOutOutcome>>,
    link_at: Option<Instant>,
    wait_since: Option<Instant>,
    pub message: String,
    pub link_ready: bool,
    open_link: bool,
}

impl Account {
    pub fn open(dir: &Path) -> Self { Self::open_with(dir, Arc::new(WsConnector)) }

    fn open_with(dir: &Path, connector: Arc<dyn Connector>) -> Self {
        let mut account = Self { dir: dir.into(), connector, signet: None, login: None, permission: None,
            signing_out: None, link_at: None, wait_since: None, message: String::new(), link_ready: false, open_link: false };
        account.reload();
        account
    }

    /// Take up a stored sign-in, finished or not. Signed out, connect to nothing.
    fn reload(&mut self) {
        self.signet = None;
        match Identity::load_or_create(&self.dir) {
            Ok(identity) => if stored(&self.dir, &identity).is_signed_in() { self.connect(&identity); },
            Err(reason) => self.message = format!("Couldn't open this device's account: {reason}"),
        }
    }

    fn connect(&mut self, identity: &Identity) {
        self.signet = Some(Signet::with_connector(config(&self.dir), signet_keys(identity), self.connector.clone()));
    }

    /// Close the connection once nobody is signed in or signing in.
    fn release(&mut self) {
        if !self.busy() && !self.signed_in() { self.signet = None; }
    }

    pub fn signed_in(&self) -> bool { self.signet.as_ref().is_some_and(Signet::is_signed_in) }
    pub fn online_allowed(&self) -> bool { self.signet.as_ref().is_some_and(|s| s.is_signed_in() && s.attestation_json().is_some()) }
    pub fn name(&self) -> Option<String> { self.signet.as_ref().and_then(Signet::display_name) }
    pub fn signing_out(&self) -> bool { self.signing_out.is_some() }
    pub fn busy(&self) -> bool { self.login.is_some() || self.permission.is_some() || self.signing_out.is_some() }

    fn retire_key(&self) -> Result<(), String> {
        match std::fs::remove_file(self.dir.join("identity.key")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Couldn't replace this device's sign-in key: {e}")),
        }
    }

    /// Connect for a sign-in, on a runtime key that may still be used for one.
    fn connect_to_sign_in(&mut self) -> Result<(), String> {
        let load = |dir: &Path| Identity::load_or_create(dir).map_err(|e| format!("Couldn't open this device's account: {e}"));
        let mut identity = load(&self.dir)?;
        let used = {
            let stored = stored(&self.dir, &identity);
            !stored.is_signed_in() && stored.sign_in_refusal().is_some()
        };
        if used {
            self.signet = None;
            self.retire_key()?;
            identity = load(&self.dir)?;
        }
        if used || self.signet.is_none() { self.connect(&identity); }
        Ok(())
    }

    pub fn sign_in(&mut self) {
        if self.busy() || self.signed_in() { return; }
        if let Err(reason) = self.connect_to_sign_in() { self.message = reason; return; }
        if self.signed_in() {
            // An earlier sign-in was saved just as it was cancelled.
            self.message = "Signed in with My Signet.".into();
            return;
        }
        if let Some(s) = &self.signet {
            self.login = Some(s.sign_in_with_signet());
            self.message = "Connecting to My Signet…".into();
            self.link_ready = false;
        }
    }

    pub fn ask_online(&mut self) {
        if self.busy() || !self.signed_in() { return; }
        self.permission = self.signet.as_ref().map(Signet::ask_online_permission);
        self.wait_since = Some(Instant::now());
        self.link_ready = false;
        self.message = "Preparing the approval request…".into();
    }

    pub fn cancel(&mut self) {
        if let Some(login) = self.login.take() { login.cancel(); }
        if let Some(ask) = self.permission.take() { ask.cancel(); }
        self.link_ready = false;
        self.open_link = false;
        self.message = "Cancelled. You can try again.".into();
        self.release();
    }

    pub fn sign_out(&mut self) {
        self.cancel();
        if !self.signed_in() { return; }
        self.signing_out = self.signet.as_ref().map(Signet::sign_out);
        self.message = "Signing out…".into();
    }

    pub fn resume(&self) {
        if let Some(ask) = &self.permission { ask.reconnect(); }
    }

    pub fn reopen(&mut self) {
        // My Signet rejects an old permission link. Keep the original wait deadline.
        if self.permission.is_some() && self.link_at.is_some_and(|at| at.elapsed() >= Duration::from_secs(240)) {
            let remaining = self.signet.as_ref().map(Signet::permission_wait).unwrap_or_default()
                .saturating_sub(self.wait_since.map(|at| at.elapsed()).unwrap_or_default());
            if remaining < Duration::from_secs(30) {
                self.cancel();
                self.message = "No answer yet. Ask My Signet again.".into();
                return;
            }
            self.permission = self.signet.as_ref().map(|s| s.ask_online_permission_within(remaining));
            self.link_ready = false;
        } else { self.open_link = true; }
    }

    pub fn tick(&mut self, platform: &mut dyn crate::platform::Platform) {
        while let Some(event) = self.login.as_ref().and_then(SignIn::poll) {
            match event {
                SignInEvent::AwaitingApproval => {
                    self.link_ready = true; self.open_link = true;
                    self.message = "Approve the sign-in in My Signet, then come back here.".into();
                }
                SignInEvent::Connected { .. } | SignInEvent::AwaitingSignature => self.message = "Signed in. Finishing with My Signet…".into(),
                SignInEvent::Attested { .. } | SignInEvent::NoBunker { .. } => {
                    self.login = None; self.link_ready = false; self.message = "Signed in with My Signet.".into();
                }
                SignInEvent::AttestationFailed { reason } => {
                    self.login = None; self.link_ready = false;
                    self.message = format!("Signed in. Ask My Signet before playing online: {reason}");
                }
                SignInEvent::Failed { reason } => {
                    self.login = None; self.link_ready = false; self.message = reason;
                }
            }
        }
        while let Some(event) = self.permission.as_ref().and_then(PermissionAsk::poll) {
            match event {
                PermissionEvent::Waiting => {
                    self.link_at = Some(Instant::now()); self.link_ready = true; self.open_link = true;
                    self.message = "In My Signet, allow online play or ask your guardian. Keep My Signet open until they answer, then come back here.".into();
                }
                PermissionEvent::Approved(_) => {
                    self.permission = None; self.link_ready = false; self.message = "Online play approved.".into();
                }
                PermissionEvent::Denied => { self.permission = None; self.link_ready = false; self.message = "Not allowed this time. You can still race solo and nearby.".into(); }
                PermissionEvent::TimedOut => { self.permission = None; self.link_ready = false; self.message = "No answer yet. Ask again and keep My Signet open.".into(); }
                PermissionEvent::Failed { reason } => { self.permission = None; self.link_ready = false; self.message = reason; }
            }
        }
        if let Some(outcome) = self.signing_out.as_ref().and_then(Task::poll) {
            self.signing_out = None;
            if outcome.rotate_runtime_key {
                self.signet = None;
                if let Err(reason) = self.retire_key() { self.message = reason; return; }
                self.reload();
            }
            self.message = "Signed out. You can still race solo and nearby.".into();
        }
        self.release();
        if std::mem::take(&mut self.open_link) {
            let link = self.login.as_ref().map(SignIn::app_link)
                .or_else(|| self.permission.as_ref().map(PermissionAsk::app_link)).unwrap_or("");
            if !link.is_empty() {
                if let Err(reason) = platform.open_url(link) { self.message = reason; }
            }
        }
    }
}

fn load_identity(dir: &Path) -> Result<Identity, String> {
    Identity::load_or_create(dir).map_err(|e| format!("Couldn't create this phone's network key: {e}"))
}

/// Every online host and join path (a room code, a link, an invite, a Keep)
/// checks the saved approval again here, before opening sockets. The check is
/// of what is stored and connects to nothing itself.
pub fn identity_for_online(dir: &Path) -> Result<Identity, String> {
    let identity = load_identity(dir)?;
    let signet = stored(dir, &identity);
    if !signet.is_signed_in() { return Err("Sign in with My Signet to play online.".into()); }
    let attestation = signet.attestation_json().ok_or("Ask My Signet to approve online play first.")?;
    Ok(identity.with_attestation(attestation))
}

/// For games on the same Wi-Fi, and nothing else: with the approval if there
/// is a valid one, and as a guest (no attestation at all) if not.
pub fn identity_for_nearby(dir: &Path) -> Result<Identity, String> {
    let identity = load_identity(dir)?;
    let signet = stored(dir, &identity);
    Ok(match signet.attestation_json().filter(|_| signet.is_signed_in()) {
        Some(attestation) => identity.with_attestation(attestation),
        None => identity,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine as _;
    use decented_signet::relay::FakeNetwork;
    use nostr::{EventBuilder, Keys, Kind, PublicKey, Tag, Timestamp, UnsignedEvent, Url};
    use nostr::{nips::nip44, util::JsonUtil};
    use serde_json::{json, Value};
    use crate::platform::os::RecordingPlatform;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn signet_uses_the_transport_runtime_key() {
        let id = Identity::ephemeral();
        assert_eq!(signet_keys(&id).public_key().to_bytes(), id.pubkey().to_bytes());
    }

    const RELAY: &str = "wss://stampede-test.invalid";
    fn field(link: &str, key: &str) -> String {
        Url::parse(link).unwrap().query_pairs().find(|(k, _)| k == key).unwrap().1.into_owned()
    }
    fn response(net: &FakeNetwork, persona: &Keys, link: &str, permission: bool, allowed: bool) {
        respond(net, persona, link, permission, allowed, "Test racer");
    }
    fn respond(net: &FakeNetwork, persona: &Keys, link: &str, permission: bool, allowed: bool, name: &str) {
        let challenge = field(link, "challenge");
        let session = PublicKey::from_hex(&field(link, "sessionPubkey")).unwrap();
        let (body, status) = if !permission {
            let auth = EventBuilder::new(Kind::Custom(21236), "")
                .tags([Tag::parse(["challenge", &challenge]).unwrap(), Tag::parse(["origin", &field(link, "origin")]).unwrap()])
                .sign_with_keys(persona).unwrap();
            (json!({"type":"signet-auth-response", "requestId":challenge, "authEvent":auth, "displayName":name}), "approved")
        } else if allowed {
            let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(field(link, "template")).unwrap();
            let mut unsigned: Value = serde_json::from_slice(&raw).unwrap();
            unsigned["created_at"] = json!(Timestamp::now().as_secs());
            let event = serde_json::from_value::<UnsignedEvent>(unsigned).unwrap().sign_with_keys(persona).unwrap();
            (json!({"type":"signet-app-permission-response", "permission":"online-play", "challenge":challenge, "event":event}), "approved")
        } else {
            (json!({"type":"signet-app-permission-response", "permission":"online-play", "challenge":challenge, "denied":true}), "rejected")
        };
        let rumor = EventBuilder::new(Kind::Custom(29999), body.to_string())
            .tags([Tag::parse(["session", &challenge]).unwrap(), Tag::parse(["status", status]).unwrap()])
            .build(persona.public_key());
        // My Signet replies within the fresh request's relay filter; the generic
        // NIP-59 builder backdates a wrap by up to two days.
        let sealed = nip44::encrypt(persona.secret_key(), &session, rumor.as_json(), nip44::Version::V2).unwrap();
        let seal = EventBuilder::new(Kind::Seal, sealed).sign_with_keys(persona).unwrap();
        let ephemeral = Keys::generate();
        let wrapped = nip44::encrypt(ephemeral.secret_key(), &session, seal.as_json(), nip44::Version::V2).unwrap();
        let wrap = EventBuilder::new(Kind::GiftWrap, wrapped).tag(Tag::public_key(session)).sign_with_keys(&ephemeral).unwrap();
        assert!(net.hub(RELAY).publish(&wrap));
    }
    fn wait(account: &mut Account, platform: &mut RecordingPlatform, done: impl Fn(&Account, &RecordingPlatform) -> bool) {
        let until = Instant::now() + Duration::from_secs(8);
        while !done(account, platform) {
            account.tick(platform);
            assert!(Instant::now() < until, "timed out: {}", account.message);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// An account in `dir` signed in as `name`, with online play approved,
    /// answered by an in-memory My Signet (nothing leaves the process).
    pub(crate) fn approved_account(dir: &Path, name: &str) -> Account {
        let mut account = Account::open(dir);
        let identity = Identity::load_or_create(dir).unwrap();
        let net = FakeNetwork::new();
        let mut cfg = config(dir);
        cfg.relays = vec![RELAY.into()]; cfg.signin_relays = vec![RELAY.into()];
        account.signet = Some(Signet::with_connector(cfg, signet_keys(&identity), Arc::new(net.clone())));
        let mut platform = RecordingPlatform::default();
        let persona = Keys::generate();
        account.sign_in();
        wait(&mut account, &mut platform, |_, p| !p.opened.is_empty());
        respond(&net, &persona, &platform.opened[0], false, true, name);
        wait(&mut account, &mut platform, |a, _| a.signed_in() && !a.busy());
        account.ask_online();
        wait(&mut account, &mut platform, |_, p| p.opened.len() >= 2);
        respond(&net, &persona, &platform.opened[1], true, true, name);
        wait(&mut account, &mut platform, |a, _| a.online_allowed() && !a.busy());
        account
    }

    /// Sign out and see it through.
    pub(crate) fn sign_out(account: &mut Account) {
        account.sign_out();
        wait(account, &mut RecordingPlatform::default(), |a, _| !a.busy());
    }

    /// In-memory relays that count the connections made and still held.
    #[derive(Clone, Default)]
    struct Counted { net: FakeNetwork, made: Arc<AtomicUsize>, held: Arc<AtomicUsize> }
    struct Held(Arc<dyn Relay>, Arc<AtomicUsize>);
    impl Drop for Held { fn drop(&mut self) { self.1.fetch_sub(1, Ordering::SeqCst); } }
    impl Relay for Held {
        fn publish(&self, ev: &nostr::Event) { self.0.publish(ev) }
        fn publish_acked(&self, ev: &nostr::Event) -> PublishAck { self.0.publish_acked(ev) }
        fn subscribe(&self, filters: Vec<nostr::Filter>) -> Subscription { self.0.subscribe(filters) }
        fn urls(&self) -> Vec<String> { self.0.urls() }
    }
    impl Connector for Counted {
        fn connect(&self, _: &[String]) -> Arc<dyn Relay> {
            self.made.fetch_add(1, Ordering::SeqCst); self.held.fetch_add(1, Ordering::SeqCst);
            Arc::new(Held(self.net.connect(&[RELAY.into()]), self.held.clone()))
        }
    }
    impl Counted {
        fn made(&self) -> usize { self.made.load(Ordering::SeqCst) }
        fn held(&self) -> usize { self.held.load(Ordering::SeqCst) }
        fn account(&self, dir: &Path) -> Account { Account::open_with(dir, Arc::new(self.clone())) }
    }
    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stampede-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A real relay on this machine: how often it is dialled while `run`'s result lives.
    fn relay_dials<T>(run: impl FnOnce() -> T) -> usize {
        let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        relay.set_nonblocking(true).unwrap();
        crate::platform::set_relays(vec![format!("ws://{}", relay.local_addr().unwrap())]);
        let _held = run();
        let (t, mut dials) = (Instant::now(), 0);
        while t.elapsed() < Duration::from_millis(1500) {
            if relay.accept().is_ok() { dials += 1; }
            std::thread::sleep(Duration::from_millis(5));
        }
        dials
    }

    #[test]
    fn signed_out_neither_launch_nor_a_nearby_game_dials_a_relay() {
        use crate::online::OnlineSession;
        let dir = fresh_dir("signed-out-dials");
        let before = crate::platform::relays();
        let launch = relay_dials(|| { let a = Account::open(&dir); assert!(!a.signed_in()); a });
        let host = relay_dials(|| OnlineSession::host_nearby(&dir, "Guest", 0, Default::default()).unwrap());
        let room = decented_net::LanRoom { name: "x".into(), code: "KWTQPM".into(), player_count: 1, max_players: 8,
            addr: std::net::SocketAddr::from(([127, 0, 0, 1], 9)), token: "00".repeat(32) };
        let join = relay_dials(|| OnlineSession::join_nearby(&dir, &room, "Guest", 0).unwrap());
        crate::platform::set_relays(before);
        assert_eq!((launch, host, join), (0, 0, 0), "launch, host nearby, join nearby");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_sign_in_connects_and_cancelling_it_closes_the_connection() {
        let dir = fresh_dir("cancel-closes");
        let relays = Counted::default();
        let mut account = relays.account(&dir);
        let mut platform = RecordingPlatform::default();
        account.tick(&mut platform); account.resume();
        assert_eq!(relays.made(), 0, "signed out");
        for round in 1..=2 {
            account.sign_in();
            wait(&mut account, &mut platform, |_, p| p.opened.len() == round);
            assert!(relays.held() > 0);
            account.cancel();
            assert!(!account.busy() && !account.signed_in());
            wait(&mut account, &mut platform, |_, _| relays.held() == 0);
        }
        // The second request still works to the end.
        account.sign_in();
        wait(&mut account, &mut platform, |_, p| p.opened.len() == 3);
        response(&relays.net, &Keys::generate(), &platform.opened[2], false, true);
        wait(&mut account, &mut platform, |a, _| a.signed_in() && !a.busy());
        assert!(relays.held() > 0, "signed in stays connected");
        sign_out(&mut account);
        wait(&mut account, &mut platform, |_, _| relays.held() == 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_killed_app_takes_up_a_saved_sign_in_and_can_start_an_unanswered_one_again() {
        let dir = fresh_dir("killed-sign-in");
        let relays = Counted::default();
        let mut platform = RecordingPlatform::default();
        let persona = Keys::generate();
        // Killed while My Signet was still being asked: signed out, and quiet.
        let mut account = relays.account(&dir);
        account.sign_in();
        wait(&mut account, &mut platform, |_, p| !p.opened.is_empty());
        drop(account);
        let made = relays.made();
        let mut account = relays.account(&dir);
        assert!(!account.signed_in());
        assert_eq!(relays.made(), made);
        account.sign_in();
        wait(&mut account, &mut platform, |_, p| p.opened.len() == 2);
        response(&relays.net, &persona, &platform.opened[1], false, true);
        wait(&mut account, &mut platform, |a, _| a.signed_in());
        // Killed between the sign-in and the approval for online play.
        drop(account);
        let made = relays.made();
        let mut account = relays.account(&dir);
        assert!(account.signed_in() && !account.online_allowed());
        assert!(relays.made() > made, "a signed-in player connects at launch");
        // The approval, and asking for it again later, both still work.
        for asked in 3..=4 {
            account.ask_online();
            wait(&mut account, &mut platform, |_, p| p.opened.len() == asked);
            response(&relays.net, &persona, &platform.opened[asked - 1], true, true);
            wait(&mut account, &mut platform, |a, _| !a.busy());
            assert!(account.online_allowed(), "{}", account.message);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_key_used_by_an_earlier_sign_in_is_replaced_before_connecting() {
        let dir = fresh_dir("used-key");
        let relays = Counted::default();
        let mut account = relays.account(&dir);
        let mut platform = RecordingPlatform::default();
        account.sign_in();
        wait(&mut account, &mut platform, |_, p| p.opened.len() == 1);
        response(&relays.net, &Keys::generate(), &platform.opened[0], false, true);
        wait(&mut account, &mut platform, |a, _| a.signed_in() && !a.busy());
        drop(account);
        // The sign-in is gone but its key is still marked as used.
        for f in ["session.json", "signin.json"] { let _ = std::fs::remove_file(dir.join("signet").join(f)); }
        let old = Identity::load_or_create(&dir).unwrap().pubkey();
        let mut account = relays.account(&dir);
        assert!(!account.signed_in());
        assert!(stored(&dir, &Identity::load_or_create(&dir).unwrap()).sign_in_refusal().is_some(), "the case under test");
        account.sign_in();
        assert_ne!(Identity::load_or_create(&dir).unwrap().pubkey(), old);
        wait(&mut account, &mut platform, |_, p| p.opened.len() == 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nearby_needs_no_account_and_carries_an_approval_only_while_it_is_valid() {
        let dir = std::env::temp_dir().join(format!("stampede-nearby-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fresh = identity_for_nearby(&dir).unwrap();
        assert!(fresh.attestation().is_none(), "a guest sends nothing");
        assert_eq!(identity_for_online(&dir).err().as_deref(), Some("Sign in with My Signet to play online."));
        assert_eq!(identity_for_nearby(&dir).unwrap().pubkey(), fresh.pubkey(), "the same phone each time");
        let mut account = approved_account(&dir, "Test racer");
        assert!(identity_for_nearby(&dir).unwrap().attestation().is_some());
        assert!(identity_for_online(&dir).is_ok());
        sign_out(&mut account);
        assert!(identity_for_nearby(&dir).unwrap().attestation().is_none());
        assert!(identity_for_online(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dependant_login_does_not_allow_online_until_a_signed_approval_and_survives_restart() {
        let dir = std::env::temp_dir().join(format!("stampede-signet-flow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut account = Account::open(&dir);
        let identity = Identity::load_or_create(&dir).unwrap();
        let net = FakeNetwork::new();
        let mut cfg = config(&dir);
        cfg.relays = vec![RELAY.into()]; cfg.signin_relays = vec![RELAY.into()];
        account.signet = Some(Signet::with_connector(cfg, signet_keys(&identity), Arc::new(net.clone())));
        let mut platform = RecordingPlatform::default();
        let persona = Keys::generate();
        account.sign_in();
        wait(&mut account, &mut platform, |_, p| !p.opened.is_empty());
        assert_eq!(field(&platform.opened[0], "name"), "Stampede");
        response(&net, &persona, &platform.opened[0], false, true);
        wait(&mut account, &mut platform, |a, _| a.signed_in() && !a.busy());
        assert_eq!(account.name().as_deref(), Some("Test racer"));
        assert!(!account.online_allowed());
        assert!(identity_for_online(&dir).is_err());
        account.ask_online();
        wait(&mut account, &mut platform, |_, p| p.opened.len() >= 2);
        response(&net, &persona, &platform.opened[1], true, false);
        wait(&mut account, &mut platform, |a, _| !a.busy());
        assert!(!account.online_allowed());
        assert!(account.signed_in());
        account.ask_online();
        wait(&mut account, &mut platform, |_, p| p.opened.len() >= 3);
        response(&net, &persona, &platform.opened[2], true, true);
        wait(&mut account, &mut platform, |a, _| !a.busy());
        assert!(account.online_allowed());
        assert!(identity_for_online(&dir).unwrap().attestation().is_some());
        let restored = Account::open_with(&dir, Arc::new(net.clone()));
        assert!(restored.signed_in()); assert!(restored.online_allowed());
        drop(restored);
        account.sign_out();
        wait(&mut account, &mut platform, |a, _| !a.busy());
        assert!(!account.signed_in()); assert!(!account.online_allowed());
        assert_ne!(Identity::load_or_create(&dir).unwrap().pubkey(), identity.pubkey());
        assert!(identity_for_online(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
