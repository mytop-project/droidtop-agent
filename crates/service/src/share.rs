//! Store and forward through the person's own cloud share (docs/DESIGN.md
//! section 10, transport 3): `droidtop-agent share set <folder>` names a
//! folder their own sync tool (Drive, OneDrive, Dropbox, Nextcloud, a
//! Syncthing folder they already run) carries to the handheld, and
//! `droidtop-agent share webdav <url>` a WebDAV share both reach directly
//! (crate::webdav). Once a minute the running agent opens what paired devices
//! left for it and leaves them the library changes they have not had. Both
//! kinds are a libonii-sync [`Share`] (the network one opened through
//! libonii-net), so the letters and their sealing are the same on either, and
//! the same as Pythia's and OniiDroid's (mytop-project/tracker#1041).

use droidtop_agent_core::sync::LockExt;
#[cfg(test)]
use std::fs;

use droidtop_agent_core::keys::PeerId;
use droidtop_agent_core::mailbox::Envelope;
use droidtop_agent_core::manifest::{self, FileEntry};
use droidtop_agent_core::proto::{GameRef, Offer};
use droidtop_agent_core::saves;
use droidtop_agent_core::savesync::keep_copy;
use droidtop_agent_core::server::Host;
use onii_sync_rs::share::{self as lib_share, Share};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::Agent;

/// The share set on this computer: the WebDAV share when there is one, else the folder.
pub fn open(agent: &Agent) -> Result<Option<Share>, String> {
    if let Some(dav) = crate::webdav::current(agent).map_err(|e| format!("the WebDAV share's settings: {e}"))? {
        return crate::webdav::connect(agent, &dav).map(Some).map_err(|e| e.to_string());
    }
    let Some(folder) = agent.store.settings.locked().share.clone() else { return Ok(None) };
    if !folder.is_dir() {
        return Err(format!("{} is not there", folder.display()));
    }
    Share::folder(&folder).map(Some).map_err(|e| e.to_string())
}

pub fn process(agent: &Agent) -> Result<(), String> {
    let Some(share) = open(agent)? else { return Ok(()) };
    process_with(agent, &share)
}

/// [`process`] on a share the caller opened.
pub fn process_with(agent: &Agent, share: &Share) -> Result<(), String> {
    let (letters, failed) = share.collect(&agent.lib).map_err(|e| e.to_string())?;
    for (path, why) in failed {
        agent.events.warn("share", format!("Left {path} in the share: {why}"), json!({ "path": path }));
    }
    for letter in letters {
        match lib_share::unpack(&letter.payload) {
            Ok((envelope, contents)) => handle(agent, share, &letter.from, envelope, &contents),
            Err(e) => agent.events.warn(
                "share",
                format!("A message from {} could not be read: {e}", agent.store.device_name(&letter.from)),
                json!({ "peer": letter.from.to_hex() }),
            ),
        }
        if let Err(e) = share.remove(&letter.path) {
            agent.events.warn("share", format!("Could not remove {} from the share: {e}", letter.path), json!({ "path": letter.path }));
        }
    }
    send_library(agent, share)
}

fn handle(agent: &Agent, share: &Share, from: &PeerId, envelope: Envelope, contents: &[u8]) {
    match envelope {
        Envelope::Library { changes } => {
            let changed = agent.store.edit_library(|lib| {
                let changed = changes.into_iter().filter(|c| lib.apply(c.clone())).count();
                (changed, changed > 0)
            });
            if changed > 0 {
                let device = agent.store.device_name(from);
                agent.events.info(
                    "library",
                    format!("Library: {changed} changes from {device} through the cloud share."),
                    json!({ "peer": from.to_hex(), "device": device, "received": changed }),
                );
            }
        }
        Envelope::Saves { game, base, files } => {
            let sender = agent.store.device_name(from);
            let detail = json!({ "peer": from.to_hex(), "device": sender, "title": game.title, "key": game.key });
            // A queued letter may arrive after the person withdrew the offer. Pairing alone
            // authenticates the sender; it does not authorize writes to this computer's saves.
            let result = if current_offer(agent, from).saves {
                apply_saves(agent, &game, base, &files, contents, &sender)
            } else {
                Err("this computer does not offer its saves to this device".into())
            };
            match result {
                Ok(true) => agent.events.info("saves", format!("Saves of {} from {sender} through the cloud share.", game.title), detail),
                Ok(false) => {}
                Err(reason) => {
                    agent.events.warn("saves", format!("Saves of {} from {sender} not taken: {reason}", game.title), detail);
                    let reply = Envelope::SavesRefused { game, reason };
                    if let Ok(payload) = lib_share::pack(&reply, &[]) {
                        let _ = share.post(&agent.lib, from, &payload);
                    }
                }
            }
        }
        Envelope::SavesRefused { game, reason } => {
            let device = agent.store.device_name(from);
            agent.events.warn(
                "saves",
                format!("{device} could not take the saves of {}: {reason}", game.title),
                json!({ "peer": from.to_hex(), "device": device, "title": game.title, "key": game.key, "error": reason }),
            );
        }
    }
}

/// Applies a save set left in the share. When this computer's saves changed
/// too since the set's baseline, nobody wins: nothing here changes, the
/// handheld's set is kept as its device's copy under [`sender`], and a
/// refusal goes back to it; the next live sync asks the person which set to
/// keep. Ok(false) when the set was already here.
fn apply_saves(
    agent: &Agent,
    game: &GameRef,
    base: Vec<FileEntry>,
    files: &[FileEntry],
    contents: &[u8],
    sender: &str,
) -> Result<bool, String> {
    if game.key.starts_with("rom:") {
        return Err("Console battery saves use the explicit stopped-game live sync flow, not offline mail.".into());
    }
    let plan = agent.save_plan(game, false).ok_or("this computer knows no save location for the game")?;
    if plan.all_by_syncthing() {
        return Err("Syncthing already syncs this game's saves on this computer".into());
    }
    let (spec, roots) = (plan.spec, plan.roots);
    let listed = saves::collect_checked(&spec, &roots).map_err(|e| e.to_string())?;
    let current = manifest::checked(listed.clone()).map_err(|e| e.to_string())?;
    let incoming = droidtop_agent_core::savesync::checked_entries(&spec, files).map_err(|e| e.to_string())?;
    let agreed = droidtop_agent_core::savesync::checked_entries(&spec, &base).map_err(|e| e.to_string())?;
    let mut offset = 0usize;
    let mut payload = Vec::new();
    for f in files {
        let size = usize::try_from(f.size).map_err(|_| "save file is too large")?;
        let end = offset.checked_add(size).ok_or("save set is too large")?;
        let blob = contents.get(offset..end).ok_or("the save set arrived cut short")?;
        if droidtop_agent_core::hex::encode(&Sha256::digest(blob)) != f.sha256 {
            return Err(format!("{} arrived damaged", f.name));
        }
        payload.push((f.clone(), blob));
        offset = end;
    }
    if offset != contents.len() {
        return Err("save set contains unexpected trailing data".into());
    }
    // Already the same here (a live sync got there first): nothing to do.
    if manifest::same(&current, &incoming) {
        return Ok(false);
    }
    let archive = agent.store.dirs.archive().join(droidtop_agent_saves::file_key(&game.key));
    if !manifest::same(&current, &agreed) {
        // This computer's saves stay; authenticated incoming content is
        // written directly to its kept copy, without a public temporary path.
        droidtop_agent_core::savesync::keep_received_copy(&spec, &payload, &archive, sender).map_err(|e| e.to_string())?;
        return Err(format!(
            "this computer's saves changed too, so nothing was overwritten; yours are kept on it in {}, and your next sync with it asks which to keep",
            archive.display()
        ));
    }
    // A failed or interrupted write can be retried without losing the
    // pre-application set. Preserve the local originals before mutation.
    keep_copy(listed.into_iter(), &archive, &agent.store.name()).map_err(|e| e.to_string())?;
    let removed: Vec<String> = current.iter().filter(|(key, _)| !incoming.contains_key(*key)).map(|(_, file)| file.name.clone()).collect();
    droidtop_agent_core::savesync::apply_received_files(&spec, &roots, &payload, &removed).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Uses the same freshly read per-peer offer as the live server; also
/// checks the trust list again in case a device was unpaired since collection.
fn current_offer(agent: &Agent, peer: &PeerId) -> Offer {
    if agent.store.is_trusted(peer) {
        Host::offers(agent, peer)
    } else {
        Offer::NONE
    }
}

/// Leaves each currently offered paired device its permitted library changes.
fn send_library(agent: &Agent, share: &Share) -> Result<(), String> {
    let devices: Vec<String> = agent.store.devices_now().iter().map(|d| d.id.clone()).collect();
    for id in devices {
        let Ok(peer) = PeerId::from_hex(&id) else { continue };
        if !current_offer(agent, &peer).library {
            continue;
        }
        let pushed = agent.store.library_now().cursors.get(&id).map(|c| c.pushed).unwrap_or(0);
        // Use the live server's view, including its own-games-only rule for paired computers.
        let (changes, seq) = Host::library_pull(agent, &peer, pushed).map_err(|e| e.to_string())?;
        // Whoever opens a letter may run an older library that cannot read a
        // link (crate::library::LINK_FEATURE), and a letter has no hello to
        // say so: links travel only in live sessions.
        let changes: Vec<_> = changes.into_iter().filter(droidtop_agent_core::library::Change::readable_without_links).collect();
        if changes.is_empty() || !current_offer(agent, &peer).library {
            continue;
        }
        let payload = lib_share::pack(&Envelope::Library { changes }, &[]).map_err(|e| e.to_string())?;
        share.post(&agent.lib, &peer, &payload).map_err(|e| e.to_string())?;
        agent.store.edit_library(|lib| {
            lib.cursors.entry(id).or_default().pushed = seq;
            ((), true)
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use droidtop_agent_core::keys::DeviceKey;
    use droidtop_agent_core::library::{Change, Install, ScannedGame};
    use droidtop_agent_core::mailbox;
    use droidtop_agent_core::pairing::Kind;
    use droidtop_agent_core::share::{Folder, Share as _};
    use droidtop_agent_saves::UserSaves;
    use droidtop_agent_scan::Scan;
    use droidtop_agent_store::Dirs;
    use std::path::PathBuf;
    use std::time::Instant;

    /// The agent's view of the share is libonii-sync's; the paired device's is mytop-sync's own, so the
    /// letters each leaves must open on the other.
    struct Fixture {
        root: PathBuf,
        agent: Agent,
        lib_share: Share,
        share: Folder,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("dta-offline-offer-{name}-{}", std::process::id()));
            // Only our test fixture, not the real user's agent or game folders.
            fs::create_dir_all(&root).unwrap();
            // macOS's system temporary directory can be reached through /var
            // (a symlink to /private/var). The save resolver deliberately opens
            // every component without following links. Resolve only this known,
            // already-created fixture root; test links inside it still reach the
            // production no-follow checks unchanged.
            let root = root.canonicalize().unwrap();
            let dirs = Dirs { config: root.join("config"), data: root.join("data"), computer: root.join("host") };
            for dir in [&dirs.config, &dirs.data, &dirs.computer] {
                fs::create_dir_all(dir).unwrap();
            }
            let agent = Agent::open_in(dirs).unwrap();
            *agent.scan.locked() = Some((Instant::now(), Scan::default()));
            fs::create_dir_all(root.join("share")).unwrap();
            let lib_share = Share::folder(&root.join("share")).unwrap();
            let share = Folder::new(root.join("share"));
            Self { root, agent, lib_share, share }
        }

        fn letters(&self, peer: &DeviceKey) -> Vec<Envelope> {
            let (letters, failures) = mailbox::collect_via(&self.share, peer, |from| *from == self.agent.store.peer_id()).unwrap();
            assert!(failures.is_empty());
            letters
                .into_iter()
                .map(|letter| {
                    let envelope = mailbox::unpack(&letter.payload).unwrap().0;
                    self.share.remove(&letter.path).unwrap();
                    envelope
                })
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn entry(bytes: &[u8]) -> FileEntry {
        FileEntry {
            name: "<base>/fixture.sav".into(),
            size: bytes.len() as u64,
            mtime_ms: 1660000000000,
            sha256: droidtop_agent_core::hex::encode(&Sha256::digest(bytes)),
        }
    }

    fn send_save(f: &Fixture, peer: &DeviceKey, game: &GameRef, base: &[u8], incoming: &[u8]) {
        let envelope = Envelope::Saves { game: game.clone(), base: vec![entry(base)], files: vec![entry(incoming)] };
        let payload = mailbox::pack(&envelope, &[incoming.to_vec()]).unwrap();
        mailbox::post_via(&f.share, peer, &f.agent.store.peer_id(), &payload).unwrap();
        process_with(&f.agent, &f.lib_share).unwrap();
    }

    #[test]
    fn offline_saves_check_current_offer_before_touching_files() {
        let f = Fixture::new("saves");
        let peer = DeviceKey::generate();
        f.agent.store.add_device(peer.peer_id(), "Fixture PC", Kind::Computer).unwrap();
        let game = GameRef { key: "steam:9000001".into(), title: "Fixture game".into() };
        let saves = f.root.join("game");
        fs::create_dir_all(&saves).unwrap();
        let save = saves.join("fixture.sav");
        fs::write(&save, b"before").unwrap();
        f.agent.saves.user.locked().insert(game.key.clone(), UserSaves { patterns: vec!["<base>/fixture.sav".into()], base: Some(saves) });

        // Pairing by itself cannot grant saved-game writes, even with a valid baseline and encrypted message.
        send_save(&f, &peer, &game, b"before", b"after");
        assert_eq!(fs::read(&save).unwrap(), b"before");
        assert!(f
            .letters(&peer)
            .iter()
            .any(|letter| matches!(letter, Envelope::SavesRefused { reason, .. } if reason.contains("does not offer"))));
        let archive = f.agent.store.dirs.archive().join(droidtop_agent_saves::file_key(&game.key));
        assert!(!archive.exists());

        f.agent.store.set_offer(&peer.peer_id().to_hex(), None, Some(true));
        f.agent.store.save_settings().unwrap();
        send_save(&f, &peer, &game, b"before", b"after");
        assert_eq!(fs::read(&save).unwrap(), b"after");
        assert!(!f.letters(&peer).iter().any(|l| matches!(l, Envelope::SavesRefused { .. })));

        // While the offer is still active, differing edits remain two distinct saves.
        send_save(&f, &peer, &game, b"before", b"other");
        assert_eq!(fs::read(&save).unwrap(), b"after");
        let saved = droidtop_agent_core::savesync::copy_dir(&archive, "Fixture PC").join("base/fixture.sav");
        assert_eq!(fs::read(saved).unwrap(), b"other");
        assert!(f
            .letters(&peer)
            .iter()
            .any(|l| matches!(l, Envelope::SavesRefused { reason, .. } if reason.contains("nothing was overwritten"))));

        f.agent.store.set_offer(&peer.peer_id().to_hex(), Some(false), None);
        f.agent.store.save_settings().unwrap();
        send_save(&f, &peer, &game, b"after", b"revoked");
        assert_eq!(fs::read(&save).unwrap(), b"after");
        assert!(f
            .letters(&peer)
            .iter()
            .any(|letter| matches!(letter, Envelope::SavesRefused { reason, .. } if reason.contains("does not offer"))));
    }

    #[cfg(unix)]
    #[test]
    fn offline_save_link_refusal_preserves_the_peer_and_local_original() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new("save-links");
        let peer = DeviceKey::generate();
        f.agent.store.add_device(peer.peer_id(), "Fixture PC", Kind::Computer).unwrap();
        f.agent.store.set_offer(&peer.peer_id().to_hex(), None, Some(true));
        f.agent.store.save_settings().unwrap();
        let game = GameRef { key: "steam:9000001".into(), title: "Fixture".into() };
        let saves = f.root.join("game");
        let outside = f.root.join("outside.sav");
        fs::create_dir(&saves).unwrap();
        fs::write(&outside, b"outside").unwrap();
        symlink(&outside, saves.join("fixture.sav")).unwrap();
        f.agent
            .saves
            .user
            .locked()
            .insert(game.key.clone(), UserSaves { patterns: vec!["<base>/fixture.sav".into()], base: Some(saves.clone()) });
        send_save(&f, &peer, &game, b"outside", b"malicious");
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        assert!(saves.join("fixture.sav").is_symlink());
        assert!(f.letters(&peer).iter().any(|l| matches!(l, Envelope::SavesRefused { .. })));
        fs::remove_file(saves.join("fixture.sav")).unwrap();
        fs::write(saves.join("fixture.sav"), b"before").unwrap();
        send_save(&f, &peer, &game, b"before", b"after");
        assert_eq!(fs::read(saves.join("fixture.sav")).unwrap(), b"after");
        let archive = f.agent.store.dirs.archive().join(droidtop_agent_saves::file_key(&game.key));
        assert_eq!(
            fs::read(droidtop_agent_core::savesync::copy_dir(&archive, &f.agent.store.name()).join("base/fixture.sav")).unwrap(),
            b"before"
        );
    }

    fn game(key: &str) -> ScannedGame {
        ScannedGame { key: key.into(), title: key.into(), platform: None, install: Install { installed: true, ..Default::default() } }
    }

    #[test]
    fn offline_library_respects_offer_and_filters_other_devices() {
        let f = Fixture::new("library");
        let peer = DeviceKey::generate();
        let other = DeviceKey::generate();
        f.agent.store.add_device(peer.peer_id(), "Fixture PC", Kind::Computer).unwrap();
        f.agent.store.edit_library(|lib| {
            lib.update_device(&f.agent.store.peer_id(), "Host", vec![game("steam:9000001"), game("app:private")]);
            lib.update_device(&other.peer_id(), "Another device", vec![game("steam:9000002")]);
            ((), true)
        });
        process_with(&f.agent, &f.lib_share).unwrap();
        assert!(f.letters(&peer).is_empty());

        f.agent.store.set_offer(&peer.peer_id().to_hex(), Some(true), None);
        f.agent.store.save_settings().unwrap();
        process_with(&f.agent, &f.lib_share).unwrap();
        let letters = f.letters(&peer);
        let [Envelope::Library { changes }] = letters.as_slice() else { panic!("expected one library letter") };
        assert!(
            matches!(changes.as_slice(), [Change::Install { game, device, .. }] if game == "steam:9000001" && device == &f.agent.store.peer_id().to_hex())
        );

        f.agent.store.set_offer(&peer.peer_id().to_hex(), Some(false), None);
        f.agent.store.save_settings().unwrap();
        f.agent.store.edit_library(|lib| {
            lib.update_device(&f.agent.store.peer_id(), "Host", vec![game("steam:9000003")]);
            ((), true)
        });
        process_with(&f.agent, &f.lib_share).unwrap();
        assert!(f.letters(&peer).is_empty());
    }
}
