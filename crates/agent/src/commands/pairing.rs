//! `pair`: pairing with a handheld or another computer, on the console. The pairing itself runs in libonii-sync
//! (mytop-project/tracker#1041); what is printed and asked is the program's.

use std::io::Write;
use std::sync::Arc;

use droidtop_agent_service::Agent;
use onii_sync_rs::{compare, pair};

pub fn pair(agent: &Arc<Agent>, args: &[&str]) -> Result<(), String> {
    let name = match args {
        ["compare"] => compare_offer(agent),
        ["find"] => compare_find(agent),
        [] => show(agent),
        code => pair::pair(&agent.lib, &code.join(" ")).map_err(|e| e.message),
    }?;
    println!("Paired with {name}.");
    Ok(())
}

fn ask(question: &str) -> String {
    print!("{question} ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.trim().to_lowercase()
}

/// `droidtop-agent pair`: shows this computer's address and a code until a device pairs with it.
fn show(agent: &Agent) -> Result<String, String> {
    let showing = pair::show(&agent.lib).map_err(|e| e.message)?;
    let (port, code) = (showing.port, showing.code.clone());
    println!("On droidtop: Settings > Computers > Pair a computer > Use a code from the computer.");
    if showing.places.is_empty() {
        println!("Address: this computer's address, port {port}");
    }
    for (i, place) in showing.places.iter().enumerate() {
        println!("{} {}  ({})", if i == 0 { "Address:" } else { "     or:" }, place.address, place.label);
    }
    println!("Code:    {} {}", &code[..3], &code[3..]);
    if !showing.addresses.is_empty() {
        println!("On another computer: droidtop-agent pair '{}'", showing.invite);
    }
    println!(
        "(An Android emulator reaches this computer at 10.0.2.2:{port}.) Waiting up to {} minutes; Ctrl+C stops.",
        showing.for_ms.div_ceil(60_000)
    );
    pair::wait(&agent.lib, showing, None).map_err(|e| e.message)
}

fn confirm_on_console(agent: &Agent, c: compare::Comparison) -> Result<String, String> {
    println!("Code: {} {}", &c.code[..3], &c.code[3..]);
    let same = ask("Does the other screen show the same code? (y/n)").starts_with('y');
    c.finish(&agent.lib, same).map_err(|e| e.message)
}

/// `droidtop-agent pair compare`: offers to pair until a device picks this computer, then compares codes.
fn compare_offer(agent: &Agent) -> Result<String, String> {
    let offered = compare::offer(&agent.lib, "droidtop-agent").map_err(|e| e.message)?;
    println!("{} can be paired: on the handheld or the other computer, pick it from the list. Ctrl+C stops.", offered.offer.name);
    let c = compare::accept(&agent.lib, offered, None).map_err(|e| e.message)?;
    confirm_on_console(agent, c)
}

/// `droidtop-agent pair find`: lists the computers offering to pair and compares codes with the one picked.
fn compare_find(agent: &Agent) -> Result<String, String> {
    let found = compare::computers(&agent.lib, 3000).map_err(|e| e.message)?;
    let (o, at) = match found.as_slice() {
        [] => {
            return Err(
                "No computer is offering to pair on this network. On the other computer open Pythia's Devices page, or run droidtop-agent pair compare."
                    .into(),
            )
        }
        [one] => one.clone(),
        many => {
            for (i, (o, at)) in many.iter().enumerate() {
                println!("{}. {} ({}, {at})", i + 1, o.name, o.program);
            }
            let n: usize = ask("Which one?").parse().map_err(|_| "Nothing was picked.".to_string())?;
            many.get(n.wrapping_sub(1)).cloned().ok_or("Nothing was picked.")?
        }
    };
    let c = compare::pick(&agent.lib, &o, &at, None).map_err(|e| e.message)?;
    confirm_on_console(agent, c)
}
