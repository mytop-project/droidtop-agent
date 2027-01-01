//! The computer's side of a droidtop-run relay (docs/DESIGN.md section 10, transport 4;
//! mytop-project/tracker#800): which relay is set (`droidtop-agent relay set <host:port>`). The running agent's
//! server in libonii-sync reads this same `relay.json`, keeps a connection to the relay, takes packets only from
//! the paired devices, and hands each call that arrives to its own WireGuard socket on loopback
//! (mytop-project/tracker#1041, B6). The relay forwards the tunnel's packets and nothing else, so what a handheld
//! does through it is a normal WireGuard call.

use std::io;
use std::path::PathBuf;

use droidtop_agent_store::{read_json, write_json};
use serde::{Deserialize, Serialize};

use crate::Agent;

/// The relay's own port, when an address names none (sync-relay's `RELAY_PORT`).
pub const RELAY_PORT: u16 = 47_615;

/// What `relay.json` beside the agent's settings holds.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct RelaySettings {
    /// The relay's `host:port` (the port defaults to [`RELAY_PORT`]); none when no relay is used.
    #[serde(default)]
    pub address: Option<String>,
}

fn path(agent: &Agent) -> PathBuf {
    agent.store.dirs.config.join("relay.json")
}

pub fn settings(agent: &Agent) -> RelaySettings {
    read_json(&path(agent)).unwrap_or_default()
}

/// Sets the relay, or none.
pub fn set(agent: &Agent, address: Option<&str>) -> io::Result<()> {
    let address = address.map(|a| if a.contains(':') && !a.ends_with(']') { a.to_string() } else { format!("{a}:{RELAY_PORT}") });
    write_json(&path(agent), &RelaySettings { address })
}
