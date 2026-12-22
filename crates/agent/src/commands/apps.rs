//! Android apps following the person between paired devices (mytop-project/tracker#1012; mytop-sync docs/APPS.md):
//! `apps`, `apps installed`, `apps send`, `apps accept`, `apps decline`, `apps withdraw`.

use std::sync::Arc;

use droidtop_agent_core::apps::OfferState;
use droidtop_agent_core::keys::PeerId;
use droidtop_agent_service::apps::{self, describe, size, Kept};
use droidtop_agent_service::Agent;

use super::usage;

fn state_words(state: &OfferState) -> String {
    match state {
        OfferState::Waiting => "waiting for an answer".into(),
        OfferState::Accepted => "accepted, arriving".into(),
        OfferState::Declined => "declined".into(),
        OfferState::Expired => "expired".into(),
        OfferState::Installed => "installed".into(),
        OfferState::Failed { message } => format!("failed: {message}"),
    }
}

fn line(k: &Kept, to_or_from: &str) -> String {
    format!("{}  {} {} {}: {}", &k.offer.id[..8], describe(&k.offer), to_or_from, k.peer_name, state_words(&k.state))
}

pub fn apps(agent: &Arc<Agent>, args: &[&str]) -> Result<(), String> {
    match args {
        [] => list(agent),
        ["installed"] => installed(agent),
        ["send", device, package] => send(agent, device, package, false),
        ["send", device, package, "--with-data"] | ["send", "--with-data", device, package] => send(agent, device, package, true),
        ["accept", id] => answer(agent, id, true),
        ["decline", id] => answer(agent, id, false),
        ["withdraw", id] => {
            apps::withdraw(agent, id)?;
            println!("Withdrawn.");
            Ok(())
        }
        _ => Err(usage("apps")),
    }
}

fn list(agent: &Arc<Agent>) -> Result<(), String> {
    agent.apps.store.prune();
    let incoming = agent.apps.store.incoming();
    let outgoing = agent.apps.store.outgoing();
    if incoming.is_empty() && outgoing.is_empty() {
        println!("No app offers. Send one with: droidtop-agent apps send <device> <package>");
        return Ok(());
    }
    if !incoming.is_empty() {
        println!("Offered to this computer:");
        for k in &incoming {
            println!("  {}", line(k, "from"));
        }
    }
    if !outgoing.is_empty() {
        println!("Offered by this computer:");
        for k in &outgoing {
            println!("  {}", line(k, "to"));
        }
    }
    if incoming.iter().any(|k| k.state == OfferState::Waiting) {
        println!("Answer with: droidtop-agent apps accept <id>   or   droidtop-agent apps decline <id>");
    }
    Ok(())
}

fn installed(agent: &Arc<Agent>) -> Result<(), String> {
    let found = agent.apps.atl.installed();
    if found.is_empty() {
        println!("No Android apps are installed here (ATL keeps them in {}).", agent.apps.atl.base.display());
    }
    for app in found {
        let version = app.version_name.as_deref().unwrap_or("?");
        println!("{}  {} {version}, {}", app.package, app.label, size(app.apk_bytes));
    }
    Ok(())
}

fn send(agent: &Arc<Agent>, device: &str, package: &str, with_data: bool) -> Result<(), String> {
    let wanted = device.to_lowercase();
    let matches: Vec<_> =
        agent.store.devices_now().into_iter().filter(|d| d.id.starts_with(&wanted) || d.name.to_lowercase() == wanted).collect();
    let target = match matches.as_slice() {
        [one] => one.clone(),
        [] => return Err("No paired device has that id or name.".into()),
        _ => return Err("More than one paired device matches; give more of the id.".into()),
    };
    let peer = PeerId::from_hex(&target.id).map_err(|e| e.to_string())?;
    let offer = apps::send(agent, &peer, package, with_data)?;
    println!("Offered {} to {}. It installs once someone accepts it there.", describe(&offer), target.name);
    // The push runs on its own thread; wait for its result while the command is in the foreground.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60 * 30);
    let mut last = OfferState::Waiting;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let Some(k) = agent.apps.store.outgoing().into_iter().find(|k| k.offer.id == offer.id) else { break };
        if k.state != last {
            last = k.state.clone();
            println!("{}: {}", target.name, state_words(&last));
        }
        if last.is_final() {
            break;
        }
        if agent.events.since(0).iter().rev().any(|e| {
            e.kind == "app_send" && e.detail.get("id").and_then(|v| v.as_str()) == Some(offer.id.as_str()) && e.message.contains("fetch")
        }) {
            println!("{} will fetch it when it next connects to this computer (keep `droidtop-agent run` going).", target.name);
            break;
        }
    }
    Ok(())
}

fn answer(agent: &Arc<Agent>, id: &str, accept: bool) -> Result<(), String> {
    let k = apps::find_incoming(agent, id)?;
    if accept {
        if let Some(why) = agent.apps.atl.refusal(&k.offer) {
            return Err(why);
        }
    }
    let k = apps::answer_offer(agent, &k.offer.id, accept)?;
    if accept {
        println!("Accepted {} from {}. It arrives and installs when {} sends it.", describe(&k.offer), k.peer_name, k.peer_name);
    } else {
        println!("Declined {} from {}.", k.offer.label, k.peer_name);
    }
    Ok(())
}
