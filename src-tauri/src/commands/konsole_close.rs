//! Disconnect interactive Codex clients through their Konsole tabs.

use std::{fs, path::PathBuf, process::Command};

use uuid::Uuid;

pub(super) struct Tab {
    pub service: String,
    pub path: String,
}

pub(super) struct ResumeCapture {
    cwd: PathBuf,
    executable: PathBuf,
    no_daemon: bool,
    previous_ids: Vec<Uuid>,
}

pub(super) struct ResumeTarget {
    pub tab: Tab,
    pub id: Uuid,
    pub cwd: PathBuf,
    pub executable: PathBuf,
    pub no_daemon: bool,
}

impl Tab {
    pub fn from_pid(pid: u32) -> Result<Self, String> {
        let environment = fs::read(format!("/proc/{pid}/environ"))
            .map_err(|_| "Could not read the CLI's terminal address.")?;
        let service =
            env_value(&environment, b"KONSOLE_DBUS_SERVICE=").filter(|value| address(value, ":1."));
        let path = env_value(&environment, b"KONSOLE_DBUS_SESSION=")
            .filter(|value| address(value, "/Sessions/"));
        let (Some(service), Some(path)) = (service, path) else {
            return Err("No directly addressable Konsole tab.".into());
        };
        Ok(Self {
            service: service.to_owned(),
            path: path.to_owned(),
        })
    }

    pub fn disconnect(&self, pid: u32) -> Result<(), String> {
        if self.call("copyingSessions", &[], false)? != "ai 0" {
            return Err("Konsole is broadcasting input.".into());
        }
        if self.call("foregroundProcessId", &[], false)? != format!("i {pid}") {
            return Err("Codex is not in the foreground of its Konsole tab.".into());
        }
        self.call("sendText", &["s", "\u{4}"], false)?;
        Ok(())
    }

    pub fn capture(&self, pid: u32) -> Option<ResumeCapture> {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let cwd = fs::read_link(proc.join("cwd")).ok()?;
        let executable = fs::read_link(proc.join("exe")).ok()?;
        if executable.file_name()? != "codex" || !executable.is_file() || !cwd.is_dir() {
            return None;
        }

        let args = fs::read(proc.join("cmdline")).ok()?;
        let args = args.split(|&byte| byte == 0).skip(1);
        if args
            .clone()
            .any(|arg| arg == b"--remote" || arg.starts_with(b"--remote="))
        {
            return None;
        }
        let no_daemon = args.clone().any(|arg| arg == b"--no-daemon");
        let env = fs::read(proc.join("environ")).ok()?;
        let original_home = env_value(&env, b"CODEX_HOME=")
            .map(PathBuf::from)
            .or_else(|| env_value(&env, b"HOME=").map(|home| PathBuf::from(home).join(".codex")))?;
        let switcher_home = crate::auth::get_codex_home().ok()?;
        if cwd.join(original_home).canonicalize().ok()? != switcher_home.canonicalize().ok()? {
            return None;
        }

        Some(ResumeCapture {
            cwd: codex_working_directory(cwd, args)?,
            executable,
            no_daemon,
            previous_ids: resume_ids(self.displayed_text()?.lines().map(str::trim)),
        })
    }

    pub fn capture_after_close(self, capture: ResumeCapture) -> Option<ResumeTarget> {
        let id = fresh_resume_id(&capture.previous_ids, &self.displayed_text()?)?;
        Some(ResumeTarget {
            tab: self,
            id,
            cwd: capture.cwd,
            executable: capture.executable,
            no_daemon: capture.no_daemon,
        })
    }

    fn displayed_text(&self) -> Option<String> {
        let output = self
            .call("getAllDisplayedText", &["b", "true"], true)
            .ok()?;
        let payload = serde_json::from_str::<serde_json::Value>(&output).ok()?;
        Some(payload.get("data")?.get(0)?.as_str()?.to_owned())
    }

    fn call(&self, method: &str, arguments: &[&str], json: bool) -> Result<String, String> {
        let mut busctl = Command::new("/usr/bin/busctl");
        busctl
            .env_remove("LD_LIBRARY_PATH")
            .args(["--user", "--timeout=2s"]);
        if json {
            busctl.arg("--json=short");
        }
        let output = busctl
            .args([
                "call",
                &self.service,
                &self.path,
                "org.kde.konsole.Session",
                method,
            ])
            .args(arguments)
            .output()
            .map_err(|error| format!("Could not contact Konsole: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "Konsole {method} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

fn codex_working_directory<'a>(
    cwd: PathBuf,
    mut args: impl Iterator<Item = &'a [u8]>,
) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut directory = None;
    while let Some(arg) = args.next() {
        let value = match arg {
            b"--" => break,
            b"--cd" | b"-C" => Some(args.next()?),
            _ => arg
                .strip_prefix(b"--cd=")
                .or_else(|| arg.strip_prefix(b"-C=")),
        };
        if let Some(value) = value {
            directory = Some(cwd.join(std::ffi::OsStr::from_bytes(value)));
        }
    }
    directory.unwrap_or(cwd).canonicalize().ok()
}

fn env_value<'a>(environment: &'a [u8], key: &[u8]) -> Option<&'a str> {
    environment
        .split(|&byte| byte == 0)
        .find_map(|entry| entry.strip_prefix(key))
        .and_then(|value| std::str::from_utf8(value).ok())
}

fn resume_ids<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<Uuid> {
    let mut ids = Vec::new();
    let mut reconnect = false;
    for line in lines {
        let candidate = if reconnect {
            line.strip_prefix("codex resume ")
        } else {
            line.strip_prefix("To continue this session, run codex resume ")
                .or_else(|| line.strip_prefix("Session ID: "))
        };
        reconnect = matches!(
            line,
            "To reconnect, run:" | "To continue this session, run:"
        );
        if let Some(id) = candidate
            .filter(|id| id.len() == 36)
            .and_then(|id| Uuid::parse_str(id).ok())
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn fresh_resume_id(previous_ids: &[Uuid], text: &str) -> Option<Uuid> {
    // Konsole restores shell history when Codex exits its alternate screen.
    // Only the final exit block belongs to this disconnect. A partial block
    // must not fall back to a valid command from an older session.
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    let start = lines
        .iter()
        .rposition(|line| {
            line.starts_with("Disconnected from this task.")
                || *line == "Disconnected. No turn is running."
                || line.starts_with("To continue this session, run")
                || line.starts_with("Session ID: ")
        })
        .unwrap_or(0);
    let mut fresh = resume_ids(lines[start..].iter().copied())
        .into_iter()
        .filter(|id| !previous_ids.contains(id));
    let id = fresh.next()?;
    fresh.next().is_none().then_some(id)
}

pub(super) fn terminal_label(pid: u32) -> String {
    fs::read_link(format!("/proc/{pid}/fd/0"))
        .ok()
        .filter(|path| path.starts_with("/dev/pts/"))
        .map_or_else(
            || format!("PID {pid}"),
            |path| format!("{} (PID {pid})", path.display()),
        )
}

pub(super) fn address(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_process_with_no_konsole_address_open_for_manual_close() {
        let mut process = Command::new("sleep")
            .arg("30")
            .env_remove("KONSOLE_DBUS_SERVICE")
            .env_remove("KONSOLE_DBUS_SESSION")
            .spawn()
            .expect("start an isolated process");
        let result = Tab::from_pid(process.id());
        let still_running = process.try_wait().expect("check process status").is_none();
        if still_running {
            process.kill().expect("stop test process");
            process.wait().expect("reap test process");
        }
        assert!(matches!(result, Err(error) if error == "No directly addressable Konsole tab."));
        assert!(still_running);
    }

    #[test]
    fn restored_shell_history_does_not_hide_the_latest_codex_exit() {
        let old = Uuid::from_u128(1);
        let current = Uuid::from_u128(2);
        let history = format!(
            "Disconnected. No turn is running.\nTo reconnect, run:\n  codex resume {old}\n$ codex"
        );
        let exit = format!(
            "{history}\nDisconnected from this task. Any running work continues.\n\
             To reconnect, run:\n  codex resume {current}\n$ "
        );
        assert_eq!(fresh_resume_id(&[], &exit), Some(current));
        assert_eq!(fresh_resume_id(&[current], &exit), None);

        let standalone = format!(
            "{history}\nTo continue this session, run:\n  codex resume {current}\n\
             Or run codex resume --all and select test."
        );
        assert_eq!(fresh_resume_id(&[], &standalone), Some(current));
        let malformed = format!(
            "{history}\nDisconnected. No turn is running.\nTo reconnect, run:\n  codex resume bad-id"
        );
        assert_eq!(fresh_resume_id(&[], &malformed), None);
    }

    #[test]
    fn resumes_only_one_fresh_id_from_the_closed_tab() {
        let old = Uuid::from_u128(1);
        let fresh = Uuid::from_u128(2);
        let stale_output = format!("To reconnect, run:\n  codex resume {old}");
        let after = format!("{stale_output}\nTo reconnect, run:\n  codex resume {fresh}\n");
        assert_eq!(fresh_resume_id(&[old], &after), Some(fresh));
        let standalone = format!("To continue this session, run:\n  codex resume {fresh}\nOr run codex resume and select an existing session.");
        assert_eq!(fresh_resume_id(&[old], &standalone), Some(fresh));
        assert_eq!(fresh_resume_id(&[old], &stale_output), None);
        assert_eq!(fresh_resume_id(&[], &after), None);
        assert_eq!(fresh_resume_id(&[], &format!("codex resume {fresh}")), None);
        assert_eq!(
            fresh_resume_id(&[], &format!("Session ID: {fresh}")),
            Some(fresh)
        );
    }
}
