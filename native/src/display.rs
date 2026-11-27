use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use nix::sys::signal::{self, Signal};
use nix::unistd::Pid;
use serde_json::{Value, json};
use zbus::object_server::SignalEmitter;

use crate::launcher::{
    now_epoch_secs, prepare_command, resolve_host_dbus_address,
};
use crate::paths::{
    ensure_storage_dirs, find_in_path, get_version, keyrings_dir, labwc_cfg_dir, logs_dir,
    project_root, resolve_utf8_lang, runtime_dir, state_file, storage_dir,
};
use crate::wm::list_windows;

const LABWC_RC_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<labwc_config>
  <core>
    <decoration>server</decoration>
    <gap>0</gap>
    <adaptiveSync>no</adaptiveSync>
    <allowTearing>no</allowTearing>
  </core>
  <placement>
    <policy>center</policy>
  </placement>
  <theme>
    <cornerRadius>8</cornerRadius>
    <keepBorder>yes</keepBorder>
    <maximizedDecoration>none</maximizedDecoration>
    <dropShadows>no</dropShadows>
    <titlebar>
      <layout>icon:iconify,max,close</layout>
      <showTitle>yes</showTitle>
    </titlebar>
    <font place="ActiveWindow"><name>sans</name><size>10</size><weight>bold</weight></font>
    <font place="InactiveWindow"><name>sans</name><size>10</size><weight>normal</weight></font>
  </theme>
  <keyboard>
    <default />
  </keyboard>
  <mouse>
    <default />
  </mouse>
  <windowRules>
    <windowRule title="amice Shell">
      <skipTaskbar>yes</skipTaskbar>
      <skipWindowSwitcher>yes</skipWindowSwitcher>
      <fixedPosition>yes</fixedPosition>
      <action name="Maximize" />
      <action name="ToggleAlwaysOnBottom" />
    </windowRule>
  </windowRules>
</labwc_config>
"#;

const LABWC_THEMERC: &str = r#"border.width: 1
window.titlebar.padding.width: 6
window.titlebar.padding.height: 2
window.active.border.color: #89b4fa
window.inactive.border.color: #313244
window.active.title.bg: Solid
window.active.title.bg.color: #1e1e2e
window.inactive.title.bg: Solid
window.inactive.title.bg.color: #181825
window.active.label.text.color: #cdd6f4
window.inactive.label.text.color: #a6adc8
window.label.text.justify: left
window.button.width: 26
window.button.height: 26
window.button.spacing: 4
window.active.button.unpressed.image.color: #cdd6f4
window.inactive.button.unpressed.image.color: #6c7086
"#;

pub fn is_pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    signal::kill(Pid::from_raw(pid), None).is_ok()
}

fn terminate_pid(pid: Option<i32>) {
    if let Some(p) = pid {
        if is_pid_alive(p) {
            let _ = signal::kill(Pid::from_raw(p), Signal::SIGTERM);
        }
    }
}

fn terminate_pg(pid: Option<i32>) {
    if let Some(p) = pid {
        if is_pid_alive(p) {
            let pgid = Pid::from_raw(-p);
            let _ = signal::kill(pgid, Signal::SIGTERM);
            std::thread::sleep(Duration::from_millis(250));
            if is_pid_alive(p) {
                let _ = signal::kill(pgid, Signal::SIGKILL);
            }
        }
    }
}

fn host_wayland() -> String {
    std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "wayland-0".to_string())
}

fn existing_wayland_sockets() -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(entries) = fs::read_dir(runtime_dir()) else {
        return set;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("wayland-") && !name.ends_with(".lock") {
            set.insert(name);
        }
    }
    set
}

fn cleanup_nested_sockets() {
    let Ok(entries) = fs::read_dir(runtime_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(rest) = name.strip_prefix("wayland-") {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit() && c != '0') {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn ensure_labwc_config() -> Result<PathBuf, String> {
    let dir = labwc_cfg_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed creating labwc config dir: {e}"))?;
    fs::write(dir.join("rc.xml"), LABWC_RC_XML).map_err(|e| format!("rc.xml write failed: {e}"))?;
    fs::write(dir.join("themerc-override"), LABWC_THEMERC)
        .map_err(|e| format!("themerc write failed: {e}"))?;
    Ok(dir)
}

fn desk_binary_path() -> Option<PathBuf> {
    let local = project_root().join("bin").join("amice-desk");
    if local.is_file() {
        return Some(local);
    }
    find_in_path("amice-desk")
}

fn select_compositor(requested: Option<&str>) -> &'static str {
    let pref = requested
        .map(|s| s.trim().to_lowercase())
        .or_else(|| {
            std::env::var("AMICE_COMPOSITOR")
                .ok()
                .map(|s| s.trim().to_lowercase())
        })
        .unwrap_or_default();
    if pref == "cage" {
        return "cage";
    }
    if pref == "labwc" {
        return if find_in_path("labwc").is_some() { "labwc" } else { "cage" };
    }
    if matches!(pref.as_str(), "amice-desk" | "desk" | "amice") && desk_binary_path().is_some() {
        return "amice-desk";
    }
    if desk_binary_path().is_some() {
        return "amice-desk";
    }
    if find_in_path("labwc").is_some() {
        "labwc"
    } else {
        "cage"
    }
}

fn start_display_bus() -> Result<(String, i32), String> {
    let mut cmd = Command::new("dbus-daemon");
    cmd.args(["--session", "--fork", "--print-address=1", "--print-pid=1"]);
    cmd.env("LANG", resolve_utf8_lang());
    cmd.env_remove("DISPLAY");
    cmd.env_remove("WAYLAND_DISPLAY");
    cmd.stdin(Stdio::null());
    let out = cmd
        .output()
        .map_err(|e| format!("Failed spawning dbus-daemon: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = stdout.split_whitespace().collect();
    if !out.status.success() || parts.len() < 2 {
        return Err(format!(
            "Failed to start private display D-Bus session: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let pid: i32 = parts[1]
        .parse()
        .map_err(|_| "Invalid dbus-daemon PID".to_string())?;
    Ok((parts[0].to_string(), pid))
}

fn start_keyring(bus_address: &str) -> Result<Value, String> {
    let kdir = keyrings_dir();
    fs::create_dir_all(&kdir).map_err(|e| format!("keyrings dir failed: {e}"))?;
    let _ = fs::set_permissions(&kdir, fs::Permissions::from_mode(0o700));
    let xdg_data_home = kdir.parent().unwrap_or(&kdir);
    let ctrl_dir = kdir.join("control");

    let mut child = unsafe {
        Command::new("gnome-keyring-daemon")
            .args([
                "--foreground",
                "--components=secrets",
                &format!("--control-directory={}", ctrl_dir.display()),
            ])
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .env("XDG_DATA_HOME", xdg_data_home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .pre_exec(|| {
                nix::unistd::setsid().map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;
                Ok(())
            })
            .spawn()
            .map_err(|e| format!("gnome-keyring-daemon spawn failed: {e}"))?
    };

    std::thread::sleep(Duration::from_millis(300));
    if let Ok(Some(st)) = child.try_wait() {
        return Err(format!("gnome-keyring-daemon exited with {st}"));
    }

    Ok(json!({
        "pid": child.id(),
        "dir": kdir.to_string_lossy().to_string(),
        "bus": bus_address,
    }))
}

fn start_notifier(bus_address: &str, log_path: &Path) -> Result<Value, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let mut child = unsafe {
        Command::new(exe)
            .args([
                "notify",
                bus_address,
                &log_path.to_string_lossy(),
            ])
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .pre_exec(|| {
                nix::unistd::setsid().map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;
                Ok(())
            })
            .spawn()
            .map_err(|e| format!("amice notify spawn failed: {e}"))?
    };

    std::thread::sleep(Duration::from_millis(250));
    if let Ok(Some(st)) = child.try_wait() {
        return Err(format!("amice notify exited with {st}"));
    }

    Ok(json!({
        "pid": child.id(),
        "log": log_path.to_string_lossy().to_string(),
        "bus": bus_address,
    }))
}

fn start_display_a11y(bus_address: &str) -> Value {
    let a11y_bin = find_in_path("at-spi-bus-launcher")
        .unwrap_or_else(|| PathBuf::from("/usr/libexec/at-spi-bus-launcher"));
    if !a11y_bin.exists() {
        return json!({"pid": Value::Null, "address": Value::Null});
    }

    let Ok(child) = (unsafe {
        Command::new(&a11y_bin)
            .arg("--launch-immediately")
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .pre_exec(|| {
                nix::unistd::setsid().map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;
                Ok(())
            })
            .spawn()
    }) else {
        return json!({"pid": Value::Null, "address": Value::Null});
    };

    let mut real_bus: Option<String> = None;
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(out) = Command::new("dbus-send")
            .args([
                "--session",
                "--dest=org.a11y.Bus",
                "--type=method_call",
                "--print-reply",
                "/org/a11y/bus",
                "org.a11y.Bus.GetAddress",
            ])
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .stdin(Stdio::null())
            .output()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(start) = stdout.find("string \"") {
                let tail = &stdout[start + 8..];
                if let Some(end) = tail.find('"') {
                    real_bus = Some(tail[..end].to_string());
                    break;
                }
            }
        }
    }

    json!({
        "pid": child.id(),
        "address": real_bus,
    })
}

fn update_bus_activation_env(bus_address: &str, wayland_socket: &str, a11y_address: Option<&str>) {
    let Some(updater) = find_in_path("dbus-update-activation-environment") else {
        return;
    };
    let mut updates = vec![
        format!("WAYLAND_DISPLAY={wayland_socket}"),
        format!("LANG={}", resolve_utf8_lang()),
        "XDG_SESSION_TYPE=wayland".to_string(),
        "GDK_BACKEND=wayland".to_string(),
        "QT_QPA_PLATFORM=wayland".to_string(),
        format!("XDG_DATA_HOME={}", storage_dir().join("data").display()),
        "ACCESSIBILITY_ENABLED=1".to_string(),
        "GNOME_ACCESSIBILITY=1".to_string(),
        "QT_ACCESSIBILITY=1".to_string(),
        "QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1".to_string(),
        "NO_AT_BRIDGE=0".to_string(),
    ];
    if let Some(addr) = a11y_address {
        updates.push(format!("AT_SPI_BUS_ADDRESS={addr}"));
    }
    let _ = Command::new(updater)
        .args(&updates)
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
}

pub fn parse_command(command: &str) -> Vec<String> {
    let stripped = command.trim();
    if stripped.is_empty() || matches!(stripped, "shell" | "amice" | "default" | "desktop") {
        let py = find_in_path("python3")
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "python3".to_string());
        return vec![py, "-m".to_string(), "window.shell".to_string()];
    }
    shell_split(stripped)
}

fn shell_split(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    for ch in s.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty()
                || a.chars().any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\' | '$'))
            {
                format!("'{}'", a.replace('\'', "'\"'\"'"))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn status() -> Value {
    ensure_storage_dirs();
    let sf = state_file();
    let Ok(raw) = fs::read_to_string(&sf) else {
        return json!({"ok": true, "running": false});
    };
    let Ok(Value::Object(mut data)) = serde_json::from_str::<Value>(&raw) else {
        return json!({"ok": true, "running": false});
    };
    let pid = data.get("pid").and_then(Value::as_i64).unwrap_or(0) as i32;
    if is_pid_alive(pid) {
        data.insert("ok".to_string(), json!(true));
        data.insert("running".to_string(), json!(true));
        return Value::Object(data);
    }
    json!({"ok": true, "running": false})
}

pub fn display_status_with_windows() -> Value {
    let mut st = status();
    if let Some(obj) = st.as_object_mut() {
        obj.insert("version".to_string(), json!(get_version()));
        if obj.get("running").and_then(Value::as_bool) == Some(true) {
            let sock = obj
                .get("socket")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let win_snap = list_windows(sock.as_deref(), false);
            obj.insert(
                "windows".to_string(),
                json!({
                    "multiwindow_supported": win_snap.get("multiwindow_supported").and_then(Value::as_bool).unwrap_or(false),
                    "count": win_snap.get("count").and_then(Value::as_u64).unwrap_or(0),
                    "minimized_count": win_snap.get("minimized_count").and_then(Value::as_u64).unwrap_or(0),
                    "maximized_count": win_snap.get("maximized_count").and_then(Value::as_u64).unwrap_or(0),
                    "active_window": win_snap.get("active_window").cloned().unwrap_or(Value::Null),
                    "list": win_snap.get("windows").cloned().unwrap_or_else(|| json!([])),
                }),
            );
        }
    }
    st
}

pub fn register_launched_app(argv: &[String], meta: &Value) {
    let sf = state_file();
    let Ok(raw) = fs::read_to_string(&sf) else {
        return;
    };
    let Ok(mut data) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let pid = data.get("pid").and_then(Value::as_i64).unwrap_or(0) as i32;
    if !is_pid_alive(pid) {
        return;
    }
    if let Some(obj) = data.as_object_mut() {
        let mut apps = obj
            .get("apps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        apps.push(json!(argv));
        let mut metas = obj
            .get("meta")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        metas.push(meta.clone());
        obj.insert("apps".to_string(), Value::Array(apps));
        obj.insert("meta".to_string(), Value::Array(metas));
        if let Ok(text) = serde_json::to_string_pretty(&data) {
            let _ = fs::write(&sf, text);
        }
    }
}

pub fn start(command: Option<Vec<String>>, session_id: Option<&str>, compositor: Option<&str>) -> Value {
    ensure_storage_dirs();
    let cur = status();
    if cur.get("running").and_then(Value::as_bool) == Some(true) {
        return json!({
            "ok": true,
            "already_running": true,
            "state": cur,
        });
    }

    cleanup_nested_sockets();

    let is_builtin_shell = command.as_ref().is_none_or(|c| {
        c.is_empty()
            || (c.len() == 1 && matches!(c[0].as_str(), "shell" | "amice" | "default" | "desktop"))
            || (c.len() == 3 && c[1] == "-m" && c[2] == "window.shell")
    });
    let default_cmd = match command {
        Some(c) if !c.is_empty() && !(c.len() == 1 && c[0] == "shell") => c,
        _ => parse_command(""),
    };

    let existing_socks = existing_wayland_sockets();
    let (bus_addr, bus_pid) = match start_display_bus() {
        Ok(b) => b,
        Err(e) => return json!({"ok": false, "error": e}),
    };

    let keyring_info = match start_keyring(&bus_addr) {
        Ok(k) => k,
        Err(e) => {
            terminate_pid(Some(bus_pid));
            return json!({"ok": false, "error": e});
        }
    };
    let keyring_pid = keyring_info.get("pid").and_then(Value::as_i64).map(|p| p as i32);

    let notify_info = match start_notifier(&bus_addr, &logs_dir().join("notifications.jsonl")) {
        Ok(n) => n,
        Err(e) => {
            terminate_pg(keyring_pid);
            terminate_pid(Some(bus_pid));
            return json!({"ok": false, "error": e});
        }
    };
    let notify_pid = notify_info.get("pid").and_then(Value::as_i64).map(|p| p as i32);

    let a11y_info = start_display_a11y(&bus_addr);
    let a11y_pid = a11y_info.get("pid").and_then(Value::as_i64).map(|p| p as i32);
    let a11y_addr = a11y_info.get("address").and_then(Value::as_str);

    let host_bus = resolve_host_dbus_address(None);
    let prepared = match prepare_command(
        &default_cmd,
        None,
        session_id,
        Some(&host_bus),
        Some(&bus_addr),
        a11y_addr,
    ) {
        Ok(p) => p,
        Err(e) => {
            terminate_pid(a11y_pid);
            terminate_pg(notify_pid);
            terminate_pg(keyring_pid);
            terminate_pid(Some(bus_pid));
            return json!({"ok": false, "error": e});
        }
    };

    let hw = host_wayland();
    let comp_name = select_compositor(compositor);
    let mut comp_env: HashMap<String, String> = std::env::vars().collect();
    comp_env.extend(prepared.env.clone());
    comp_env.insert("WAYLAND_DISPLAY".to_string(), hw.clone());
    comp_env.insert("AMICE_HOST_DBUS_ADDRESS".to_string(), host_bus);
    comp_env.insert("AMICE_PRIVATE_DBUS_ADDRESS".to_string(), bus_addr.clone());
    if let Some(aa) = a11y_addr {
        comp_env.insert("AMICE_PRIVATE_A11Y_ADDRESS".to_string(), aa.to_string());
    }
    comp_env.remove("DISPLAY");

    let (comp_cmd, log_path) = if comp_name == "amice-desk" {
        let bin = desk_binary_path()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "amice-desk".to_string());
        comp_env.insert(
            "AMICE_ROOT".to_string(),
            project_root().to_string_lossy().to_string(),
        );
        let mut c = vec![bin];
        if !is_builtin_shell {
            c.push("-s".to_string());
            c.push(shell_join(&prepared.argv));
        }
        (c, logs_dir().join("amice-desk.out"))
    } else if comp_name == "labwc" {
        let cfg_dir = match ensure_labwc_config() {
            Ok(c) => c,
            Err(e) => {
                terminate_pid(a11y_pid);
                terminate_pg(notify_pid);
                terminate_pg(keyring_pid);
                terminate_pid(Some(bus_pid));
                return json!({"ok": false, "error": e});
            }
        };
        (
            vec![
                "labwc".to_string(),
                "-C".to_string(),
                cfg_dir.to_string_lossy().to_string(),
                "-s".to_string(),
                shell_join(&prepared.argv),
            ],
            logs_dir().join("labwc.out"),
        )
    } else {
        let mut c = vec!["cage".to_string(), "--".to_string()];
        c.extend(prepared.argv.clone());
        (c, logs_dir().join("cage.out"))
    };

    let log_out = match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(f) => f,
        Err(e) => return json!({"ok": false, "error": format!("log open failed: {e}")}),
    };
    let log_err = log_out.try_clone().unwrap_or_else(|_| {
        OpenOptions::new().create(true).append(true).open(&log_path).unwrap()
    });

    let mut child: Child = match unsafe {
        Command::new(&comp_cmd[0])
            .args(&comp_cmd[1..])
            .current_dir(project_root())
            .env_clear()
            .envs(&comp_env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .pre_exec(|| {
                nix::unistd::setsid().map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;
                Ok(())
            })
            .spawn()
    } {
        Ok(c) => c,
        Err(e) => {
            terminate_pid(a11y_pid);
            terminate_pg(notify_pid);
            terminate_pg(keyring_pid);
            terminate_pid(Some(bus_pid));
            return json!({"ok": false, "error": format!("{comp_name} spawn failed: {e}")});
        }
    };

    let mut assigned_socket: Option<String> = None;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(Some(st)) = child.try_wait() {
            terminate_pg(notify_pid);
            terminate_pg(keyring_pid);
            terminate_pid(a11y_pid);
            terminate_pid(Some(bus_pid));
            return json!({"ok": false, "error": format!("{comp_name} exited immediately with {st}")});
        }
        let now_socks = existing_wayland_sockets();
        let mut candidates: Vec<String> = now_socks
            .difference(&existing_socks)
            .filter(|s| s.as_str() != hw)
            .cloned()
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            assigned_socket = Some(first);
            break;
        }
    }

    let Some(sock) = assigned_socket else {
        let _ = child.kill();
        terminate_pg(notify_pid);
        terminate_pg(keyring_pid);
        terminate_pid(a11y_pid);
        terminate_pid(Some(bus_pid));
        return json!({"ok": false, "error": format!("Could not detect active Wayland socket for {comp_name}")});
    };

    update_bus_activation_env(&bus_addr, &sock, a11y_addr);

    let comp_pid = child.id();
    let state = json!({
        "pid": comp_pid,
        "compositor": comp_name,
        "socket": sock,
        "bus": { "address": bus_addr, "pid": bus_pid },
        "a11y": a11y_info,
        "keyring": keyring_info,
        "notifier": notify_info,
        "apps": [prepared.argv],
        "meta": [prepared.meta],
        "session_id": prepared.meta.get("session_id").and_then(Value::as_str).unwrap_or("default"),
        "profile_dir": prepared.meta.get("profile_dir").cloned().unwrap_or(Value::Null),
        "started_at": now_epoch_secs(),
    });
    if let Ok(txt) = serde_json::to_string_pretty(&state) {
        let _ = fs::write(state_file(), txt);
        crate::wayland::reset_pointer_pos();
        crate::hud::reset();
    }

    json!({
        "ok": true,
        "pid": comp_pid,
        "compositor": comp_name,
        "socket": state["socket"],
        "app": prepared.meta["app"],
        "session_id": prepared.meta["session_id"],
        "profile_dir": prepared.meta["profile_dir"],
        "keyring_dir": keyrings_dir().to_string_lossy().to_string(),
        "debug_port": prepared.meta["debug_port"],
        "debug_protocol": prepared.meta["debug_protocol"],
    })
}

pub fn launch_app(command: &str) -> Value {
    let cmd = parse_command(command);
    let st = status();
    if st.get("running").and_then(Value::as_bool) != Some(true) {
        return start(Some(cmd), None, None);
    }

    let socket = st.get("socket").and_then(Value::as_str).unwrap_or("wayland-1");
    let host_bus = resolve_host_dbus_address(None);
    let private_bus = st.get("bus").and_then(|b| b.get("address")).and_then(Value::as_str);
    let private_a11y = st.get("a11y").and_then(|a| a.get("address")).and_then(Value::as_str);

    let prepared = match prepare_command(
        &cmd,
        Some(socket),
        None,
        Some(&host_bus),
        private_bus,
        private_a11y,
    ) {
        Ok(p) => p,
        Err(e) => return json!({"ok": false, "error": e}),
    };

    let mut proc_env: HashMap<String, String> = std::env::vars().collect();
    proc_env.extend(prepared.env.clone());
    proc_env.insert("AMICE_HOST_DBUS_ADDRESS".to_string(), host_bus);
    if let Some(pb) = private_bus {
        proc_env.insert("AMICE_PRIVATE_DBUS_ADDRESS".to_string(), pb.to_string());
    }
    if let Some(pa) = private_a11y {
        proc_env.insert("AMICE_PRIVATE_A11Y_ADDRESS".to_string(), pa.to_string());
    }
    proc_env.remove("DISPLAY");

    let _ = fs::create_dir_all(logs_dir());
    let log_file = logs_dir().join("apps.out");
    let Ok(out_f) = OpenOptions::new().create(true).append(true).open(&log_file) else {
        return json!({"ok": false, "error": "Failed opening storage/logs/apps.out"});
    };
    let err_f = out_f.try_clone().unwrap_or_else(|_| {
        OpenOptions::new().create(true).append(true).open(&log_file).unwrap()
    });

    let child = unsafe {
        Command::new(&prepared.argv[0])
            .args(&prepared.argv[1..])
            .env_clear()
            .envs(&proc_env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_f))
            .stderr(Stdio::from(err_f))
            .pre_exec(|| {
                nix::unistd::setsid().map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;
                Ok(())
            })
            .spawn()
    };

    let child = match child {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": format!("Failed launching {}: {e}", prepared.argv[0])}),
    };

    register_launched_app(&prepared.argv, &prepared.meta);
    json!({
        "ok": true,
        "pid": child.id(),
        "app": prepared.meta["app"],
        "profile_dir": prepared.meta["profile_dir"],
        "socket": socket,
        "debug_port": prepared.meta["debug_port"],
        "debug_protocol": prepared.meta["debug_protocol"],
    })
}

pub fn stop() -> Value {
    ensure_storage_dirs();
    let sf = state_file();
    if !sf.exists() {
        return json!({"ok": true, "was_running": false});
    }

    if let Ok(raw) = fs::read_to_string(&sf) {
        if let Ok(data) = serde_json::from_str::<Value>(&raw) {
            let comp_pid = data.get("pid").and_then(Value::as_i64).map(|v| v as i32);
            let bus_pid = data.get("bus").and_then(|b| b.get("pid")).and_then(Value::as_i64).map(|v| v as i32);
            let a11y_pid = data.get("a11y").and_then(|a| a.get("pid")).and_then(Value::as_i64).map(|v| v as i32);
            let keyring_pid = data.get("keyring").and_then(|k| k.get("pid")).and_then(Value::as_i64).map(|v| v as i32);
            let notifier_pid = data.get("notifier").and_then(|n| n.get("pid")).and_then(Value::as_i64).map(|v| v as i32);

            terminate_pg(comp_pid);
            terminate_pid(a11y_pid);
            terminate_pg(notifier_pid);
            terminate_pg(keyring_pid);
            terminate_pid(bus_pid);
        }
    }

    cleanup_nested_sockets();
    let _ = fs::remove_file(&sf);
    json!({"ok": true, "stopped": true})
}

// =========================================================================
// Native D-Bus Notification Daemon (`amice notify <bus_address> [log_path]`)
// =========================================================================

struct NotificationService {
    next_id: AtomicU32,
    log_path: Option<PathBuf>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl NotificationService {
    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "amice-notify".to_string(),
            "amice".to_string(),
            "1.0".to_string(),
            "1.2".to_string(),
        )
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".to_string(),
            "body".to_string(),
            "body-hyperlinks".to_string(),
            "body-markup".to_string(),
            "persistence".to_string(),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        _actions: Vec<String>,
        _hints: HashMap<String, zbus::zvariant::OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let nid = if replaces_id > 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        };
        if let Some(lp) = &self.log_path {
            if let Some(par) = lp.parent() {
                let _ = fs::create_dir_all(par);
            }
            let rec = json!({
                "id": nid,
                "timestamp": now_epoch_secs(),
                "app_name": app_name,
                "summary": summary,
                "body": body,
                "expire_timeout": expire_timeout,
            });
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(lp) {
                let _ = writeln!(f, "{rec}");
            }
        }
        nid
    }

    async fn close_notification(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        nid: u32,
    ) {
        let _ = Self::notification_closed(&emitter, nid, 3).await;
    }

    #[zbus(signal)]
    async fn notification_closed(emitter: &SignalEmitter<'_>, id: u32, reason: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: String,
    ) -> zbus::Result<()>;
}

pub async fn run_notify_daemon(bus_address: String, log_path: Option<PathBuf>) -> Result<(), String> {
    let addr: zbus::Address = bus_address
        .parse()
        .map_err(|e| format!("Invalid bus address: {e}"))?;
    let service = NotificationService {
        next_id: AtomicU32::new(1),
        log_path,
    };
    let _conn = zbus::connection::Builder::address(addr)
        .map_err(|e| format!("zbus builder failed: {e}"))?
        .name("org.freedesktop.Notifications")
        .map_err(|e| format!("D-Bus name claim failed: {e}"))?
        .serve_at("/org/freedesktop/Notifications", service)
        .map_err(|e| format!("D-Bus serve failed: {e}"))?
        .build()
        .await
        .map_err(|e| format!("D-Bus connect failed: {e}"))?;

    tokio::signal::ctrl_c().await.ok();
    Ok(())
}
