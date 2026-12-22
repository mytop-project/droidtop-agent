//! `com.oniimediaworks.rainbow.Devices1`: the service the Devices page (Lavender Settings, Lilac's settings app,
//! the Devices quick setting) drives on Linux. Spec of record: `docs/dbus/DEVICES1.md` and
//! `docs/dbus/com.oniimediaworks.rainbow.Devices1.xml`; design: mytop-project/tracker#1012 sections 5.3, 5.4, 9.
//!
//! This crate holds the bus interface, the pairing session state machine and the KDE Connect bridge. Pairing
//! itself, the trust store and the device list come from the host through [`Backend`]; the agent implements it
//! over its store and the mytop-sync pairing crate, the tests over a fake.

mod grants;
pub mod kdeconnect;
mod service;
mod session;

use std::collections::HashMap;
use std::sync::Arc;

pub use grants::Grants;
pub use service::{serve, serve_on, Served};
pub use session::{EndReason, Session, Step};

/// Bus name, object path and interface name.
pub const NAME: &str = "com.oniimediaworks.rainbow.Devices1";
pub const PATH: &str = "/com/oniimediaworks/rainbow/Devices1";
pub const INTERFACE: &str = "com.oniimediaworks.rainbow.Devices1";

/// The grants a paired device can be given on top of being paired (#1012 5.3).
pub const GRANTS: [&str; 2] = ["send-apps", "stream-windows"];

/// What kind of device something is, as the Devices page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Phone,
    Tablet,
    Computer,
    Handheld,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Phone => "phone",
            Kind::Tablet => "tablet",
            Kind::Computer => "computer",
            Kind::Handheld => "handheld",
        }
    }

    /// This machine's kind from the chassis the system reports (`hostnamectl`'s chassis, which postmarketOS sets
    /// to `handset` on phones), overridden by `ONII_RAINBOW_DEVICE_KIND`.
    pub fn of_this_machine() -> Kind {
        let wanted = std::env::var("ONII_RAINBOW_DEVICE_KIND").ok().or_else(|| {
            std::fs::read_to_string("/etc/machine-info")
                .ok()
                .and_then(|text| text.lines().find_map(|l| l.strip_prefix("CHASSIS=").map(|v| v.trim_matches('"').to_string())))
        });
        match wanted.as_deref() {
            Some("handset" | "phone") => Kind::Phone,
            Some("tablet") => Kind::Tablet,
            Some("handheld") => Kind::Handheld,
            _ => Kind::Computer,
        }
    }
}

/// A device paired with this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    /// Its peer id: the SHA-256 of its key, hex, which is also its security fingerprint.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub connected: bool,
}

/// A device on the network offering to pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearbyDevice {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Where it can be reached, kept by the host to pick it.
    pub address: String,
}

/// An invitation this device shows: the address and temporary code to type on the other device, and the text a
/// QR code of it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub address: String,
    pub code: String,
    pub qr: String,
    /// Unix seconds.
    pub expires: u64,
}

/// A comparison under way: the code both screens show. [`Backend::answer`] finishes it.
pub trait Comparison: Send {
    fn code(&self) -> String;
    fn peer_name(&self) -> String;
    /// The person's answer on this screen; `Ok(name)` once both sides said yes and the device is pinned.
    fn finish(self: Box<Self>, same: bool) -> Result<String, String>;
    /// Stops the comparison from another thread, including a confirmation waiting for the other screen.
    fn canceller(&self) -> Box<dyn Fn() + Send + Sync>;
}

/// Stops a blocking wait from another thread.
pub type Canceller = Arc<dyn Fn() + Send + Sync>;

/// What the host provides: the identity, trust store and pairing. Every call may block; the service runs the
/// slow ones on their own threads.
pub trait Backend: Send + Sync + 'static {
    fn this_id(&self) -> String;
    fn this_name(&self) -> String;
    fn rename(&self, name: &str) -> Result<(), String>;
    fn paired(&self) -> Result<Vec<PairedDevice>, String>;
    /// Removes the device from the one trust store shared with Windowcast.
    fn forget(&self, id: &str) -> Result<(), String>;
    /// Devices offering to pair, looked for for a few seconds.
    fn nearby(&self) -> Result<Vec<NearbyDevice>, String>;
    /// Starts showing an invitation; [`Backend::wait_invitation`] waits for the device that uses it.
    fn invite(&self) -> Result<Invitation, String>;
    /// Waits for a device to pair with the invitation shown, until it pairs, the time runs out or `cancel` is
    /// called (the host gives the canceller first through `set_cancel`). Returns the new device's name.
    fn wait_invitation(&self, set_cancel: &mut dyn FnMut(Canceller)) -> Result<String, String>;
    /// Offers to pair by comparing codes and waits for the device that picks this one.
    fn offer_and_accept(&self, set_cancel: &mut dyn FnMut(Canceller)) -> Result<Box<dyn Comparison>, String>;
    /// Picks a nearby device and starts comparing codes with it.
    fn pick(&self, peer: &NearbyDevice) -> Result<Box<dyn Comparison>, String>;
    /// Pairs with the address and temporary code another device shows. Returns the new device's name.
    fn join(&self, address: &str, code: &str) -> Result<String, String>;
}

/// Who may call the methods that change trust (`Accept`, `Forget`, `SetGrant`): the settings programs that host
/// the Devices page. Matched against the caller's executable, read from the bus's peer credentials.
#[derive(Debug, Clone)]
pub struct Callers {
    pub trusted: Vec<std::path::PathBuf>,
}

impl Default for Callers {
    fn default() -> Self {
        let trusted = [
            "/usr/bin/plasma-settings",
            "/usr/bin/systemsettings",
            "/usr/bin/kcmshell6",
            "/usr/bin/lavender-settings",
            "/usr/lib/lavender/bin/systemsettings",
            "/usr/lib/lavender/bin/lavender-settings",
            "/usr/lib/lilac/bin/plasma-settings",
        ]
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
        Callers { trusted }
    }
}

impl Callers {
    /// `true` when `exe` (the caller's `/proc/PID/exe`) is one of the trusted programs, and was not replaced on
    /// disk since it started (a replaced program reads as "path (deleted)").
    pub fn allows(&self, exe: &std::path::Path) -> bool {
        !exe.to_string_lossy().ends_with(" (deleted)") && self.trusted.iter().any(|t| t == exe)
    }
}

/// The values a list entry carries on the bus.
pub(crate) type Entry = HashMap<String, zbus::zvariant::OwnedValue>;
