//! Reopen the local CLI threads captured during an opted-in account switch.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    process::Stdio,
    sync::Mutex,
    time::{Duration, Instant},
};

use super::konsole_close::ResumeTarget;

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
    let mut home_env = OsString::from("CODEX_HOME=");
    home_env.push(get_codex_home().map_err(|error| error.to_string())?);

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
        if !target.cwd.is_dir() {
            failed += 1;
            continue;
        }
        let mut command = tokio::process::Command::new("/usr/bin/konsole");
        command
            .env_remove("LD_LIBRARY_PATH")
            .args(["--new-tab", "--hold", "--workdir"])
            .arg(target.cwd)
            .args([
                "-e",
                "/usr/bin/env",
                "-u",
                "LD_LIBRARY_PATH",
                "-u",
                "OPENAI_API_KEY",
                "-u",
                "CODEX_API_KEY",
            ])
            .arg(&home_env)
            .arg(target.executable)
            .arg("resume")
            .arg(target.id.to_string());
        if target.no_daemon {
            command.arg("--no-daemon");
        }
        match command.stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(mut child) => {
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                opened += 1;
            }
            Err(_) => failed += 1,
        }
    }
    Ok((opened, failed))
}
