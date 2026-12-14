//! Reopen the local CLI threads captured during an opted-in account switch.

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use super::konsole_close::{address, ResumeTarget};

struct Ticket {
    created_at: Instant,
    targets: Vec<ResumeTarget>,
}

// A switch can spend several minutes waiting for the old daemon to drain.
const TICKET_LIFETIME: Duration = Duration::from_secs(10 * 60);
static PENDING: Mutex<Option<HashMap<String, Ticket>>> = Mutex::new(None);

pub(super) fn remember(targets: Vec<ResumeTarget>) -> Option<String> {
    if targets.is_empty() {
        return None;
    }
    let mut pending = PENDING.lock().ok()?;
    let tickets = pending.get_or_insert_with(HashMap::new);
    tickets.retain(|_, ticket| ticket.created_at.elapsed() < TICKET_LIFETIME);
    let token = uuid::Uuid::new_v4().to_string();
    tickets.insert(
        token.clone(),
        Ticket {
            created_at: Instant::now(),
            targets,
        },
    );
    Some(token)
}

pub(super) async fn reopen(
    account_id: &str,
    tokens: Vec<String>,
) -> Result<(usize, usize), String> {
    use crate::auth::{get_active_account, get_codex_home, read_current_auth, AUTH_OPERATION_LOCK};

    let _guard = AUTH_OPERATION_LOCK.lock().await;
    let active = get_active_account()
        .map_err(|error| error.to_string())?
        .filter(|account| account.id == account_id)
        .ok_or("The destination account is no longer active.")?;
    let auth = read_current_auth()
        .map_err(|error| error.to_string())?
        .ok_or("Codex credentials could not be verified.")?;
    if !super::super::account::live_auth_matches_account(&active, &auth) {
        return Err("Codex credentials no longer match the destination account.".into());
    }
    let home = get_codex_home().map_err(|error| error.to_string())?;
    let home_env = format!(
        "CODEX_HOME={}",
        home.to_str().ok_or("Invalid Codex home path.")?
    );

    let targets = {
        let mut pending = PENDING
            .lock()
            .map_err(|_| "Could not read the CLI resume captures.")?;
        let tickets = pending.get_or_insert_with(HashMap::new);
        tickets.retain(|_, ticket| ticket.created_at.elapsed() < TICKET_LIFETIME);
        if !tokens.iter().all(|token| tickets.contains_key(token)) {
            return Err("The captured CLI sessions expired or were already opened.".into());
        }
        tokens
            .into_iter()
            .filter_map(|token| tickets.remove(&token))
            .flat_map(|ticket| ticket.targets)
            .collect::<Vec<_>>()
    };

    let mut opened = 0;
    let mut failed = 0;
    let mut seen = HashSet::new();
    for target in targets {
        if !seen.insert(target.id) {
            continue;
        }
        if open_tab(&target, &home_env).await.is_some() {
            opened += 1;
        } else {
            failed += 1;
        }
    }
    Ok((opened, failed))
}

// CommandLine targets a Konsole process, not a particular window. Don't guess
// if the original tab is gone or its process owns more than one window.
fn unambiguous_destination(tree: &str, session: &str) -> bool {
    tree.lines().any(|path| path == session)
        && tree
            .lines()
            .filter(|path| address(path, "/Windows/"))
            .count()
            == 1
}

async fn open_tab(target: &ResumeTarget, home_env: &str) -> Option<()> {
    if !target.cwd.is_dir() || !target.executable.is_file() {
        return None;
    }
    let service = &target.tab.service;
    let tree = busctl(&["--list", "tree", service]).await?;
    if !unambiguous_destination(&tree, &target.tab.path) {
        return None;
    }

    // Pass argv directly to the existing instance. Starting konsole --new-tab
    // can launch another window, and typing into an existing shell is unsafe.
    let cwd = target.cwd.to_str()?;
    let id = target.id.to_string();
    let mut argv = vec![
        "konsole",
        "--new-tab",
        "--hold",
        "--workdir",
        cwd,
        "-e",
        "/usr/bin/env",
        "-u",
        "LD_LIBRARY_PATH",
        "-u",
        "OPENAI_API_KEY",
        "-u",
        "CODEX_API_KEY",
        home_env,
        target.executable.to_str()?,
        "resume",
        &id,
    ];
    if target.no_daemon {
        argv.push("--no-daemon");
    }
    let count = argv.len().to_string();
    let mut args = vec![
        "--",
        "call",
        service.as_str(),
        "/org/kde/konsole",
        "org.kde.KDBusService",
        "CommandLine",
        "assa{sv}",
        &count,
    ];
    args.extend(argv);
    args.extend([cwd, "0"]);
    (busctl(&args).await?.trim() == "i 0").then_some(())
}

async fn busctl(args: &[&str]) -> Option<String> {
    // Bound the entire tree lookup, which can involve many D-Bus calls.
    let child = tokio::process::Command::new("/usr/bin/busctl")
        .env_remove("LD_LIBRARY_PATH")
        .arg("--user")
        .args(args)
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(2), child)
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_targets_the_original_tab_in_a_single_window_instance() {
        let tree = "/Sessions/12\n/Sessions/2\n/Windows/1\n";
        assert!(unambiguous_destination(tree, "/Sessions/2"));
        assert!(!unambiguous_destination(tree, "/Sessions/1"));
        assert!(!unambiguous_destination(
            &format!("{tree}/Windows/2\n"),
            "/Sessions/2"
        ));
        assert!(!unambiguous_destination("/Sessions/2\n", "/Sessions/2"));
    }
}
