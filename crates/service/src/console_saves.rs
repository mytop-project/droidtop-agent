//! Explicitly opted-in native Linux RetroArch/mGBA battery save profile.
//! No title fallback, emulator-wide root, state/card guessing or offline
//! mailbox applies. A profile lives only for this agent process.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use droidtop_agent_core::saves::{parse_name, Roots, SaveSpec};
use droidtop_agent_core::server::SaveFilePolicy;
use droidtop_agent_scan::Found;

const LIMIT: u64 = 1024 * 1024;
const FALSE_FLAGS: &[&str] =
    &["auto_overrides_enable", "sort_savefiles_enable", "sort_savefiles_by_content_enable", "savefiles_in_content_dir"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    config: PathBuf,
    root: PathBuf,
    rom: PathBuf,
    name: String,
}

fn checked_real_path(path: &Path, dir: bool) -> Result<PathBuf, String> {
    let real = fs::canonicalize(path).map_err(|e| e.to_string())?;
    if !path.is_absolute() || real != path {
        return Err("Select the exact real, absolute path, not a link or alias.".into());
    }
    let kind = fs::symlink_metadata(&real).map_err(|e| e.to_string())?.file_type();
    if if dir { !kind.is_dir() } else { !kind.is_file() } {
        return Err("The selected path is not the expected regular file or directory.".into());
    }
    Ok(real)
}

fn read_config(config: &Path, approved_root: &Path) -> Result<(), String> {
    checked_real_path(config, false)?;
    if fs::metadata(config).map_err(|e| e.to_string())?.len() > LIMIT {
        return Err("RetroArch configuration is unexpectedly large.".into());
    }
    let text = fs::read_to_string(config).map_err(|e| e.to_string())?;
    let mut values = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with("#include") {
            return Err("Included RetroArch configuration is not supported by this exact profile.".into());
        }
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key != "savefile_directory" && !FALSE_FLAGS.contains(&key) {
            continue;
        }
        let value = value
            .trim()
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .ok_or("The selected RetroArch setting must have an explicit quoted value.")?;
        if values.insert(key, value).is_some() {
            return Err("The selected RetroArch configuration repeats a save setting.".into());
        }
    }
    for flag in FALSE_FLAGS {
        if values.get(flag) != Some(&"false") {
            return Err(format!("RetroArch {flag} must explicitly be false for the single-file profile."));
        }
    }
    let configured = values.get("savefile_directory").ok_or("RetroArch savefile_directory is not explicit.")?;
    if checked_real_path(Path::new(configured), true)? != approved_root {
        return Err("RetroArch savefile_directory does not match your approved save directory.".into());
    }
    Ok(())
}

impl Profile {
    pub fn resolve(found: &Found, config: &Path, approved_root: &Path, idle: bool) -> Result<Self, String> {
        if !idle {
            return Err("Close RetroArch and keep it closed while syncing its battery save.".into());
        }
        if !found.game.key.starts_with("rom:gba/") || found.game.platform.as_deref() != Some("gba") || !found.game.install.installed {
            return Err("Only a uniquely installed raw GBA ROM using mGBA is supported.".into());
        }
        let rom = checked_real_path(Path::new(found.game.install.path.as_deref().ok_or("No installed ROM path.")?), false)?;
        if !rom.extension().and_then(|v| v.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("gba")) {
            return Err("Only a standalone .gba ROM is supported, not an archive or disc descriptor.".into());
        }
        let stem = rom.file_stem().and_then(|n| n.to_str()).ok_or("ROM name is not valid text.")?;
        let name = format!("<base>/{stem}.srm");
        if name.contains(['*', '?']) || name.len() > 200 || parse_name(&name).is_none() {
            return Err("ROM save name is not portable.".into());
        }
        let config = checked_real_path(config, false)?;
        let root = checked_real_path(approved_root, true)?;
        read_config(&config, &root)?;
        let destination = root.join(format!("{stem}.srm"));
        match fs::symlink_metadata(&destination) {
            Ok(meta) if !meta.is_file() || meta.len() > LIMIT => {
                return Err("The battery save must be a regular file no larger than 1 MiB.".into())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        Ok(Self { config, root, rom, name })
    }

    pub fn revalidate(&self, found: &Found, idle: bool) -> Result<(), String> {
        if Self::resolve(found, &self.config, &self.root, idle)? == *self {
            Ok(())
        } else {
            Err("The exact approved ROM or save profile has changed; select it again.".into())
        }
    }

    pub fn spec(&self) -> (SaveSpec, Roots) {
        (SaveSpec { patterns: vec![self.name.clone()] }, Roots::from([("<base>".into(), self.root.clone())]))
    }

    pub fn policy(&self) -> SaveFilePolicy {
        SaveFilePolicy { name: self.name.clone(), max_bytes: LIMIT }
    }
}

/// Require an actual Linux process inspection. Missing/inaccessible state
/// is not evidence that a native RetroArch instance has stopped.
#[cfg(target_os = "linux")]
pub fn retroarch_idle() -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(uid) = fs::metadata("/proc/self").map(|m| m.uid()) else {
        return false;
    };
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        if !entry.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let path = entry.path();
        let owner = match entry.metadata() {
            Ok(m) => m.uid(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        if owner != uid {
            continue;
        }
        let comm = match fs::read_to_string(path.join("comm")) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        let lower = comm.trim().to_ascii_lowercase();
        if lower.starts_with("retroarch") {
            return false;
        }
        let cmdline = match fs::read(path.join("cmdline")) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        for (i, arg) in cmdline.split(|b| *b == 0).enumerate() {
            let arg = String::from_utf8_lossy(arg).to_ascii_lowercase();
            if arg == "org.libretro.retroarch"
                || i == 0 && Path::new(&arg).file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("retroarch"))
            {
                return false;
            }
        }
    }
    true
}
#[cfg(not(target_os = "linux"))]
pub fn retroarch_idle() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use droidtop_agent_core::library::{Install, ScannedGame};
    fn fixture() -> (PathBuf, Found, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("console-profile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        let rom = dir.join("Demo.gba");
        let root = dir.join("saves");
        let config = dir.join("retroarch.cfg");
        fs::write(&rom, b"fixture ROM").unwrap();
        fs::create_dir(&root).unwrap();
        let mut data = format!("savefile_directory = \"{}\"\n", root.display());
        for flag in FALSE_FLAGS {
            data.push_str(&format!("{flag} = \"false\"\n"));
        }
        fs::write(&config, data).unwrap();
        let found = Found::new(ScannedGame {
            key: "rom:gba/demo".into(),
            title: "Demo".into(),
            platform: Some("gba".into()),
            install: Install { installed: true, path: Some(rom.display().to_string()), ..Default::default() },
        });
        (dir, found, config, root)
    }
    #[test]
    fn exact_profile_requires_stopped_game_and_explicit_unchanged_flat_config() {
        let (dir, found, config, root) = fixture();
        assert!(Profile::resolve(&found, &config, &root, false).is_err());
        let profile = Profile::resolve(&found, &config, &root, true).unwrap();
        assert_eq!(profile.policy().name, "<base>/Demo.srm");
        assert_eq!(profile.policy().max_bytes, LIMIT);
        fs::write(root.join("Demo.srm"), vec![0; LIMIT as usize + 1]).unwrap();
        assert!(profile.revalidate(&found, true).is_err());
        fs::remove_file(root.join("Demo.srm")).unwrap();
        fs::write(root.join("Demo.srm"), b"save").unwrap();
        assert!(profile.revalidate(&found, true).is_ok());
        let old = fs::read_to_string(&config).unwrap();
        fs::write(&config, old.replace("sort_savefiles_enable = \"false\"", "sort_savefiles_enable = \"true\"")).unwrap();
        assert!(profile.revalidate(&found, true).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
