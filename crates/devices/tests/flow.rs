//! Linux only: the service runs on Linux login session buses, and the test starts a private dbus-daemon.
#![cfg(target_os = "linux")]

//! Devices1 against a fake backend, on a private dbus-daemon: list states, an invite → compare → accept flow,
//! join, cancel and stale ids, Forget, grants, and refusal of trust changes from a program that is not allowed.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droidtop_agent_devices::*;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

struct Bus {
    child: Child,
    address: String,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn bus() -> Bus {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon must be installed for this test");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    Bus { child, address: line.trim().to_string() }
}

struct FakeComparison {
    finished: Arc<Mutex<Option<bool>>>,
}

impl Comparison for FakeComparison {
    fn code(&self) -> String {
        "482913".into()
    }
    fn peer_name(&self) -> String {
        "Desk".into()
    }
    fn finish(self: Box<Self>, same: bool) -> Result<String, String> {
        *self.finished.lock().unwrap() = Some(same);
        if same {
            Ok("Desk".into())
        } else {
            Err("Nothing was paired: the codes were not the same".into())
        }
    }
    fn canceller(&self) -> Box<dyn Fn() + Send + Sync> {
        Box::new(|| {})
    }
}

#[derive(Default)]
struct Fake {
    paired: Mutex<Vec<PairedDevice>>,
    forgotten: Mutex<Vec<String>>,
    finished: Arc<Mutex<Option<bool>>>,
    cancelled: Arc<AtomicBool>,
}

impl Backend for Fake {
    fn this_id(&self) -> String {
        "ab".repeat(32)
    }
    fn this_name(&self) -> String {
        "Phone".into()
    }
    fn rename(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn paired(&self) -> Result<Vec<PairedDevice>, String> {
        Ok(self.paired.lock().unwrap().clone())
    }
    fn forget(&self, id: &str) -> Result<(), String> {
        self.forgotten.lock().unwrap().push(id.into());
        self.paired.lock().unwrap().retain(|d| d.id != id);
        Ok(())
    }
    fn nearby(&self) -> Result<Vec<NearbyDevice>, String> {
        Ok(vec![NearbyDevice { id: "cd".repeat(32), name: "Desk".into(), kind: Kind::Computer, address: "10.0.0.2:1".into() }])
    }
    fn invite(&self) -> Result<Invitation, String> {
        Ok(Invitation { address: "10.0.0.5:44100".into(), code: "123456".into(), qr: "droidtop-pair:x".into(), expires: 1 })
    }
    fn wait_invitation(&self, set_cancel: &mut dyn FnMut(Canceller)) -> Result<String, String> {
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        let c = self.cancelled.clone();
        set_cancel(Arc::new(move || {
            f.store(true, Ordering::SeqCst);
            c.store(true, Ordering::SeqCst);
        }));
        let start = Instant::now();
        while !flag.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        Err("Pairing stopped.".into())
    }
    fn offer_and_accept(&self, _: &mut dyn FnMut(Canceller)) -> Result<Box<dyn Comparison>, String> {
        std::thread::sleep(Duration::from_millis(300));
        Ok(Box::new(FakeComparison { finished: self.finished.clone() }))
    }
    fn pick(&self, _: &NearbyDevice) -> Result<Box<dyn Comparison>, String> {
        Ok(Box::new(FakeComparison { finished: self.finished.clone() }))
    }
    fn join(&self, _: &str, code: &str) -> Result<String, String> {
        if code == "000000" {
            return Err("That code is wrong".into());
        }
        self.paired.lock().unwrap().push(PairedDevice { id: "ef".repeat(32), name: "Deck".into(), kind: Kind::Handheld, connected: true });
        Ok("Deck".into())
    }
}

fn prop<T: TryFrom<OwnedValue>>(c: &Connection, name: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    let reply = c
        .call_method(Some(NAME), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(INTERFACE, name))
        .unwrap_or_else(|e| panic!("Get {name}: {e}"));
    let v: OwnedValue = reply.body().deserialize().unwrap();
    T::try_from(v).unwrap()
}

fn session(c: &Connection) -> HashMap<String, OwnedValue> {
    prop(c, "Session")
}

fn text(m: &HashMap<String, OwnedValue>, k: &str) -> String {
    m.get(k).and_then(|v| String::try_from(v.clone()).ok()).unwrap_or_default()
}

fn wait_for(c: &Connection, what: &str, f: impl Fn(&Connection) -> bool) {
    let start = Instant::now();
    while !f(c) {
        assert!(start.elapsed() < Duration::from_secs(15), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn call<B: serde::Serialize + zbus::zvariant::DynamicType>(c: &Connection, m: &str, b: &B) -> zbus::Result<zbus::Message> {
    c.call_method(Some(NAME), PATH, Some(INTERFACE), m, b)
}

fn start(trust_me: bool) -> (Bus, Served, Connection, Arc<Fake>) {
    let bus = bus();
    let fake = Arc::new(Fake::default());
    fake.paired.lock().unwrap().push(PairedDevice { id: "12".repeat(32), name: "Laptop".into(), kind: Kind::Computer, connected: false });
    let callers = Callers { trusted: if trust_me { vec![std::env::current_exe().unwrap()] } else { vec![] } };
    let builder = zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap();
    let served = serve_on(builder, Some(NAME), fake.clone(), Grants::open(None), callers, None).unwrap();
    let client = zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap().build().unwrap();
    (bus, served, client, fake)
}

#[test]
fn list_invite_compare_accept_and_forget() {
    let (_bus, _served, c, fake) = start(true);
    wait_for(&c, "ready", |c| prop::<String>(c, "State") == "ready");
    let paired: Vec<HashMap<String, OwnedValue>> = prop(&c, "Paired");
    assert_eq!(paired.len(), 1);
    assert_eq!(text(&paired[0], "connection"), "unreachable");
    assert_eq!(text(&paired[0], "kdeconnect"), "pending");
    let me: HashMap<String, OwnedValue> = prop(&c, "ThisDevice");
    assert_eq!(text(&me, "name"), "Phone");

    // Pairing waits for the network explanation.
    let err = call(&c, "StartPairing", &()).unwrap_err().to_string();
    assert!(err.contains("NetworkNotAcknowledged"), "{err}");
    call(&c, "AcknowledgeNetwork", &()).unwrap();
    assert!(prop::<bool>(&c, "NetworkAcknowledged"));
    let id: String = call(&c, "StartPairing", &()).unwrap().body().deserialize().unwrap();
    assert_eq!(text(&session(&c), "step"), "choose");
    wait_for(&c, "nearby", |c| !prop::<Vec<HashMap<String, OwnedValue>>>(c, "Nearby").is_empty());

    // A stale id is refused.
    let err = call(&c, "Invite", &("nope",)).unwrap_err().to_string();
    assert!(err.contains("StaleSession"), "{err}");

    call(&c, "Invite", &(id.as_str(),)).unwrap();
    let s = session(&c);
    assert!(matches!(text(&s, "step").as_str(), "invite" | "compare"));
    // The offer beside the invitation turns into a comparison; the invitation wait is cancelled, not ended.
    wait_for(&c, "compare", |c| text(&session(c), "step") == "compare");
    let s = session(&c);
    assert_eq!(text(&s, "comparison"), "482913");
    assert_eq!(text(&s, "code"), "", "the temporary code is cleared once comparing");
    assert!(fake.cancelled.load(Ordering::SeqCst));

    call(&c, "Accept", &(id.as_str(),)).unwrap();
    wait_for(&c, "success", |c| text(&session(c), "step") == "success");
    assert_eq!(*fake.finished.lock().unwrap(), Some(true));
    assert_eq!(text(&session(&c), "comparison"), "");

    // Grants and Forget.
    let laptop = "12".repeat(32);
    call(&c, "SetGrant", &(laptop.as_str(), "send-apps", true)).unwrap();
    let grants: HashMap<String, bool> = call(&c, "GetGrants", &(laptop.as_str(),)).unwrap().body().deserialize().unwrap();
    assert_eq!(grants.get("send-apps"), Some(&true));
    assert_eq!(grants.get("stream-windows"), Some(&false));
    assert!(call(&c, "SetGrant", &(laptop.as_str(), "everything", true)).unwrap_err().to_string().contains("InvalidArgument"));
    call(&c, "Forget", &(laptop.as_str(),)).unwrap();
    assert_eq!(fake.forgotten.lock().unwrap().as_slice(), std::slice::from_ref(&laptop));
    wait_for(&c, "forgotten", |c| prop::<Vec<HashMap<String, OwnedValue>>>(c, "Paired").is_empty());
    assert!(call(&c, "Forget", &(laptop.as_str(),)).unwrap_err().to_string().contains("NotFound"));
    // KDE Connect actions say plainly that KDE Connect has not paired.
    assert!(call(&c, "Ring", &(laptop.as_str(),)).is_err());
}

#[test]
fn join_cancel_reject_and_retry() {
    let (_bus, _served, c, fake) = start(true);
    call(&c, "AcknowledgeNetwork", &()).unwrap();

    let id: String = call(&c, "StartPairing", &()).unwrap().body().deserialize().unwrap();
    call(&c, "Join", &(id.as_str(), "10.0.0.9:44100", "000000")).unwrap();
    wait_for(&c, "ended", |c| text(&session(c), "step") == "ended");
    assert_eq!(text(&session(&c), "end"), "failed");
    let id: String = call(&c, "Retry", &(id.as_str(),)).unwrap().body().deserialize().unwrap();
    call(&c, "Join", &(id.as_str(), "10.0.0.9:44100", "654321")).unwrap();
    wait_for(&c, "joined", |c| text(&session(c), "step") == "success");
    wait_for(&c, "listed", |c| prop::<Vec<HashMap<String, OwnedValue>>>(c, "Paired").len() == 2);

    let id: String = call(&c, "Retry", &(id.as_str(),)).unwrap().body().deserialize().unwrap();
    call(&c, "Invite", &(id.as_str(),)).unwrap();
    call(&c, "Cancel", &(id.as_str(),)).unwrap();
    wait_for(&c, "cancelled", |c| text(&session(c), "end") == "cancelled");
    assert_eq!(text(&session(&c), "code"), "", "codes are cleared when a session ends");
    assert!(call(&c, "Cancel", &(id.as_str(),)).unwrap_err().to_string().contains("StaleSession"));

    let id: String = call(&c, "Retry", &(id.as_str(),)).unwrap().body().deserialize().unwrap();
    wait_for(&c, "nearby", |c| !prop::<Vec<HashMap<String, OwnedValue>>>(c, "Nearby").is_empty());
    call(&c, "Select", &(id.as_str(), "cd".repeat(32).as_str())).unwrap();
    wait_for(&c, "compare", |c| text(&session(c), "step") == "compare");
    call(&c, "Reject", &(id.as_str(),)).unwrap();
    wait_for(&c, "rejected", |c| text(&session(c), "end") == "rejected");
    assert_eq!(*fake.finished.lock().unwrap(), Some(false));
}

#[test]
fn trust_changes_are_refused_from_other_programs() {
    let (_bus, _served, c, _fake) = start(false);
    wait_for(&c, "ready", |c| prop::<String>(c, "State") == "ready");
    call(&c, "AcknowledgeNetwork", &()).unwrap();
    let laptop = "12".repeat(32);
    let err = call(&c, "Forget", &(laptop.as_str(),)).unwrap_err().to_string();
    assert!(err.contains("NotAuthorized"), "{err}");
    let err = call(&c, "SetGrant", &(laptop.as_str(), "send-apps", true)).unwrap_err().to_string();
    assert!(err.contains("NotAuthorized"), "{err}");
    let id: String = call(&c, "StartPairing", &()).unwrap().body().deserialize().unwrap();
    call(&c, "Invite", &(id.as_str(),)).unwrap();
    wait_for(&c, "compare", |c| text(&session(c), "step") == "compare");
    let err = call(&c, "Accept", &(id.as_str(),)).unwrap_err().to_string();
    assert!(err.contains("NotAuthorized"), "{err}");
    // Not trusted programs can still say no.
    call(&c, "Reject", &(id.as_str(),)).unwrap();
}

#[test]
fn a_second_service_does_not_take_the_name() {
    let (bus, _served, _c, _fake) = start(true);
    let builder = zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap();
    let second = serve_on(builder, Some(NAME), Arc::new(Fake::default()), Grants::open(None), Callers::default(), None);
    assert!(second.is_err(), "the name is owned by the first service");
    // The first service still answers.
    let c = zbus::blocking::connection::Builder::address(bus.address.as_str()).unwrap().build().unwrap();
    let _: String = prop(&c, "State");
}
