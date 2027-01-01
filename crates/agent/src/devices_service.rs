//! The agent's side of `com.oniimediaworks.rainbow.Devices1` (tracker #1012 section 5.4): the Devices page's
//! service on the login session bus, over this agent's store (one trust store shared with Windowcast) and
//! libonii-sync's pairing (mytop-project/tracker#1041). Started beside `droidtop-agent run` on Linux when there is a session bus.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use droidtop_agent_core::discovery::Offer;
use droidtop_agent_core::keys::PeerId;
use droidtop_agent_core::pairing::{Kind as WireKind, PairInvite};
use droidtop_agent_core::sync::LockExt;
use droidtop_agent_devices as devices;
use droidtop_agent_service::Agent;
use onii_sync_rs::{compare, pair, Cancel};

/// A device counts as connected when it was heard from within this long.
const CONNECTED_FOR: Duration = Duration::from_secs(120);

struct AgentBackend {
    agent: Arc<Agent>,
    showing: Mutex<Option<pair::Showing>>,
    found: Mutex<HashMap<String, (Offer, String)>>,
}

struct AgentComparison {
    inner: Arc<compare::Comparison>,
    agent: Arc<Agent>,
}

impl devices::Comparison for AgentComparison {
    fn code(&self) -> String {
        self.inner.code.clone()
    }
    fn peer_name(&self) -> String {
        self.inner.name.clone()
    }
    fn finish(self: Box<Self>, same: bool) -> Result<String, String> {
        self.inner.finish(&self.agent.lib, same).map_err(|e| e.message)
    }
    fn canceller(&self) -> Box<dyn Fn() + Send + Sync> {
        let c = self.inner.clone();
        Box::new(move || {
            let _ = c.cancel();
        })
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn kind(k: Option<WireKind>) -> devices::Kind {
    match k {
        Some(WireKind::Computer) => devices::Kind::Computer,
        _ => devices::Kind::Handheld,
    }
}

impl devices::Backend for AgentBackend {
    fn this_id(&self) -> String {
        self.agent.store.peer_id().to_hex()
    }

    fn this_name(&self) -> String {
        self.agent.store.name()
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        self.agent.store.settings.locked().name = Some(name.to_string());
        self.agent.store.save_settings().map_err(|e| e.to_string())
    }

    fn paired(&self) -> Result<Vec<devices::PairedDevice>, String> {
        let now = now_ms();
        Ok(self
            .agent
            .store
            .devices_now()
            .into_iter()
            .map(|d| devices::PairedDevice {
                connected: d.last_seen_ms > 0 && now - d.last_seen_ms < CONNECTED_FOR.as_millis() as i64,
                kind: kind(d.kind),
                id: d.id,
                name: d.name,
            })
            .collect())
    }

    fn forget(&self, id: &str) -> Result<(), String> {
        let peer = PeerId::from_hex(id).map_err(|e| e.to_string())?;
        self.agent.store.remove_device(&peer).map_err(|e| e.to_string())
    }

    fn nearby(&self) -> Result<Vec<devices::NearbyDevice>, String> {
        let found = compare::computers(&self.agent.lib, 3000).map_err(|e| e.message)?;
        let mut keep = self.found.locked();
        keep.clear();
        Ok(found
            .into_iter()
            .map(|(offer, at)| {
                let d = devices::NearbyDevice {
                    id: offer.id.clone(),
                    name: offer.name.clone(),
                    kind: devices::Kind::Computer,
                    address: at.clone(),
                };
                keep.insert(offer.id.clone(), (offer, at));
                d
            })
            .collect())
    }

    fn invite(&self) -> Result<devices::Invitation, String> {
        let showing = pair::show(&self.agent.lib).map_err(|e| e.message)?;
        let expires = SystemTime::now()
            .checked_add(Duration::from_millis(showing.for_ms))
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let invitation = devices::Invitation {
            address: showing.addresses.first().cloned().unwrap_or_default(),
            code: showing.code.clone(),
            qr: showing.invite.clone(),
            expires,
        };
        *self.showing.locked() = Some(showing);
        Ok(invitation)
    }

    fn wait_invitation(&self, set_cancel: &mut dyn FnMut(devices::Canceller)) -> Result<String, String> {
        let showing = self.showing.locked().take().ok_or("No invitation is shown.")?;
        let cancel = Cancel::new().map_err(|e| e.message)?;
        let c = cancel.clone();
        set_cancel(Arc::new(move || {
            let _ = c.cancel();
        }));
        pair::wait(&self.agent.lib, showing, Some(&cancel)).map_err(|e| e.message)
    }

    fn offer_and_accept(&self, set_cancel: &mut dyn FnMut(devices::Canceller)) -> Result<Box<dyn devices::Comparison>, String> {
        let offered = compare::offer(&self.agent.lib, "droidtop-agent").map_err(|e| e.message)?;
        let cancel = Cancel::new().map_err(|e| e.message)?;
        let c = cancel.clone();
        set_cancel(Arc::new(move || {
            let _ = c.cancel();
        }));
        let inner = compare::accept(&self.agent.lib, offered, Some(&cancel)).map_err(|e| e.message)?;
        Ok(Box::new(AgentComparison { inner: Arc::new(inner), agent: self.agent.clone() }))
    }

    fn pick(&self, peer: &devices::NearbyDevice) -> Result<Box<dyn devices::Comparison>, String> {
        let (offer, at) = self.found.locked().get(&peer.id).cloned().ok_or("That device is no longer offering to pair.")?;
        let inner = compare::pick(&self.agent.lib, &offer, &at, None).map_err(|e| e.message)?;
        Ok(Box::new(AgentComparison { inner: Arc::new(inner), agent: self.agent.clone() }))
    }

    fn join(&self, address: &str, code: &str) -> Result<String, String> {
        let digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let input = PairInvite { code: digits, peer: None, name: None, at: Some(address.to_string()) }.to_uri();
        pair::pair(&self.agent.lib, &input).map_err(|e| e.message)
    }
}

/// Starts the service when this login has a session bus. A failure (no bus, or another session's agent owns
/// the name) is reported and the agent goes on without it.
pub fn start(agent: &Arc<Agent>) -> Option<devices::Served> {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS")?;
    let backend = Arc::new(AgentBackend { agent: agent.clone(), showing: Mutex::new(None), found: Mutex::new(HashMap::new()) });
    match devices::serve(backend, devices::Grants::open(devices::Grants::default_path()), devices::Callers::default()) {
        Ok(served) => Some(served),
        Err(e) => {
            eprintln!("The Devices page's service did not start: {e}");
            None
        }
    }
}
