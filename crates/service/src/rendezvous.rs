//! The computer's side of rendezvous away from the LAN (docs/DESIGN.md section 10): Syncthing's discovery and
//! routing, as its own client does it. libonii-sync's server runs it (mytop-project/tracker#1041, B6): STUN
//! keepalives from the WireGuard socket itself, announcements of this computer's addresses to global discovery under
//! its discovery ID, lookups of the paired handhelds on Syncthing's schedule and punch packets towards each address
//! found. What the agent keeps is what it learns from the server's `rendezvous` events, and the status file the
//! server writes for `droidtop-agent rendezvous` and the window.
//!
//! Only addresses go to the discovery servers. Syncthing's relays are never used: every byte of a sync goes through
//! the direct WireGuard tunnel.

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

/// What the agent knows of the rendezvous now.
#[derive(Default)]
pub struct Shared {
    /// The address the NAT gives the WireGuard socket, which the host states as an endpoint in its hello.
    pub mapped: Option<SocketAddr>,
}

/// What the rendezvous reports, kept in the store's rendezvous file for `droidtop-agent rendezvous` to show.
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Status {
    pub disco: Option<String>,
    pub mapped: Option<String>,
    pub announced: Vec<String>,
    pub announced_at_ms: i64,
    pub next_announce_ms: i64,
    pub last_problem: Option<String>,
    /// By device name: the address last found for it.
    pub found: Vec<(String, String)>,
}
