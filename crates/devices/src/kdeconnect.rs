//! The KDE Connect bridge (#1012 5.4): stock `kdeconnectd` driven only through its public D-Bus API
//! (`org.kde.kdeconnect.*`), never patched. Every call is on the login session bus and may fail when KDE Connect
//! is not running; callers treat a failure as "not paired yet" and retry later, never as a reason to undo a
//! Rainbow pairing.

use zbus::blocking::Connection;

pub const SERVICE: &str = "org.kde.kdeconnect";
const DAEMON_PATH: &str = "/modules/kdeconnect";
const DAEMON: &str = "org.kde.kdeconnect.daemon";
const DEVICE: &str = "org.kde.kdeconnect.device";

/// A KDE Connect device id as KDE Connect accepts it in an object path: letters, digits and `_`.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn device_path(id: &str, plugin: Option<&str>) -> Result<String, String> {
    if !valid_id(id) {
        return Err("not a KDE Connect device id".into());
    }
    Ok(match plugin {
        Some(p) => format!("{DAEMON_PATH}/devices/{id}/{p}"),
        None => format!("{DAEMON_PATH}/devices/{id}"),
    })
}

pub struct KdeConnect {
    conn: Connection,
}

impl KdeConnect {
    pub fn new(conn: Connection) -> KdeConnect {
        KdeConnect { conn }
    }

    /// `true` when `kdeconnectd` owns its name on this bus.
    pub fn running(&self) -> bool {
        let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(&self.conn) else { return false };
        let Ok(name) = zbus::names::BusName::try_from(SERVICE) else { return false };
        proxy.name_has_owner(name).unwrap_or(false)
    }

    fn call<B>(&self, path: &str, iface: &str, method: &str, body: &B) -> Result<zbus::Message, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.conn.call_method(Some(SERVICE), path, Some(iface), method, body).map_err(|e| e.to_string())
    }

    /// This device's own KDE Connect id.
    pub fn self_id(&self) -> Result<String, String> {
        let reply = self.call(DAEMON_PATH, DAEMON, "selfId", &())?;
        reply.body().deserialize::<String>().map_err(|e| e.to_string())
    }

    /// Asks KDE Connect to pair with `id`. KDE Connect's own pairing exchange then runs; the other side accepts
    /// it through [`KdeConnect::accept_pairing`] because its agent knows this device's id from the verified channel.
    pub fn request_pairing(&self, id: &str) -> Result<(), String> {
        self.call(&device_path(id, None)?, DEVICE, "requestPairing", &()).map(drop)
    }

    pub fn accept_pairing(&self, id: &str) -> Result<(), String> {
        self.call(&device_path(id, None)?, DEVICE, "acceptPairing", &()).map(drop)
    }

    pub fn unpair(&self, id: &str) -> Result<(), String> {
        self.call(&device_path(id, None)?, DEVICE, "unpair", &()).map(drop)
    }

    /// Whether KDE Connect has `id` paired; `None` when it cannot be asked.
    pub fn is_paired(&self, id: &str) -> Option<bool> {
        let path = device_path(id, None).ok()?;
        let reply = self
            .conn
            .call_method(Some(SERVICE), path.as_str(), Some("org.freedesktop.DBus.Properties"), "Get", &(DEVICE, "isPaired"))
            .ok()?;
        let value: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
        bool::try_from(value).ok()
    }

    /// Rings the device (KDE Connect's find-my-device plugin).
    pub fn ring(&self, id: &str) -> Result<(), String> {
        self.call(&device_path(id, Some("findmyphone"))?, "org.kde.kdeconnect.device.findmyphone", "ring", &()).map(drop)
    }

    /// Sends a file or link (KDE Connect's share plugin).
    pub fn share(&self, id: &str, url: &str) -> Result<(), String> {
        self.call(&device_path(id, Some("share"))?, "org.kde.kdeconnect.device.share", "shareUrl", &(url,)).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_checked_before_they_reach_an_object_path() {
        assert!(device_path("abc_123", None).is_ok());
        assert!(device_path("../x", None).is_err());
        assert!(device_path("", None).is_err());
        assert_eq!(device_path("a1", Some("share")).unwrap(), "/modules/kdeconnect/devices/a1/share");
    }
}
