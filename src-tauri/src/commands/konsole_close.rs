//! Disconnect interactive Codex clients through their Konsole tabs.

use std::{fs, process::Command};

pub(super) fn disconnect(pid: u32) -> Result<(), String> {
    send_ctrl_d(pid).map_err(|error| format!("{}: {error}", terminal_label(pid)))
}

fn send_ctrl_d(pid: u32) -> Result<(), String> {
    let environment = fs::read(format!("/proc/{pid}/environ"))
        .map_err(|_| "Could not read the CLI's terminal address.")?;
    let value = |key: &[u8]| {
        environment
            .split(|&byte| byte == 0)
            .find_map(|entry| entry.strip_prefix(key))
            .and_then(|value| std::str::from_utf8(value).ok())
    };
    let service = value(b"KONSOLE_DBUS_SERVICE=").filter(|value| address(value, ":1."));
    let tab = value(b"KONSOLE_DBUS_SESSION=").filter(|value| address(value, "/Sessions/"));
    let (Some(service), Some(tab)) = (service, tab) else {
        return Err("No directly addressable Konsole tab.".into());
    };

    let call = |method: &str, arguments: &[&str]| {
        let output = Command::new("/usr/bin/busctl")
            .env_remove("LD_LIBRARY_PATH")
            .args([
                "--user",
                "--timeout=2s",
                "call",
                service,
                tab,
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
    };

    if call("copyingSessions", &[])? != "ai 0" {
        return Err("Konsole is broadcasting input.".into());
    }
    if call("foregroundProcessId", &[])? != format!("i {pid}") {
        return Err("Codex is not in the foreground of its Konsole tab.".into());
    }
    call("sendText", &["s", "\u{4}"])?;
    Ok(())
}

pub(super) fn still_open(pid: u32) -> String {
    format!("{}: Codex stayed open after Ctrl+D.", terminal_label(pid))
}

fn terminal_label(pid: u32) -> String {
    fs::read_link(format!("/proc/{pid}/fd/0"))
        .ok()
        .filter(|path| path.starts_with("/dev/pts/"))
        .map_or_else(
            || format!("PID {pid}"),
            |path| format!("{} (PID {pid})", path.display()),
        )
}

fn address(value: &str, prefix: &str) -> bool {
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
        let pid = process.id();
        let result = disconnect(pid);
        let still_running = process.try_wait().expect("check process status").is_none();
        if still_running {
            process.kill().expect("stop test process");
            process.wait().expect("reap test process");
        }

        let error = result.expect_err("an unaddressable process needs a manual close");
        assert!(error.contains(&format!("PID {pid}")));
        assert!(error.contains("No directly addressable Konsole tab."));
        assert!(still_running);
    }
}
