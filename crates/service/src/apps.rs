//! Android apps following the person between paired devices (mytop-project/tracker#1012,
//! convergence step C2; mytop-sync docs/APPS.md): what the agent answers when a paired device
//! offers it an app, how it asks the person, how it installs through ATL, and how it sends an
//! app of its own.
//!
//! An offer made to this computer waits for the person: a desktop notification with Install and
//! Decline where the desktop has `notify-send`, the agent's window, or `droidtop-agent apps
//! accept|decline <id>`. Nothing is sent before the person says yes, and nothing is installed
//! that is not what was offered.
//!
//! Sending: the offer is kept for the other device, then pushed to it straight away when it can
//! be reached and answers app offers; a handheld that cannot be reached fetches it the next time
//! it connects (the pull flow).

use std::io;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use droidtop_agent_core::apps::{self, AppOffer, OfferState, Outcome, OFFER_LIFETIME_MS};
use droidtop_agent_core::keys::PeerId;
use droidtop_agent_store::Dirs;
use serde_json::json;
use sync_apps::atl::Atl;
pub use sync_apps::store::Kept;
use sync_apps::store::{now_ms, Store};

use crate::Agent;

/// This computer's app offers and ATL.
pub struct Apps {
    /// Shared with the threads that wait for the person's answer.
    pub store: Arc<Store>,
    pub atl: Atl,
}

impl Apps {
    /// The offers kept under the agent's data folder (`apps/`), and ATL as this session has it.
    pub fn open(dirs: &Dirs) -> io::Result<Apps> {
        Ok(Apps { store: Arc::new(Store::open(dirs.data.join("apps"))?), atl: Atl::from_env() })
    }
}

/// A size in words.
pub fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.0} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

/// One line saying what an offer is: "Notes 2.0, with its data, 24 MB".
pub fn describe(offer: &AppOffer) -> String {
    let version = offer.version_name.as_deref().map(|v| format!(" {v}")).unwrap_or_default();
    let data = if offer.with_data { ", with its data" } else { "" };
    format!("{}{version}{data}, {}", offer.label, size(offer.bytes()))
}

fn device_name(agent: &Agent, peer: &PeerId) -> String {
    let id = peer.to_hex();
    agent.store.devices_now().into_iter().find(|d| d.id == id).map(|d| d.name).unwrap_or_else(|| droidtop_agent_core::keys::short(peer))
}

// The receiving side (Host).

/// Whether ATL's program is on this computer.
pub fn atl_installed(atl: &Atl) -> bool {
    if atl.program.components().count() > 1 {
        return atl.program.is_file();
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(&atl.program).is_file()))
}

pub(crate) fn offered(agent: &Agent, peer: &PeerId, offer: AppOffer) -> Result<OfferState, String> {
    let from = device_name(agent, peer);
    let refusal = if atl_installed(&agent.apps.atl) {
        agent.apps.atl.refusal(&offer)
    } else {
        Some("This computer has no Android runtime yet (the onii-atl package).".to_string())
    };
    let state = agent.apps.store.take_offer(peer, &from, offer.clone(), true)?;
    if state != OfferState::Waiting {
        return Ok(state);
    }
    if let Some(why) = refusal {
        let failed = OfferState::Failed { message: why.clone() };
        agent.apps.store.set_incoming(&offer.id, failed.clone());
        agent.events.warn("app_refused", format!("{from} offered {}: {why}", offer.label), json!({ "id": offer.id, "device": from }));
        return Ok(failed);
    }
    agent.events.info(
        "app_offer",
        format!("{from} wants to send you {}. Install it with: droidtop-agent apps accept {}", describe(&offer), &offer.id[..8]),
        json!({ "id": offer.id, "device": from, "package": offer.package, "label": offer.label, "with_data": offer.with_data, "bytes": offer.bytes() }),
    );
    ask_person(agent.apps.store.clone(), from, offer);
    Ok(OfferState::Waiting)
}

/// Asks the person through a desktop notification with Install and Decline, where the desktop
/// has `notify-send` (libnotify 0.7.9 or later, which waits for the answer). Nothing happens
/// without an answer; the offer expires on its own. The window and the command line answer too.
fn ask_person(store: Arc<Store>, from: String, offer: AppOffer) {
    if cfg!(not(target_os = "linux")) {
        return;
    }
    thread::spawn(move || {
        let body = format!(
            "{}\nPackage {}{}",
            describe(&offer),
            offer.package,
            if offer.with_data { "\nIts data here will be replaced; the current data is kept aside." } else { "" }
        );
        let child = Command::new("notify-send")
            .args(["--app-name=Onii Rainbow", "--icon=android", "--urgency=normal", "--expire-time=0"])
            .args(["--action=install=Install", "--action=decline=Decline", "--wait"])
            .arg(format!("{from} wants to send you {}", offer.label))
            .arg(body)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(child) = child else { return };
        let Ok(out) = child.wait_with_output() else { return };
        let answer = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let accept = match answer.as_str() {
            "install" => true,
            "decline" => false,
            _ => return,
        };
        // An offer already answered elsewhere (the window, the command line) keeps that answer.
        let _ = store.answer(&offer.id, accept);
    });
}

/// The person's answer to an offer made to this computer: [`accept`] lets its files come.
pub fn answer_offer(agent: &Agent, id: &str, accept: bool) -> Result<Kept, String> {
    let kept = agent.apps.store.answer(id, accept)?;
    let verb = if accept { "Accepted" } else { "Declined" };
    agent.events.info(
        "app_offer",
        format!("{verb} {} from {}.", kept.offer.label, kept.peer_name),
        json!({ "id": id, "accepted": accept }),
    );
    Ok(kept)
}

/// The offer made to this computer whose id starts with [`prefix`].
pub fn find_incoming(agent: &Agent, prefix: &str) -> Result<Kept, String> {
    let all: Vec<Kept> = agent.apps.store.incoming().into_iter().filter(|k| k.offer.id.starts_with(&prefix.to_lowercase())).collect();
    match all.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err("No app offer here has that id.".into()),
        _ => Err("More than one app offer starts with that; give more of the id.".into()),
    }
}

pub(crate) fn arrived(agent: &Agent, peer: &PeerId, offer: &AppOffer, folder: &std::path::Path) -> OfferState {
    let from = device_name(agent, peer);
    let state = match agent.apps.atl.install(offer, folder) {
        Ok(done) => {
            let kept = done.previous_data.map(|p| format!(" Its earlier data is kept in {}.", p.display())).unwrap_or_default();
            agent.events.info(
                "app_installed",
                format!("Installed {} from {from}.{kept}", offer.label),
                json!({ "id": offer.id, "package": offer.package }),
            );
            notify(&format!("{} is installed", offer.label), &format!("Sent from {from}. It is in your apps."));
            OfferState::Installed
        }
        Err(why) => {
            agent.events.warn("app_install", format!("{} from {from} was not installed: {why}", offer.label), json!({ "id": offer.id }));
            notify(&format!("{} was not installed", offer.label), &why);
            OfferState::Failed { message: why }
        }
    };
    agent.apps.store.set_incoming(&offer.id, state.clone());
    state
}

/// A notification that asks nothing; skipped where there is no `notify-send`.
fn notify(title: &str, body: &str) {
    if cfg!(target_os = "linux") {
        let _ = Command::new("notify-send")
            .args(["--app-name=Onii Rainbow", "--icon=android"])
            .arg(title)
            .arg(body)
            .stderr(Stdio::null())
            .spawn();
    }
}

// The sending side.

/// Offers [`package`] (an app ATL installed here) to [`peer`], [`with_data`] or not, and starts
/// sending it: pushed now if the device can be reached and takes app offers, else kept for it to
/// fetch. Answers the offer.
pub fn send(agent: &Arc<Agent>, peer: &PeerId, package: &str, with_data: bool) -> Result<AppOffer, String> {
    let to = device_name(agent, peer);
    if !agent.store.is_trusted(peer) {
        return Err("That device is not paired with this computer.".into());
    }
    let id = apps::new_id();
    let folder = agent.apps.store.new_outgoing_files(&id).map_err(|e| e.to_string())?;
    let offer = match agent.apps.atl.make_offer(package, with_data, &folder, now_ms()) {
        Ok(o) => o,
        Err(why) => {
            let _ = std::fs::remove_dir_all(folder.parent().unwrap_or(&folder));
            return Err(why);
        }
    };
    agent.apps.store.keep_outgoing(peer, &to, offer.clone()).map_err(|e| e.to_string())?;
    agent.events.info("app_send", format!("Offered {} to {to}.", describe(&offer)), json!({ "id": offer.id, "device": to }));
    let (a, p, o) = (agent.clone(), *peer, offer.clone());
    thread::spawn(move || push(&a, &p, &o));
    Ok(offer)
}

/// Pushes a kept offer to [`peer`] if it can be reached: waits for its person's answer, then
/// sends the files. A device that cannot be reached, or does not take pushed offers, fetches it
/// itself later.
fn push(agent: &Arc<Agent>, peer: &PeerId, offer: &AppOffer) {
    let to = device_name(agent, peer);
    let mut session = match agent.reach(peer) {
        Ok(s) => s,
        Err(why) => {
            agent.events.info(
                "app_send",
                format!("{to} is not reachable now ({why}); it can fetch {} when it connects.", offer.label),
                json!({ "id": offer.id }),
            );
            return;
        }
    };
    if !session.states(apps::FEATURE) {
        agent.events.info("app_send", format!("{to} will fetch {} when it next connects.", offer.label), json!({ "id": offer.id }));
        session.bye();
        return;
    }
    let result = (|| -> Result<OfferState, String> {
        let mut state = apps::offer(&mut session.ch, offer).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_millis(OFFER_LIFETIME_MS as u64);
        while state == OfferState::Waiting && Instant::now() < deadline {
            if agent.apps.store.outgoing().iter().any(|k| k.offer.id == offer.id && k.state.is_final()) {
                // Withdrawn here meanwhile.
                let _ = apps::withdraw(&mut session.ch, &offer.id);
                return Ok(OfferState::Declined);
            }
            thread::sleep(Duration::from_secs(2));
            state = apps::state(&mut session.ch, &offer.id).map_err(|e| e.to_string())?;
        }
        if state != OfferState::Accepted {
            return Ok(state);
        }
        let folder = agent.apps.store.outgoing_source(peer, &offer.id).map(|(_, f)| f).ok_or("the offer's files are gone")?;
        apps::push(&mut session.ch, offer, &folder, &mut |_d: u64, _t: u64| {}).map_err(|e| e.to_string())
    })();
    session.bye();
    let state = result.unwrap_or_else(|message| OfferState::Failed { message });
    if state == OfferState::Waiting {
        // Still unanswered when the push stopped waiting: leave it for the device to fetch.
        return;
    }
    let line = match &state {
        OfferState::Installed => format!("{to} installed {}.", offer.label),
        OfferState::Declined => format!("{to} declined {}.", offer.label),
        OfferState::Expired => format!("Nobody answered on {to}; the offer of {} expired.", offer.label),
        OfferState::Failed { message } => format!("{} was not sent to {to}: {message}", offer.label),
        _ => return,
    };
    agent.events.info("app_send", line, json!({ "id": offer.id, "state": state }));
    agent.apps.store.set_outgoing(&offer.id, state);
}

/// Withdraws an offer this computer made: the other device can no longer fetch it.
pub fn withdraw(agent: &Agent, id: &str) -> Result<(), String> {
    let kept = agent
        .apps
        .store
        .outgoing()
        .into_iter()
        .find(|k| k.offer.id.starts_with(id))
        .ok_or("This computer made no app offer with that id.")?;
    agent.apps.store.set_outgoing(&kept.offer.id, OfferState::Declined);
    Ok(())
}

// What a handheld fetching an offer sees (Host).

pub(crate) fn done(agent: &Agent, peer: &PeerId, id: &str, outcome: Outcome) {
    let to = device_name(agent, peer);
    if let Some(kept) = agent.apps.store.outgoing().into_iter().find(|k| k.offer.id == id) {
        let line = match &outcome {
            Outcome::Installed => format!("{to} installed {}.", kept.offer.label),
            Outcome::Declined => format!("{to} declined {}.", kept.offer.label),
            Outcome::Failed { message } => format!("{} was not installed on {to}: {message}", kept.offer.label),
        };
        agent.events.info("app_send", line, json!({ "id": id }));
    }
    agent.apps.store.finish_outgoing(peer, id, outcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_one_line_descriptions() {
        assert_eq!(size(512), "1 KB");
        assert_eq!(size(24 * 1024 * 1024), "24 MB");
        assert_eq!(size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
        let offer = AppOffer {
            id: apps::new_id(),
            package: "org.example.notes".into(),
            label: "Notes".into(),
            version_name: Some("2.0".into()),
            version_code: 2,
            signers: Vec::new(),
            abis: Vec::new(),
            files: vec![apps::AppFile { path: apps::BASE_APK.into(), size: 2 * 1024 * 1024, sha256: "ab".repeat(32) }],
            with_data: false,
            made_ms: 0,
        };
        assert_eq!(describe(&offer), "Notes 2.0, 2 MB");
    }
}
