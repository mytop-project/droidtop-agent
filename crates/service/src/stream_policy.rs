//! Instance-local streaming permissions. Pairing alone is not a desktop grant.
//! The only copy passed to Windowcast is the currently validated set of leases.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use droidtop_agent_core::keys::PeerId;
use droidtop_agent_store::{Device, Settings};
use droidtop_agent_stream::StreamScope;

use crate::{sharing, Agent};

const GAME_START: Duration = Duration::from_secs(120);

/// Read the exact persisted files rather than accepting a stale setting after
/// a different process changed it or a file temporarily cannot be decoded.
pub(crate) fn current_pair(agent: &Agent, peer: &PeerId) -> Option<(Device, bool)> {
    current_pair_paths(&agent.store.dirs.config, &agent.store.dirs.trust(), peer)
}

fn current_pair_paths(config: &Path, trust_path: &Path, peer: &PeerId) -> Option<(Device, bool)> {
    let devices: Vec<Device> = serde_json::from_slice(&std::fs::read(config.join("devices.json")).ok()?).ok()?;
    let settings: Settings = serde_json::from_slice(&std::fs::read(config.join("settings.json")).ok()?).ok()?;
    let id = peer.to_hex();
    if !settings.launch_devices.contains(&id) {
        return None;
    }
    let d = devices.into_iter().find(|device| device.id == id && device.paired_ms > 0)?;
    let trusted = windowcast_identity::TrustStore::load(trust_path).ok()?;
    if !trusted.is_pinned(&windowcast_identity::PeerId::from_hex(&id).ok()?) {
        return None;
    }
    let sharing = sharing::checked_of(config, &id).ok()?;
    let desktop = sharing != sharing::Sharing::Games && sharing::desktop_allowed(config, &d);
    Some((d, desktop))
}

fn viewer_id(viewer: &str) -> Option<windowcast_identity::PeerId> {
    if viewer.len() != 64 || !viewer.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    windowcast_identity::PeerId::from_hex(viewer).ok()
}

#[derive(Clone)]
struct Lease {
    viewer: String,
    paired_ms: String,
    scope: StreamScope,
    issued: Instant,
    serial: u64,
    media_seen: bool,
}

#[derive(Default)]
pub(crate) struct Grants {
    generation: Option<u64>,
    leases: BTreeMap<String, Lease>,
    /// A failed consent write never leaves the old permission useable.
    blocked: BTreeSet<String>,
    serial: u64,
}

impl Grants {
    fn sync_generation(&mut self, agent: &Agent) {
        let now = agent.streamer.grant_generation();
        if self.generation != now {
            self.leases.clear();
            self.generation = now;
        }
    }

    fn publish(&mut self, agent: &Agent) -> Result<(), String> {
        let Some(generation) = self.generation else {
            self.leases.clear();
            return Ok(());
        };
        let scopes: BTreeMap<_, _> = self.leases.values().map(|lease| (lease.viewer.clone(), lease.scope.clone())).collect();
        let leases: BTreeMap<_, _> =
            self.leases.iter().map(|(peer, lease)| (lease.viewer.clone(), (peer.clone(), lease.clone()))).collect();
        let blocked = self.blocked.clone();
        let config = agent.store.dirs.config.clone();
        let trust = agent.store.dirs.trust();
        // The host invokes this on each admission before and after its
        // viewer handshake. No Agent locks or HostControl calls from here.
        let validator = Arc::new(move |viewer: &str| {
            let Some((peer, lease)) = leases.get(viewer) else { return false };
            if blocked.contains(peer) {
                return false;
            }
            let Some(peer) = PeerId::from_hex(peer).ok() else { return false };
            valid_paths(&config, &trust, &peer, lease)
        });
        if let Err(error) = agent.streamer.replace_grants(generation, &scopes, validator) {
            // Do not leave an old host with more permission than this process
            // can verify. This exceptional path stops streaming, not sync.
            self.leases.clear();
            agent.streamer.stop();
            return Err(error);
        }
        Ok(())
    }

    /// Reconcile external CLI/GUI changes and completed game media leases.
    pub(crate) fn refresh(&mut self, agent: &Agent) -> Result<(), String> {
        self.sync_generation(agent);
        if self.leases.is_empty() {
            return Ok(());
        }
        let watchers = agent.streamer.watching();
        let blocked = &self.blocked;
        self.leases.retain(|id, lease| {
            let Some(peer) = PeerId::from_hex(id).ok() else { return false };
            if blocked.contains(id) || !valid(agent, &peer, lease) {
                return false;
            }
            if let StreamScope::GameWindows(_) = &lease.scope {
                let has_media = watchers.iter().any(|w| w.viewer == lease.viewer && w.windows > 0);
                if has_media {
                    lease.media_seen = true;
                } else if lease.media_seen || lease.issued.elapsed() > GAME_START {
                    // Game scopes end when their media ends, or if a game
                    // never started. They are not permanent window matching
                    // rules that an old viewer can reuse later.
                    return false;
                }
            }
            true
        });
        self.publish(agent)
    }

    /// Revoke the device's desktop lease before saving a consent change.
    pub(crate) fn consent_changing(&mut self, agent: &Agent, peer: &PeerId) -> Result<(), String> {
        self.sync_generation(agent);
        let id = peer.to_hex();
        self.blocked.insert(id.clone());
        if self.leases.get(&id).is_some_and(|lease| lease.scope == StreamScope::Desktop) {
            self.leases.remove(&id);
        }
        self.publish(agent)
    }

    pub(crate) fn consent_written(&mut self, agent: &Agent, peer: &PeerId) -> Result<(), String> {
        self.blocked.remove(&peer.to_hex());
        self.refresh(agent)
    }

    /// A Watch/Launch request is the only operation that may create a lease.
    /// The viewer pin is a prerequisite for authentication, not an admission
    /// decision; bind its new scope to this exact pairing after writing it.
    pub(crate) fn admit(&mut self, agent: &Agent, peer: &PeerId, viewer: &PeerId, scope: StreamScope) -> Result<u64, String> {
        self.refresh(agent)?;
        let id = peer.to_hex();
        let viewer_hex = viewer.to_hex();
        if self.blocked.contains(&id) || viewer_id(&viewer_hex).is_none() {
            return Err("the device's streaming consent could not be verified".into());
        }
        let (before, desktop) = current_pair(agent, peer).ok_or("the device's launch permission could not be verified")?;
        if scope == StreamScope::Desktop && !desktop {
            return Err("Desktop sharing has not been allowed for this pairing.".into());
        }
        if matches!(&scope, StreamScope::GameWindows(globs) if globs.is_empty()) {
            return Err("Could not identify a window for this game.".into());
        }
        // An old identity/scope must stop before one is replaced. This does
        // not disconnect unrelated viewers.
        self.leases.remove(&id);
        self.publish(agent)?;
        agent.store.set_viewer(peer, viewer).map_err(|e| format!("could not trust the handheld's viewer ({e})"))?;
        self.serial = self.serial.wrapping_add(1);
        let lease = Lease {
            viewer: viewer_hex,
            paired_ms: before.paired_ms.to_string(),
            scope,
            issued: Instant::now(),
            serial: self.serial,
            media_seen: false,
        };
        if self.generation.is_none() || !valid(agent, peer, &lease) {
            return Err("the pairing or consent changed while preparing the stream".into());
        }
        // Store::set_viewer checks collisions. Independently guard the
        // effective admission map against legacy or inconsistent data.
        if self.leases.values().any(|other| other.viewer == lease.viewer) {
            return Err("another pairing owns that viewer identity".into());
        }
        let serial = lease.serial;
        self.leases.insert(id, lease);
        self.publish(agent)?;
        Ok(serial)
    }

    pub(crate) fn cancel(&mut self, agent: &Agent, peer: &PeerId, serial: u64) -> Result<(), String> {
        let id = peer.to_hex();
        if self.leases.get(&id).is_some_and(|lease| lease.serial == serial) {
            self.leases.remove(&id);
            self.publish(agent)?;
        }
        Ok(())
    }

    /// The authenticated WireGuard peer may carry only its own admitted
    /// viewer. A carrier cannot create/restart or broaden a grant.
    pub(crate) fn carried_viewer(&mut self, agent: &Agent, peer: &PeerId) -> Result<(u64, String), String> {
        self.refresh(agent)?;
        let lease = self.leases.get(&peer.to_hex()).ok_or("no current streaming grant for this pairing")?;
        Ok((self.generation.ok_or("the streaming host is not serving")?, lease.viewer.clone()))
    }
}

fn valid(agent: &Agent, peer: &PeerId, lease: &Lease) -> bool {
    valid_paths(&agent.store.dirs.config, &agent.store.dirs.trust(), peer, lease)
}

fn valid_paths(config: &Path, trust_path: &Path, peer: &PeerId, lease: &Lease) -> bool {
    let Some((device, desktop)) = current_pair_paths(config, trust_path, peer) else { return false };
    if device.paired_ms.to_string() != lease.paired_ms || device.viewer.as_deref() != Some(lease.viewer.as_str()) {
        return false;
    }
    if lease.scope == StreamScope::Desktop && !desktop {
        return false;
    }
    let Some(viewer) = viewer_id(&lease.viewer) else { return false };
    windowcast_identity::TrustStore::load(trust_path).is_ok_and(|trust| trust.is_pinned(&viewer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use droidtop_agent_core::{keys::DeviceKey, pairing::Kind, sync::LockExt};
    use droidtop_agent_store::{Dirs, Store};

    #[test]
    fn external_permission_changes_invalidate_only_the_current_pair_and_viewer() {
        let root = std::env::temp_dir().join(format!("dta-stream-consent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = Dirs { config: root.join("config"), data: root.join("data"), computer: root.join("host") };
        for d in [&dirs.config, &dirs.data, &dirs.computer] {
            std::fs::create_dir_all(d).unwrap();
        }
        let agent = Agent::open_in(dirs).unwrap();
        let a = DeviceKey::generate().peer_id();
        let b = DeviceKey::generate().peer_id();
        let va = DeviceKey::generate().peer_id();
        let vb = DeviceKey::generate().peer_id();
        for (peer, viewer) in [(a, va), (b, vb)] {
            agent.store.add_device(peer, "Pocket", Kind::Handheld).unwrap();
            agent.store.settings.locked().launch_devices.push(peer.to_hex());
            agent.store.save_settings().unwrap();
            agent.store.set_viewer(&peer, &viewer).unwrap();
        }
        let (da, desktop) = current_pair(&agent, &a).expect("persisted pairing");
        let (db, _) = current_pair(&agent, &b).expect("second pairing");
        assert!(!desktop, "legacy All is not desktop consent");
        let make = |device: &Device, viewer: &PeerId| Lease {
            viewer: viewer.to_hex(),
            paired_ms: device.paired_ms.to_string(),
            scope: StreamScope::Desktop,
            issued: Instant::now(),
            serial: 1,
            media_seen: false,
        };
        let la = make(&da, &va);
        let lb = make(&db, &vb);
        assert!(!valid(&agent, &a, &la));
        sharing::set_desktop_allowed(&agent.store.dirs.config, &da, true).unwrap();
        sharing::set_desktop_allowed(&agent.store.dirs.config, &db, true).unwrap();
        assert!(valid(&agent, &a, &la) && valid(&agent, &b, &lb));

        // A separate Store instance writes the same persisted settings, not
        // the long-running Agent's in-memory settings.
        let external = Store::open_in(Dirs {
            config: agent.store.dirs.config.clone(),
            data: agent.store.dirs.data.clone(),
            computer: agent.store.dirs.computer.clone(),
        })
        .unwrap();
        external.settings.locked().launch_devices.retain(|id| id != &a.to_hex());
        external.save_settings().unwrap();
        assert!(!valid(&agent, &a, &la));
        assert!(valid(&agent, &b, &lb));
        external.settings.locked().launch_devices.push(a.to_hex());
        external.save_settings().unwrap();
        sharing::set(&agent.store.dirs.config, &a.to_hex(), sharing::Sharing::Games).unwrap();
        assert!(!valid(&agent, &a, &la));
        assert!(valid(&agent, &b, &lb));
        let game = Lease { scope: StreamScope::GameWindows(vec!["Local Game".into()]), ..la.clone() };
        assert!(valid(&agent, &a, &game));
        let new_viewer = DeviceKey::generate().peer_id();
        external.set_viewer(&a, &new_viewer).unwrap();
        assert!(!valid(&agent, &a, &game));
        assert!(valid(&agent, &b, &lb));

        // Unreadable/corrupt persisted settings cannot keep old launch consent.
        std::fs::write(agent.store.dirs.config.join("settings.json"), b"{").unwrap();
        assert!(!valid(&agent, &b, &lb));
        let _ = std::fs::remove_dir_all(root);
    }
}
