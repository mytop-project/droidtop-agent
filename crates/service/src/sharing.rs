//! Legacy per-device window preference (docs/DESIGN.md section 22).
//! Launch streams always use the mapped game windows. Whole-desktop
//! watching additionally requires a separate marker for the current pairing;
//! the historical All value never grants it by itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What one handheld may watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sharing {
    /// Does not rule out a separately approved desktop watch.
    #[default]
    All,
    /// Only the windows of the game it starts here, while it watches that game.
    Games,
}

impl Sharing {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "all" => Some(Sharing::All),
            "games" => Some(Sharing::Games),
            _ => None,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Sharing::All => "games and separately approved desktop",
            Sharing::Games => "only the games it starts",
        }
    }
}

fn file(config: &Path) -> PathBuf {
    config.join("stream-sharing.json")
}

fn all(config: &Path) -> BTreeMap<String, Sharing> {
    std::fs::read_to_string(file(config)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// What `device` (its id in hex) may watch.
pub fn of(config: &Path, device: &str) -> Sharing {
    all(config).get(device).copied().unwrap_or_default()
}

/// Admission only: a corrupt or inaccessible policy is not the default
/// policy. Missing (never created) is the documented legacy All choice,
/// which does not by itself authorize desktop sharing.
pub(crate) fn checked_of(config: &Path, device: &str) -> std::io::Result<Sharing> {
    match std::fs::read_to_string(file(config)) {
        Ok(text) => {
            let map: BTreeMap<String, Sharing> = serde_json::from_str(&text).map_err(std::io::Error::other)?;
            Ok(map.get(device).copied().unwrap_or_default())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Sharing::All),
        Err(e) => Err(e),
    }
}

/// Sets what `device` may watch; written whole, through a temporary file.
pub fn set(config: &Path, device: &str, sharing: Sharing) -> std::io::Result<()> {
    let mut map = all(config);
    if sharing == Sharing::All {
        map.remove(device);
    } else {
        map.insert(device.to_string(), sharing);
    }
    std::fs::create_dir_all(config)?;
    let tmp = file(config).with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&map).map_err(std::io::Error::other)?)?;
    std::fs::rename(tmp, file(config))
}

/// Whole-desktop consent is an explicit choice, distinct from the legacy
/// game-window policy. Bind it to the current pairing: re-pairing cannot
/// recover a grant made for an earlier pairing with the same identity.
fn desktop_marker(config: &Path, device: &droidtop_agent_store::Device) -> Option<PathBuf> {
    let peer = droidtop_agent_core::keys::PeerId::from_hex(&device.id).ok()?;
    (device.paired_ms > 0).then(|| config.join("desktop-watch").join(format!("{}-{}", peer.to_hex(), device.paired_ms)))
}

pub fn desktop_allowed(config: &Path, device: &droidtop_agent_store::Device) -> bool {
    desktop_marker(config, device).is_some_and(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()))
}

/// An atomic per-pairing marker. No implicit consent is imported from
/// existing launch permission or the default Sharing::All game policy.
pub fn set_desktop_allowed(config: &Path, device: &droidtop_agent_store::Device, allowed: bool) -> std::io::Result<()> {
    let Some(marker) = desktop_marker(config, device) else {
        return if allowed { Err(std::io::Error::other("not a current device pairing")) } else { Ok(()) };
    };
    if allowed {
        std::fs::create_dir_all(marker.parent().expect("desktop-watch parent"))?;
        match std::fs::create_dir(&marker) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && desktop_allowed(config, device) => Ok(()),
            outcome => outcome,
        }
    } else {
        match std::fs::remove_dir(marker) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            outcome => outcome,
        }
    }
}

/// The window globs that are a game's: its title anywhere in a window's
/// title, and each program at the top of its install folder by name (a
/// Windows window's app id is its program's file name).
pub fn game_globs(title: &str, base: Option<&Path>) -> Vec<String> {
    let mut globs = Vec::new();
    let title = title.trim();
    // Windowcast globs have no escape syntax. Use executable names alone
    // when a literal title cannot be represented as a substring pattern.
    if !title.is_empty() && !title.contains(['*', '?']) {
        globs.push(format!("*{title}*"));
    }
    if let Some(entries) = base.and_then(|b| std::fs::read_dir(b).ok()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.to_ascii_lowercase().ends_with(".exe") && !name.contains(['*', '?']) && entry.path().is_file() {
                globs.push(name);
            }
        }
    }
    globs.sort();
    globs.dedup();
    globs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_window_is_the_default_and_a_choice_is_kept() {
        let dir = std::env::temp_dir().join(format!("agent-sharing-{}", std::process::id()));
        assert_eq!(of(&dir, "ab"), Sharing::All);
        set(&dir, "ab", Sharing::Games).unwrap();
        assert_eq!(of(&dir, "ab"), Sharing::Games);
        assert_eq!(of(&dir, "cd"), Sharing::All);
        set(&dir, "ab", Sharing::All).unwrap();
        assert_eq!(of(&dir, "ab"), Sharing::All);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_games_windows_are_its_title_and_its_programs() {
        let dir = std::env::temp_dir().join(format!("agent-game-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("Sandustry.exe"), b"").unwrap();
        std::fs::write(dir.join("readme.txt"), b"").unwrap();
        assert_eq!(game_globs(" Sandustry ", Some(&dir)), vec!["*Sandustry*".to_string(), "Sandustry.exe".to_string()]);
        assert_eq!(game_globs("", None), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
