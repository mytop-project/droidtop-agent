//! What the Devices page records beside the trust store: per-device grants, each device's KDE Connect id, and
//! whether the person has seen the network explanation. One JSON file, written whole.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    network_acknowledged: bool,
    /// Peer id → grant → allowed.
    #[serde(default)]
    grants: BTreeMap<String, BTreeMap<String, bool>>,
    /// Peer id → that device's KDE Connect device id, learnt over the verified channel.
    #[serde(default)]
    kdeconnect: BTreeMap<String, String>,
}

pub struct Grants {
    path: Option<PathBuf>,
    data: Mutex<Data>,
}

impl Grants {
    /// Kept at `path`; `None` keeps it in memory only (tests).
    pub fn open(path: Option<PathBuf>) -> Grants {
        let data = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Grants { path, data: Mutex::new(data) }
    }

    /// `$XDG_CONFIG_HOME/onii-rainbow/devices.json`.
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("onii-rainbow").join("devices.json"))
    }

    fn edit<R>(&self, f: impl FnOnce(&mut Data) -> R) -> R {
        let mut data = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let result = f(&mut data);
        if let Some(path) = &self.path {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(text) = serde_json::to_vec_pretty(&*data) {
                let tmp = path.with_extension("json.new");
                if std::fs::write(&tmp, text).is_ok() {
                    let _ = std::fs::rename(&tmp, path);
                }
            }
        }
        result
    }

    fn read<R>(&self, f: impl FnOnce(&Data) -> R) -> R {
        f(&self.data.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn network_acknowledged(&self) -> bool {
        self.read(|d| d.network_acknowledged)
    }

    pub fn acknowledge_network(&self) {
        self.edit(|d| d.network_acknowledged = true)
    }

    /// Every grant for `peer`, unset ones as not allowed.
    pub fn of(&self, peer: &str) -> BTreeMap<String, bool> {
        self.read(|d| {
            crate::GRANTS.iter().map(|g| (g.to_string(), d.grants.get(peer).and_then(|m| m.get(*g)).copied().unwrap_or(false))).collect()
        })
    }

    pub fn set(&self, peer: &str, grant: &str, allowed: bool) {
        self.edit(|d| {
            d.grants.entry(peer.to_string()).or_default().insert(grant.to_string(), allowed);
        })
    }

    pub fn kdeconnect_id(&self, peer: &str) -> Option<String> {
        self.read(|d| d.kdeconnect.get(peer).cloned())
    }

    pub fn set_kdeconnect_id(&self, peer: &str, id: &str) {
        self.edit(|d| {
            d.kdeconnect.insert(peer.to_string(), id.to_string());
        })
    }

    /// Drops everything kept for `peer` (Forget).
    pub fn forget(&self, peer: &str) {
        self.edit(|d| {
            d.grants.remove(peer);
            d.kdeconnect.remove(peer);
        })
    }
}
