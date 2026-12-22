//! The bus object. Slow work (pairing, discovery, KDE Connect calls) runs on its own threads; they change the
//! shared state and send a notice to one notifier thread, which emits `PropertiesChanged` (names in
//! `invalidated_properties`; clients read the values with `Get`/`GetAll`) and `PairingRequested`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::zvariant::{OwnedValue, Value};

use crate::kdeconnect::KdeConnect;
use crate::session::{nearby_entry, EndReason, Session, Step};
use crate::{Backend, Callers, Canceller, Comparison, Entry, Grants, Kind, NearbyDevice, PairedDevice, INTERFACE, PATH};

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "com.oniimediaworks.rainbow.Devices1.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// The session id is not the current one, or the session is not at a step where this call means anything.
    StaleSession(String),
    /// The caller is not one of the programs allowed to change trust.
    NotAuthorized(String),
    NotFound(String),
    /// The network explanation has not been acknowledged yet (`AcknowledgeNetwork`).
    NetworkNotAcknowledged(String),
    InvalidArgument(String),
    Failed(String),
}

enum Notice {
    Changed(Vec<&'static str>),
    PairingRequested(String, HashMap<String, Value<'static>>),
    Stop,
}

struct State {
    status: &'static str,
    status_message: String,
    paired: Vec<PairedDevice>,
    nearby: Vec<NearbyDevice>,
    session: Option<Session>,
    /// Cancels the blocking work of the current session (an invitation wait, an offer, a comparison).
    cancels: Vec<Canceller>,
    comparison: Option<Box<dyn Comparison>>,
}

struct Shared {
    backend: Arc<dyn Backend>,
    grants: Grants,
    callers: Callers,
    kind: Kind,
    kde: Option<KdeConnect>,
    state: Mutex<State>,
    notices: Mutex<mpsc::Sender<Notice>>,
    counter: AtomicU64,
    stopping: AtomicBool,
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self, names: &[&'static str]) {
        let _ = self.notices.lock().unwrap_or_else(|e| e.into_inner()).send(Notice::Changed(names.to_vec()));
    }

    fn refresh(self: &Arc<Self>) {
        let read = self.backend.paired();
        {
            let mut s = self.state();
            match read {
                Ok(list) => {
                    s.paired = list;
                    s.status = "ready";
                    s.status_message.clear();
                }
                Err(e) => {
                    s.status = "read-failed";
                    s.status_message = e;
                }
            }
        }
        self.changed(&["State", "StateMessage", "Paired"]);
    }

    /// Changes the current session if its id is `id`; `false` when it is not the current one any more.
    fn with_session(&self, id: &str, f: impl FnOnce(&mut Session)) -> bool {
        let done = {
            let mut s = self.state();
            match s.session.as_mut() {
                Some(session) if session.id == id => {
                    f(session);
                    if session.finished() {
                        s.cancels.clear();
                        s.comparison = None;
                        s.nearby.clear();
                    }
                    true
                }
                _ => false,
            }
        };
        if done {
            self.changed(&["Session", "Nearby"]);
        }
        done
    }

    fn end(&self, id: &str, reason: EndReason, message: &str) {
        self.with_session(id, |s| {
            if !s.finished() {
                s.end(reason, message)
            }
        });
    }

    fn succeed(self: &Arc<Self>, id: &str, name: &str) {
        self.with_session(id, |s| s.succeed(name));
        self.refresh();
    }

    /// A comparison started: shows its code, keeps it for the person's answer and lets Cancel stop it.
    fn comparing(&self, id: &str, comparison: Box<dyn Comparison>) {
        let canceller: Canceller = Arc::from(comparison.canceller());
        let (code, name) = (comparison.code(), comparison.peer_name());
        let mut peer_entry = None;
        {
            let mut s = self.state();
            let current = s.session.as_ref().is_some_and(|x| x.id == id && !x.finished());
            if !current {
                drop(s);
                canceller();
                return;
            }
            // The other waits of this session (an invitation shown beside the offer) end here.
            for c in s.cancels.drain(..) {
                c();
            }
            s.cancels.push(canceller);
            let session = s.session.as_mut().expect("checked above");
            session.step = Step::Compare;
            session.comparison = code;
            session.code.clear();
            session.qr.clear();
            if session.peer.is_none() || !name.is_empty() {
                session.peer = Some(NearbyDevice { id: String::new(), name, kind: Kind::Computer, address: String::new() });
            }
            if let Some(p) = &session.peer {
                peer_entry = Some(nearby_entry(p));
            }
            s.comparison = Some(comparison);
        }
        self.changed(&["Session"]);
        if let Some(peer) = peer_entry {
            let _ = self.notices.lock().unwrap_or_else(|e| e.into_inner()).send(Notice::PairingRequested(id.to_string(), peer));
        }
    }

    fn new_session(self: &Arc<Self>) -> String {
        let id = format!("s{}", self.counter.fetch_add(1, Ordering::Relaxed) + 1);
        {
            let mut s = self.state();
            for c in s.cancels.drain(..) {
                c();
            }
            s.comparison = None;
            s.nearby.clear();
            s.session = Some(Session::new(id.clone()));
        }
        self.changed(&["Session", "Nearby"]);
        let me = self.clone();
        let sid = id.clone();
        std::thread::spawn(move || me.discover(&sid));
        id
    }

    /// Looks for nearby devices while the session is choosing.
    fn discover(self: Arc<Self>, id: &str) {
        loop {
            let choosing = |me: &Shared| me.state().session.as_ref().is_some_and(|s| s.id == id && s.step == Step::Choose);
            if !choosing(&self) || self.stopping.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(found) = self.backend.nearby() {
                if !choosing(&self) {
                    return;
                }
                self.state().nearby = found;
                self.changed(&["Nearby"]);
            }
            std::thread::sleep(Duration::from_secs(4));
        }
    }

    /// Checks that `session` is the current one and at one of `steps`.
    fn current(&self, session: &str, steps: &[Step]) -> Result<(), Error> {
        let s = self.state();
        match s.session.as_ref() {
            Some(x) if x.id == session && steps.contains(&x.step) => Ok(()),
            _ => Err(Error::StaleSession(format!("{session} is not a pairing session waiting for this"))),
        }
    }

    fn kdeconnect_status(&self, peer: &str) -> &'static str {
        let Some(id) = self.grants.kdeconnect_id(peer) else { return "pending" };
        match &self.kde {
            Some(k) if k.running() => match k.is_paired(&id) {
                Some(true) => "paired",
                _ => "pending",
            },
            _ => "not-running",
        }
    }

    fn kde(&self) -> Result<&KdeConnect, Error> {
        match &self.kde {
            Some(k) if k.running() => Ok(k),
            _ => Err(Error::Failed("KDE Connect is not running".into())),
        }
    }

    fn kde_id(&self, peer: &str) -> Result<String, Error> {
        self.grants.kdeconnect_id(peer).ok_or_else(|| Error::Failed("KDE Connect has not paired with this device yet".into()))
    }
}

fn entry(pairs: Vec<(&str, Value<'_>)>) -> Entry {
    pairs.into_iter().filter_map(|(k, v)| v.try_to_owned().ok().map(|v: OwnedValue| (k.to_string(), v))).collect()
}

/// Reads the caller's executable from the bus (or, on a direct connection, the socket's) peer credentials.
async fn caller_exe(conn: &zbus::Connection, hdr: &zbus::message::Header<'_>) -> Result<std::path::PathBuf, Error> {
    let pid = match hdr.sender() {
        Some(sender) => {
            let dbus = zbus::fdo::DBusProxy::new(conn).await?;
            dbus.get_connection_unix_process_id(sender.clone().into()).await.map_err(zbus::Error::from)?
        }
        None => conn
            .peer_creds()
            .await
            .map_err(|e| Error::Failed(e.to_string()))?
            .process_id()
            .ok_or_else(|| Error::NotAuthorized("the caller's process is unknown".into()))?,
    };
    std::fs::read_link(format!("/proc/{pid}/exe")).map_err(|_| Error::NotAuthorized("the caller's program cannot be read".into()))
}

pub struct Devices {
    shared: Arc<Shared>,
}

impl Devices {
    async fn authorize(&self, conn: &zbus::Connection, hdr: &zbus::message::Header<'_>, what: &str) -> Result<(), Error> {
        let exe = caller_exe(conn, hdr).await?;
        if self.shared.callers.allows(&exe) {
            Ok(())
        } else {
            eprintln!("Devices: refused {what} from {}", exe.display());
            Err(Error::NotAuthorized(format!("only the Devices settings page may {what}")))
        }
    }
}

#[zbus::interface(name = "com.oniimediaworks.rainbow.Devices1")]
impl Devices {
    #[zbus(property)]
    fn this_device(&self) -> Entry {
        let b = &self.shared.backend;
        let id = b.this_id();
        entry(vec![
            ("id", Value::from(id.clone())),
            ("name", Value::from(b.this_name())),
            ("kind", Value::from(self.shared.kind.as_str())),
            ("fingerprint", Value::from(id)),
        ])
    }

    #[zbus(property)]
    fn state(&self) -> String {
        self.shared.state().status.to_string()
    }

    #[zbus(property)]
    fn state_message(&self) -> String {
        self.shared.state().status_message.clone()
    }

    #[zbus(property)]
    fn paired(&self) -> Vec<Entry> {
        let paired = self.shared.state().paired.clone();
        paired
            .iter()
            .map(|d| {
                entry(vec![
                    ("id", Value::from(d.id.clone())),
                    ("name", Value::from(d.name.clone())),
                    ("kind", Value::from(d.kind.as_str())),
                    ("fingerprint", Value::from(d.id.clone())),
                    ("connection", Value::from(if d.connected { "connected" } else { "unreachable" })),
                    ("kdeconnect", Value::from(self.shared.kdeconnect_status(&d.id))),
                    ("kdeconnect_id", Value::from(self.shared.grants.kdeconnect_id(&d.id).unwrap_or_default())),
                ])
            })
            .collect()
    }

    #[zbus(property)]
    fn nearby(&self) -> Vec<Entry> {
        let nearby = self.shared.state().nearby.clone();
        nearby.iter().map(|p| nearby_entry(p).into_iter().filter_map(|(k, v)| v.try_to_owned().ok().map(|v| (k, v))).collect()).collect()
    }

    #[zbus(property)]
    fn network_acknowledged(&self) -> bool {
        self.shared.grants.network_acknowledged()
    }

    #[zbus(property)]
    fn session(&self) -> Entry {
        self.shared.state().session.as_ref().map(Session::to_entry).unwrap_or_default()
    }

    fn refresh(&self) {
        let me = self.shared.clone();
        std::thread::spawn(move || me.refresh());
    }

    fn rename(&self, name: String) -> Result<(), Error> {
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 64 {
            return Err(Error::InvalidArgument("a name has 1 to 64 characters".into()));
        }
        self.shared.backend.rename(&name).map_err(Error::Failed)?;
        self.shared.changed(&["ThisDevice"]);
        Ok(())
    }

    fn acknowledge_network(&self) {
        self.shared.grants.acknowledge_network();
        self.shared.changed(&["NetworkAcknowledged"]);
    }

    fn start_pairing(&self) -> Result<String, Error> {
        if !self.shared.grants.network_acknowledged() {
            return Err(Error::NetworkNotAcknowledged("show the network explanation and call AcknowledgeNetwork first".into()));
        }
        Ok(self.shared.new_session())
    }

    /// Shows an invitation (address, code, QR text) and, beside it, offers to pair by comparing codes, so the
    /// other device can type the code or pick this one from its list.
    fn invite(&self, session: String) -> Result<(), Error> {
        self.shared.current(&session, &[Step::Choose])?;
        let invitation = self.shared.backend.invite().map_err(Error::Failed)?;
        self.shared.with_session(&session, |s| {
            s.step = Step::Invite;
            s.address = invitation.address.clone();
            s.code = invitation.code.clone();
            s.qr = invitation.qr.clone();
            s.expires = invitation.expires;
        });
        let me = self.shared.clone();
        let sid = session.clone();
        std::thread::spawn(move || {
            let mut keep = |c: Canceller| me.state().cancels.push(c);
            match me.backend.wait_invitation(&mut keep) {
                Ok(name) => me.succeed(&sid, &name),
                Err(e) => {
                    // An offer that turned into a comparison cancels this wait; that is not the session's end.
                    let comparing = me.state().session.as_ref().is_some_and(|s| s.id == sid && s.step != Step::Invite);
                    if !comparing {
                        me.end(&sid, EndReason::from_error(&e), &e);
                    }
                }
            }
        });
        let me = self.shared.clone();
        std::thread::spawn(move || {
            let mut keep = |c: Canceller| me.state().cancels.push(c);
            if let Ok(comparison) = me.backend.offer_and_accept(&mut keep) {
                me.comparing(&session, comparison);
            }
        });
        Ok(())
    }

    fn select(&self, session: String, peer: String) -> Result<(), Error> {
        self.shared.current(&session, &[Step::Choose])?;
        let found = self.shared.state().nearby.iter().find(|p| p.id == peer).cloned();
        let found = found.ok_or_else(|| Error::NotFound("that device is not in the nearby list".into()))?;
        self.shared.with_session(&session, |s| {
            s.step = Step::Progress;
            s.peer = Some(found.clone());
        });
        let me = self.shared.clone();
        std::thread::spawn(move || match me.backend.pick(&found) {
            Ok(c) => me.comparing(&session, c),
            Err(e) => me.end(&session, EndReason::from_error(&e), &e),
        });
        Ok(())
    }

    fn join(&self, session: String, address: String, code: String) -> Result<(), Error> {
        self.shared.current(&session, &[Step::Choose])?;
        if address.trim().is_empty() || code.trim().is_empty() {
            return Err(Error::InvalidArgument("both the address and the code are needed".into()));
        }
        self.shared.with_session(&session, |s| s.step = Step::Progress);
        let me = self.shared.clone();
        std::thread::spawn(move || match me.backend.join(address.trim(), code.trim()) {
            Ok(name) => me.succeed(&session, &name),
            Err(e) => me.end(&session, EndReason::from_error(&e), &e),
        });
        Ok(())
    }

    async fn accept(
        &self,
        session: String,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), Error> {
        self.authorize(conn, &hdr, "confirm a pairing").await?;
        self.answer(session, true)
    }

    fn reject(&self, session: String) -> Result<(), Error> {
        self.answer(session, false)
    }

    fn cancel(&self, session: String) -> Result<(), Error> {
        let cancels = {
            let mut s = self.shared.state();
            match s.session.as_ref() {
                Some(x) if x.id == session && !x.finished() => {}
                _ => return Err(Error::StaleSession(format!("{session} is not running"))),
            }
            s.comparison = None;
            std::mem::take(&mut s.cancels)
        };
        for c in cancels {
            c();
        }
        self.shared.end(&session, EndReason::Cancelled, "Pairing stopped.");
        Ok(())
    }

    fn retry(&self, session: String) -> Result<String, Error> {
        self.shared.current(&session, &[Step::Ended, Step::Success])?;
        Ok(self.shared.new_session())
    }

    /// Unpairs everywhere at once: the shared trust store (Onii Rainbow and Windowcast) and KDE Connect.
    async fn forget(
        &self,
        peer: String,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), Error> {
        self.authorize(conn, &hdr, "forget a device").await?;
        if !self.shared.state().paired.iter().any(|d| d.id == peer) {
            return Err(Error::NotFound("that device is not paired".into()));
        }
        self.shared.backend.forget(&peer).map_err(Error::Failed)?;
        if let (Some(id), Ok(k)) = (self.shared.grants.kdeconnect_id(&peer), self.shared.kde()) {
            if let Err(e) = k.unpair(&id) {
                eprintln!("Devices: KDE Connect could not unpair the forgotten device: {e}");
            }
        }
        self.shared.grants.forget(&peer);
        let me = self.shared.clone();
        std::thread::spawn(move || me.refresh());
        Ok(())
    }

    fn retry_kde_connect(&self, peer: String) -> Result<(), Error> {
        let id = self.shared.kde_id(&peer)?;
        self.shared.kde()?.request_pairing(&id).map_err(Error::Failed)?;
        self.shared.changed(&["Paired"]);
        Ok(())
    }

    fn get_grants(&self, peer: String) -> HashMap<String, bool> {
        self.shared.grants.of(&peer).into_iter().collect()
    }

    async fn set_grant(
        &self,
        peer: String,
        grant: String,
        allowed: bool,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), Error> {
        self.authorize(conn, &hdr, "change what a device may do").await?;
        if !crate::GRANTS.contains(&grant.as_str()) {
            return Err(Error::InvalidArgument(format!("unknown grant {grant}")));
        }
        if !self.shared.state().paired.iter().any(|d| d.id == peer) {
            return Err(Error::NotFound("that device is not paired".into()));
        }
        self.shared.grants.set(&peer, &grant, allowed);
        Ok(())
    }

    fn ring(&self, peer: String) -> Result<(), Error> {
        let id = self.shared.kde_id(&peer)?;
        self.shared.kde()?.ring(&id).map_err(Error::Failed)
    }

    fn send_file(&self, peer: String, uri: String) -> Result<(), Error> {
        let id = self.shared.kde_id(&peer)?;
        self.shared.kde()?.share(&id, &uri).map_err(Error::Failed)
    }

    /// Declared for introspection; the notifier thread emits it.
    #[allow(dead_code)]
    #[zbus(signal)]
    async fn pairing_requested(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        session: &str,
        peer: HashMap<String, Value<'_>>,
    ) -> zbus::Result<()>;
}

impl Devices {
    fn answer(&self, session: String, same: bool) -> Result<(), Error> {
        let comparison = {
            let mut s = self.shared.state();
            match s.session.as_ref() {
                Some(x) if x.id == session && x.step == Step::Compare => {}
                _ => return Err(Error::StaleSession(format!("{session} is not comparing codes"))),
            }
            s.comparison.take()
        };
        let comparison = comparison.ok_or_else(|| Error::StaleSession("this comparison was already answered".into()))?;
        self.shared.with_session(&session, |s| s.step = Step::Progress);
        let me = self.shared.clone();
        std::thread::spawn(move || match comparison.finish(same) {
            Ok(name) if same => me.succeed(&session, &name),
            Ok(_) => me.end(&session, EndReason::Rejected, "Nothing was paired."),
            Err(e) => {
                let reason = if same { EndReason::from_error(&e) } else { EndReason::Rejected };
                me.end(&session, reason, &e)
            }
        });
        Ok(())
    }
}

/// A running service. Dropping it stops the notifier; the connection closes with it.
pub struct Served {
    pub connection: zbus::blocking::Connection,
    shared: Arc<Shared>,
    notifier: Option<std::thread::JoinHandle<()>>,
}

impl Served {
    /// Records the KDE Connect id the device `peer` told this one over the verified channel, and asks KDE Connect
    /// to pair with it (#1012 5.4). A failure leaves the Rainbow pairing as it is.
    pub fn learn_kdeconnect_id(&self, peer: &str, kdeconnect_id: &str) {
        self.shared.grants.set_kdeconnect_id(peer, kdeconnect_id);
        if let Ok(k) = self.shared.kde() {
            let _ = k.accept_pairing(kdeconnect_id).or_else(|_| k.request_pairing(kdeconnect_id));
        }
        self.shared.changed(&["Paired"]);
    }

    /// This device's own KDE Connect id, to send to a newly paired device.
    pub fn own_kdeconnect_id(&self) -> Option<String> {
        self.shared.kde().ok().and_then(|k| k.self_id().ok())
    }

    /// Re-reads the paired list (after the host paired or forgot a device on its own).
    pub fn refresh(&self) {
        self.shared.refresh();
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Relaxed);
        let _ = self.shared.notices.lock().unwrap_or_else(|e| e.into_inner()).send(Notice::Stop);
        if let Some(t) = self.notifier.take() {
            let _ = t.join();
        }
    }
}

/// Serves on the login session bus under [`crate::NAME`]. Fails when another process already owns the name
/// (another session's agent, #1004), and never replaces it.
pub fn serve(backend: Arc<dyn Backend>, grants: Grants, callers: Callers) -> zbus::Result<Served> {
    let kde = zbus::blocking::Connection::session().ok().map(KdeConnect::new);
    serve_on(zbus::blocking::connection::Builder::session()?, Some(crate::NAME), backend, grants, callers, kde)
}

/// Serves on the connection `builder` makes (tests use a direct connection), with an optional KDE Connect bridge.
/// With `name`, the name is requested without queueing and without allowing anyone to replace this owner; the
/// call fails when it is already owned.
pub fn serve_on(
    builder: zbus::blocking::connection::Builder<'_>,
    name: Option<&str>,
    backend: Arc<dyn Backend>,
    grants: Grants,
    callers: Callers,
    kde: Option<KdeConnect>,
) -> zbus::Result<Served> {
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Shared {
        backend,
        grants,
        callers,
        kind: Kind::of_this_machine(),
        kde,
        state: Mutex::new(State {
            status: "loading",
            status_message: String::new(),
            paired: Vec::new(),
            nearby: Vec::new(),
            session: None,
            cancels: Vec::new(),
            comparison: None,
        }),
        notices: Mutex::new(tx),
        counter: AtomicU64::new(0),
        stopping: AtomicBool::new(false),
    });
    let connection = builder.serve_at(PATH, Devices { shared: shared.clone() })?.build()?;
    if let Some(name) = name {
        let reply = connection.request_name_with_flags(name, zbus::fdo::RequestNameFlags::DoNotQueue.into())?;
        if reply != zbus::fdo::RequestNameReply::PrimaryOwner {
            return Err(zbus::Error::NameTaken);
        }
    }
    let conn = connection.clone();
    let notifier = std::thread::spawn(move || {
        while let Ok(notice) = rx.recv() {
            match notice {
                Notice::Stop => return,
                Notice::Changed(names) => {
                    let changed: HashMap<&str, Value<'_>> = HashMap::new();
                    let _ = conn.emit_signal(
                        None::<&str>,
                        PATH,
                        "org.freedesktop.DBus.Properties",
                        "PropertiesChanged",
                        &(INTERFACE, changed, names),
                    );
                }
                Notice::PairingRequested(session, peer) => {
                    let _ = conn.emit_signal(None::<&str>, PATH, INTERFACE, "PairingRequested", &(session, peer));
                }
            }
        }
    });
    let served = Served { connection, shared: shared.clone(), notifier: Some(notifier) };
    let me = shared.clone();
    std::thread::spawn(move || {
        me.refresh();
        // Connection states change without a pairing; the list is re-read now and then.
        while !me.stopping.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(30));
            if !me.stopping.load(Ordering::Relaxed) {
                me.refresh();
            }
        }
    });
    Ok(served)
}
