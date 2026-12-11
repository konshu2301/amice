use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use nix::sys::signal::{self, Signal};
use nix::unistd::Pid;
use serde_json::{Value, json};
use zbus::object_server::SignalEmitter;

use crate::desk::apps::load_installed_applications;
use crate::launcher::{
    ensure_xdg_url_handlers, is_flatpak_command, is_snap_command, now_epoch_secs,
    prepare_command, resolve_desktop_entry, resolve_host_dbus_address,
};
use crate::paths::{
    amice_binary, ensure_storage_dirs, find_in_path, get_version, keyrings_dir, logs_dir,
    project_root, resolve_utf8_lang, runtime_dir, state_file, storage_dir,
};
use crate::wm::{find_window, list_windows};

pub fn is_pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    signal::kill(Pid::from_raw(pid), None).is_ok()
}

fn terminate_pid(pid: Option<i32>) {
    if let Some(p) = pid
        && is_pid_alive(p) {
            let _ = signal::kill(Pid::from_raw(p), Signal::SIGTERM);
        }
}

fn terminate_pg(pid: Option<i32>) {
    if let Some(p) = pid
        && is_pid_alive(p) {
            let pgid = Pid::from_raw(-p);
            let _ = signal::kill(pgid, Signal::SIGTERM);
            std::thread::sleep(Duration::from_millis(250));
            if is_pid_alive(p) {
                let _ = signal::kill(pgid, Signal::SIGKILL);
            }
        }
}

fn with_setsid(cmd: &mut Command) -> &mut Command {
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid().map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;
            Ok(())
        })
    }
}

/// Configure a child to run in its own session with no input.
fn detached(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null());
    with_setsid(cmd)
}

/// Spawn a silent background helper (optionally feeding stdin) and check that it survives its first moments.
fn spawn_helper_with_stdin(
    cmd: &mut Command,
    name: &str,
    settle_ms: u64,
    stdin_data: Option<&[u8]>,
) -> Result<u32, String> {
    if stdin_data.is_some() {
        with_setsid(cmd).stdin(Stdio::piped());
    } else {
        detached(cmd);
    }
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{name} spawn failed: {e}"))?;
    if let Some(data) = stdin_data
        && let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(data);
        }
    std::thread::sleep(Duration::from_millis(settle_ms));
    match child.try_wait() {
        Ok(Some(st)) => Err(format!("{name} exited with {st}")),
        _ => {
            let pid = child.id();
            reap(child);
            Ok(pid)
        }
    }
}

/// Wait on a child in the background so it is reaped (no zombie) when it exits.
fn reap(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Reap the compositor, and when it exits on its own (window closed, crash, kill)
/// tear down the helpers and state it left behind, exactly like `stop()`.
fn reap_desk(mut child: Child, pid: u32) {
    std::thread::spawn(move || {
        let _ = child.wait();
        let current = fs::read_to_string(state_file())
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|d| d["pid"].as_u64());
        if current == Some(u64::from(pid)) {
            let _ = stop();
        }
    });
}

fn spawn_helper(cmd: &mut Command, name: &str, settle_ms: u64) -> Result<u32, String> {
    spawn_helper_with_stdin(cmd, name, settle_ms, None)
}

/// Helpers started for a new desktop; stopped again unless the whole start succeeds.
/// Each entry is `(pid, signal_whole_process_group)`.
#[derive(Default)]
struct Pending {
    pids: Vec<(Option<i32>, bool)>,
    a11y_dir: Option<PathBuf>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        for &(pid, group) in self.pids.iter().rev() {
            if group { terminate_pg(pid) } else { terminate_pid(pid) }
        }
        if let Some(dir) = &self.a11y_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Stdout and stderr handles appending to one log file.
fn append_log(path: &std::path::Path) -> std::io::Result<(File, File)> {
    let out = OpenOptions::new().create(true).append(true).open(path)?;
    let err = out.try_clone()?;
    Ok((out, err))
}

/// Environment for anything running inside the private desktop.
fn session_env(
    prepared: &HashMap<String, String>,
    host_bus: &str,
    private_bus: Option<&str>,
    private_a11y: Option<&str>,
) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.extend(prepared.clone());
    env.entry("AMICE_ROOT".to_string())
        .or_insert_with(|| project_root().to_string_lossy().to_string());
    if !env.contains_key("BROWSER")
        && let Some(script) = ensure_xdg_url_handlers(None) {
            if let Some(bin_dir) = script.parent() {
                let cur_path = env.get("PATH").map(String::as_str);
                env.insert(
                    "PATH".to_string(),
                    crate::launcher::prepend_path_dir(bin_dir, cur_path),
                );
            }
            env.insert("BROWSER".to_string(), script.to_string_lossy().to_string());
        }
    env.insert("AMICE_HOST_DBUS_ADDRESS".to_string(), host_bus.to_string());
    if let Some(bus) = private_bus {
        env.insert("AMICE_PRIVATE_DBUS_ADDRESS".to_string(), bus.to_string());
    }
    if let Some(a11y) = private_a11y {
        env.insert("AMICE_PRIVATE_A11Y_ADDRESS".to_string(), a11y.to_string());
    }
    env.remove("DISPLAY");
    // Never hand the host's accessibility bus to anything in the private desktop.
    if !prepared.contains_key("AT_SPI_BUS_ADDRESS") {
        env.remove("AT_SPI_BUS_ADDRESS");
    }
    env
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
    if let Ok(entries) = fs::read_dir(runtime_dir()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("wayland-")
                && rest.chars().next().is_some_and(|c| c.is_ascii_digit() && c != '0') {
                    let _ = fs::remove_file(entry.path());
                }
        }
    }
    if let Ok(entries) = fs::read_dir(runtime_dir().join("amice")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if (name.starts_with("ctl-wayland-") && name.ends_with(".sock"))
                || (name.starts_with("desk-wayland-") && name.ends_with(".json"))
                || (name.starts_with("state-wayland-") && name.ends_with(".json"))
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn a11y_launcher() -> PathBuf {
    find_in_path("at-spi-bus-launcher")
        .unwrap_or_else(|| PathBuf::from("/usr/libexec/at-spi-bus-launcher"))
}

/// Runtime dir of this desktop's own accessibility bus, plus the private D-Bus config.
///
/// at-spi-bus-launcher puts its socket at `$XDG_RUNTIME_DIR/at-spi/bus`; with the real
/// runtime dir it would replace (and on exit delete) the host's. Only the launcher gets
/// this dir, both when we start it and when the private bus activates `org.a11y.Bus`.
fn prepare_a11y_dir() -> std::io::Result<PathBuf> {
    let dir = runtime_dir().join("amice").join(format!("a11y-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let services = dir.join("services");
    fs::create_dir_all(&services)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    fs::write(
        services.join("org.a11y.Bus.service"),
        format!(
            "[D-BUS Service]\nName=org.a11y.Bus\nExec=/usr/bin/env \"XDG_RUNTIME_DIR={}\" \"{}\" --launch-immediately\n",
            dir.display(),
            a11y_launcher().display()
        ),
    )?;
    // The first service dir that knows a name wins, so ours goes before the standard ones.
    fs::write(
        dir.join("bus.conf"),
        format!(
            "<busconfig>\n  <servicedir>{}</servicedir>\n  <include>/usr/share/dbus-1/session.conf</include>\n</busconfig>\n",
            services.display()
        ),
    )?;
    Ok(dir)
}

fn start_display_bus(a11y_dir: &std::path::Path) -> Result<(String, i32), String> {
    let mut cmd = Command::new("dbus-daemon");
    cmd.arg(format!("--config-file={}", a11y_dir.join("bus.conf").display()));
    cmd.args(["--fork", "--print-address=1", "--print-pid=1"]);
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

fn keyring_secret(kdir: &std::path::Path, env_pass: Option<&str>) -> Result<String, String> {
    if let Some(p) = env_pass {
        return Ok(p.to_string());
    }
    let path = kdir.join(".unlock");
    if let Ok(s) = fs::read_to_string(&path) {
        // Repair permissions left too open by an older install.
        if fs::metadata(&path).map(|m| m.permissions().mode() & 0o077 != 0).unwrap_or(false) {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        return Ok(s.trim_end_matches(['\r', '\n']).to_string());
    }
    // Preserve compatibility with an existing login.keyring created before .unlock existed.
    if kdir.join("login.keyring").exists() {
        return Ok(String::new());
    }
    // Never fall back to a predictable key: if entropy is unavailable, fail instead.
    let mut raw = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw))
        .map_err(|e| format!("keyring secret: cannot read /dev/urandom: {e}"))?;
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
        Ok(mut f) => {
            // An unpersisted secret would lock the keyring forever, so a failed write is an error.
            f.write_all(hex.as_bytes())
                .map_err(|e| format!("keyring secret: cannot persist {}: {e}", path.display()))?;
            Ok(hex)
        }
        // Lost a creation race: use the winner's secret.
        Err(_) => fs::read_to_string(&path)
            .map(|s| s.trim_end_matches(['\r', '\n']).to_string())
            .map_err(|e| format!("keyring secret: cannot read {}: {e}", path.display())),
    }
}

fn start_keyring(bus_address: &str) -> Result<Value, String> {
    let kdir = keyrings_dir();
    fs::create_dir_all(&kdir).map_err(|e| format!("keyrings dir failed: {e}"))?;
    let _ = fs::set_permissions(&kdir, fs::Permissions::from_mode(0o700));
    let default_path = kdir.join("default");
    if fs::read_to_string(&default_path).ok().as_deref().map(str::trim) != Some("login") {
        // Point the default collection to the auto-unlocked login keyring so browsers never block on gcr-prompter.
        let _ = fs::write(&default_path, b"login\n");
    }
    let xdg_data_home = kdir.parent().unwrap_or(&kdir);
    let ctrl_dir = kdir.join("control");
    let unlock_input = format!(
        "{}\n",
        keyring_secret(&kdir, std::env::var("AMICE_KEYRING_PASS").ok().as_deref())?
    );

    let pid = spawn_helper_with_stdin(
        Command::new("gnome-keyring-daemon")
            .args([
                "--foreground",
                "--components=secrets",
                "--unlock",
                &format!("--control-directory={}", ctrl_dir.display()),
            ])
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .env("XDG_DATA_HOME", xdg_data_home),
        "gnome-keyring-daemon",
        300,
        Some(unlock_input.as_bytes()),
    )?;

    Ok(json!({
        "pid": pid,
        "dir": kdir.to_string_lossy().to_string(),
        "bus": bus_address,
    }))
}

fn start_notifier(bus_address: &str, log_path: &std::path::Path) -> Result<Value, String> {
    let pid = spawn_helper(
        Command::new(amice_binary())
            .arg("notify")
            .arg(bus_address)
            .arg(log_path)
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address),
        "amice notify",
        250,
    )?;

    Ok(json!({
        "pid": pid,
        "log": log_path.to_string_lossy().to_string(),
        "bus": bus_address,
    }))
}

fn start_display_a11y(bus_address: &str, a11y_dir: &std::path::Path) -> Value {
    let a11y_bin = a11y_launcher();
    let dir = a11y_dir.to_string_lossy().to_string();
    let none = json!({"pid": Value::Null, "address": Value::Null, "dir": dir});
    if !a11y_bin.exists() {
        return none;
    }

    let Ok(child) = detached(
        Command::new(&a11y_bin)
            .arg("--launch-immediately")
            .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
            .env("XDG_RUNTIME_DIR", a11y_dir)
            .env_remove("DISPLAY")
            .env_remove("AT_SPI_BUS_ADDRESS"),
    )
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn() else {
        return none;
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

    let a11y_pid = child.id();
    reap(child);
    json!({
        "pid": a11y_pid,
        "address": real_bus,
        "dir": dir,
    })
}

fn update_bus_activation_env(bus_address: &str, wayland_socket: &str, a11y_address: Option<&str>) {
    let Some(updater) = find_in_path("dbus-update-activation-environment") else {
        return;
    };
    let mut updates = vec![
        format!("AMICE_ROOT={}", project_root().display()),
        format!("WAYLAND_DISPLAY={wayland_socket}"),
        format!("LANG={}", resolve_utf8_lang()),
        "XDG_SESSION_TYPE=wayland".to_string(),
        "XDG_CURRENT_DESKTOP=GNOME".to_string(),
        "GDK_BACKEND=wayland".to_string(),
        "QT_QPA_PLATFORM=wayland".to_string(),
        format!("XDG_DATA_HOME={}", storage_dir().join("data").display()),
        "ACCESSIBILITY_ENABLED=1".to_string(),
        "GNOME_ACCESSIBILITY=1".to_string(),
        "QT_ACCESSIBILITY=1".to_string(),
        "QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1".to_string(),
        "NO_AT_BRIDGE=0".to_string(),
    ];
    let desk_profile = storage_dir().join("profiles/amice-desk");
    if let Some(script) = ensure_xdg_url_handlers(Some(&desk_profile)) {
        if let Some(bin_dir) = script.parent() {
            let cur_path = std::env::var("PATH").ok();
            updates.push(format!(
                "PATH={}",
                crate::launcher::prepend_path_dir(bin_dir, cur_path.as_deref())
            ));
        }
        updates.push(format!(
            "XDG_CONFIG_HOME={}",
            desk_profile.join("config").display()
        ));
        updates.push(format!("BROWSER={}", script.display()));
    }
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
    if stripped.is_empty() || matches!(stripped, "shell" | "amice" | "default" | "desktop" | "amice-desk") {
        return vec!["amice-desk".to_string()];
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
    // Only characters that are inert to `sh` stay bare; everything else (`;`, `&`, `|`, `*`, `~`, `#`,
    // backticks, parens, redirects, newlines...) is single-quoted so one argv entry stays one word.
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | ',' | '=' | '+' | '@' | '%');
    args.iter()
        .map(|a| {
            if a.is_empty() || !a.chars().all(safe) {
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

/// The Wayland socket of the recorded desktop, if any.
pub fn current_socket() -> Option<String> {
    status()["socket"].as_str().map(ToString::to_string)
}

pub fn display_status_with_windows() -> Value {
    let mut st = status();
    if let Some(obj) = st.as_object_mut() {
        obj.insert("version".to_string(), json!(get_version()));
        obj.remove("meta");
        let app_summary = obj.get("apps").and_then(Value::as_array).map(|apps| {
            let total = apps.len();
            let tail = (total > 8).then(|| Value::Array(apps[total - 8..].to_vec()));
            (total, tail)
        });
        if let Some((total, tail)) = app_summary {
            obj.insert("apps_total".to_string(), json!(total));
            if let Some(recent) = tail {
                obj.insert("apps".to_string(), recent);
            }
        }
        if obj.get("running").and_then(Value::as_bool) == Some(true) {
            let sock = obj.get("socket").and_then(Value::as_str).map(ToString::to_string);
            if let Some(dstate) = crate::client::state(sock.as_deref()) {
                if let Some(ac) = dstate.get("agent_control") {
                    obj.insert("agent_control".to_string(), ac.clone());
                }
                if let Some(mode) = dstate.get("agent_control_mode") {
                    obj.insert("agent_control_mode".to_string(), mode.clone());
                }
            }
            let win_snap = list_windows(sock.as_deref());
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

pub fn start(command: Option<Vec<String>>, session_id: Option<&str>) -> Value {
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
            || (c.len() == 1
                && matches!(c[0].as_str(), "shell" | "amice" | "default" | "desktop" | "amice-desk"))
    });
    let default_cmd = match command {
        Some(c) if !c.is_empty() && !(c.len() == 1 && c[0] == "shell") => c,
        _ => parse_command(""),
    };

    let existing_socks = existing_wayland_sockets();
    let mut pending = Pending::default();
    let a11y_dir = match prepare_a11y_dir() {
        Ok(d) => d,
        Err(e) => return json!({"ok": false, "error": format!("accessibility dir failed: {e}")}),
    };
    pending.a11y_dir = Some(a11y_dir.clone());
    let (bus_addr, bus_pid) = match start_display_bus(&a11y_dir) {
        Ok(b) => b,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    pending.pids.push((Some(bus_pid), false));
    let pid_of = |info: &Value| info["pid"].as_i64().map(|p| p as i32);

    let keyring_info = match start_keyring(&bus_addr) {
        Ok(k) => k,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    pending.pids.push((pid_of(&keyring_info), true));

    let notify_info = match start_notifier(&bus_addr, &logs_dir().join("notifications.jsonl")) {
        Ok(n) => n,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    pending.pids.push((pid_of(&notify_info), true));

    let a11y_info = start_display_a11y(&bus_addr, &a11y_dir);
    pending.pids.push((pid_of(&a11y_info), false));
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
        Err(e) => return json!({"ok": false, "error": e}),
    };

    let hw = host_wayland();
    let comp_name = "amice-desk";
    let mut comp_env = session_env(&prepared.env, &host_bus, Some(&bus_addr), a11y_addr);
    comp_env.insert("WAYLAND_DISPLAY".to_string(), hw.clone());
    comp_env.insert(
        "AMICE_ROOT".to_string(),
        project_root().to_string_lossy().to_string(),
    );

    let mut comp_cmd = vec![amice_binary().to_string_lossy().to_string(), "desk".to_string()];
    if !is_builtin_shell {
        comp_cmd.push("-s".to_string());
        comp_cmd.push(shell_join(&prepared.argv));
    }
    let log_path = logs_dir().join("amice-desk.out");

    let (log_out, log_err) = match append_log(&log_path) {
        Ok(files) => files,
        Err(e) => return json!({"ok": false, "error": format!("log open failed: {e}")}),
    };

    let mut child: Child = match detached(
        Command::new(&comp_cmd[0])
            .args(&comp_cmd[1..])
            .current_dir(project_root())
            .env_clear()
            .envs(&comp_env),
    )
    .stdout(Stdio::from(log_out))
    .stderr(Stdio::from(log_err))
    .spawn()
    {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": format!("{comp_name} spawn failed: {e}")}),
    };

    let mut assigned_socket: Option<String> = None;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(Some(st)) = child.try_wait() {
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
        let _ = child.wait();
        return json!({"ok": false, "error": format!("Could not detect active Wayland socket for {comp_name}")});
    };

    pending.pids.clear();
    pending.a11y_dir = None;
    update_bus_activation_env(&bus_addr, &sock, a11y_addr);

    let comp_pid = child.id();
    reap_desk(child, comp_pid);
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
        return start(Some(cmd), None);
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

    let proc_env = session_env(&prepared.env, &host_bus, private_bus, private_a11y);

    let _ = fs::create_dir_all(logs_dir());
    let Ok((out_f, err_f)) = append_log(&logs_dir().join("apps.out")) else {
        return json!({"ok": false, "error": "Failed opening storage/logs/apps.out"});
    };

    let child = detached(
        Command::new(&prepared.argv[0])
            .args(&prepared.argv[1..])
            .env_clear()
            .envs(&proc_env),
    )
    .stdout(Stdio::from(out_f))
    .stderr(Stdio::from(err_f))
    .spawn();

    let child = match child {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": format!("Failed launching {}: {e}", prepared.argv[0])}),
    };

    let pid = child.id();
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });

    register_launched_app(&prepared.argv, &prepared.meta);
    json!({
        "ok": true,
        "pid": pid,
        "app": prepared.meta["app"],
        "profile_dir": prepared.meta["profile_dir"],
        "socket": socket,
        "debug_port": prepared.meta["debug_port"],
        "debug_protocol": prepared.meta["debug_protocol"],
    })
}

fn host_default_desktop_id() -> Option<String> {
    let xdg_settings = find_in_path("xdg-settings")?;
    let home = std::env::var("HOME").unwrap_or_default();
    let mut cmd = Command::new(xdg_settings);
    cmd.args(["get", "default-web-browser"]);
    if !home.is_empty() {
        cmd.env("XDG_CONFIG_HOME", std::path::Path::new(&home).join(".config"));
        cmd.env("XDG_DATA_HOME", std::path::Path::new(&home).join(".local/share"));
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let id = raw.strip_suffix(".desktop").unwrap_or(&raw).trim().to_string();
    (!id.is_empty()).then_some(id)
}

fn entry_match_hint(entry: &crate::launcher::DesktopEntry) -> String {
    std::path::Path::new(&entry.command)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&entry.id)
        .to_string()
}

/// Dynamically discover an installed `.desktop` handler for a URL or URI scheme with zero hardcoded app names.
fn resolve_open_handler(url: &str, open_windows: &[Value]) -> Result<(String, String), String> {
    let apps = load_installed_applications();
    let scheme = url
        .split_once("://")
        .or_else(|| url.split_once(':'))
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();

    let is_web = scheme.is_empty() || matches!(scheme.as_str(), "http" | "https" | "about" | "file");
    if !is_web {
        let handler_mime = format!("x-scheme-handler/{scheme}");
        let mut cands: Vec<_> = apps
            .iter()
            .filter(|a| a.id != "amice-open" && a.mime_types.iter().any(|m| m.eq_ignore_ascii_case(&handler_mime)))
            .collect();
        cands.sort_by_key(|a| {
            let confined = is_snap_command(&a.command) || is_flatpak_command(&a.command);
            let running = find_window(None, None, Some(&entry_match_hint(a)), open_windows).is_some();
            (!running, confined, a.name.to_lowercase())
        });
        if let Some(app) = cands.into_iter().next() {
            return Ok((app.command.clone(), entry_match_hint(app)));
        }
        return Err(format!("No installed application handles URI scheme '{scheme}'"));
    }

    let host_def = host_default_desktop_id();
    let mut browsers: Vec<_> = apps
        .iter()
        .filter(|a| {
            a.id != "amice-open"
                && (a.categories.iter().any(|c| c.eq_ignore_ascii_case("WebBrowser"))
                    || a.mime_types.iter().any(|m| {
                        m.eq_ignore_ascii_case("x-scheme-handler/https")
                            || m.eq_ignore_ascii_case("x-scheme-handler/http")
                    }))
        })
        .collect();

    // Rank: already-running native browser > unconfined native host-default > unconfined native browser > confined browser.
    browsers.sort_by_key(|a| {
        let confined = is_snap_command(&a.command) || is_flatpak_command(&a.command);
        let hint = entry_match_hint(a);
        let running = find_window(None, None, Some(&hint), open_windows).is_some();
        let is_default = host_def.as_deref() == Some(a.id.as_str());
        (confined, !running, !is_default, a.name.to_lowercase())
    });

    if let Some(browser) = browsers.into_iter().next() {
        return Ok((browser.command.clone(), entry_match_hint(browser)));
    }
    if let Some(args) = resolve_desktop_entry("Web Browser")
        && let Some(bin) = args.into_iter().next() {
            let hint = std::path::Path::new(&bin)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("browser")
                .to_string();
            return Ok((bin, hint));
        }
    Err("No web browser installed to open URL".to_string())
}

/// Route `xdg-open` / `$BROWSER` / custom scheme URIs cleanly inside the nested `amice` desktop.
pub fn open_url(target: &str) -> Value {
    let raw = target.trim();
    if raw.is_empty() || raw.starts_with('-') {
        return json!({"ok": false, "error": "Invalid URL or file target"});
    }
    let valid_uri = raw
        .split_once("://")
        .is_some_and(|(s, _)| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)))
        || raw.starts_with("about:")
        || std::path::Path::new(raw).is_file();
    if !valid_uri {
        return json!({"ok": false, "error": format!("Unsupported URI or missing file '{raw}'")});
    }

    let st = status();
    let running = st.get("running").and_then(Value::as_bool) == Some(true);
    let socket = st.get("socket").and_then(Value::as_str).unwrap_or("wayland-1");
    let win_list = if running {
        list_windows(Some(socket))["windows"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let (cmd, hint) = match resolve_open_handler(raw, &win_list) {
        Ok(pair) => pair,
        Err(e) => return json!({"ok": false, "error": e}),
    };

    if !running {
        return launch_app(&shell_join(&[cmd, raw.to_string()]));
    }

    let existing = find_window(None, None, Some(&hint), &win_list);
    if existing.is_none() {
        return launch_app(&shell_join(&[cmd, raw.to_string()]));
    }

    let host_bus = resolve_host_dbus_address(None);
    let private_bus = st.get("bus").and_then(|b| b.get("address")).and_then(Value::as_str);
    let private_a11y = st.get("a11y").and_then(|a| a.get("address")).and_then(Value::as_str);
    let prepared = match prepare_command(
        &[cmd, raw.to_string()],
        Some(socket),
        None,
        Some(&host_bus),
        private_bus,
        private_a11y,
    ) {
        Ok(p) => p,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    let proc_env = session_env(&prepared.env, &host_bus, private_bus, private_a11y);
    let _ = fs::create_dir_all(logs_dir());
    let Ok((out_f, err_f)) = append_log(&logs_dir().join("apps.out")) else {
        return json!({"ok": false, "error": "Failed opening storage/logs/apps.out"});
    };
    let child = detached(
        Command::new(&prepared.argv[0])
            .args(&prepared.argv[1..])
            .env_clear()
            .envs(&proc_env),
    )
    .stdout(Stdio::from(out_f))
    .stderr(Stdio::from(err_f))
    .spawn();

    match child {
        Ok(mut c) => {
            let pid = c.id();
            std::thread::spawn(move || {
                let _ = c.wait();
            });
            if let Some(wid) = existing.as_ref().and_then(|w| w["id"].as_i64()) {
                std::thread::sleep(Duration::from_millis(120));
                let _ = crate::client::ctl_send_ok(
                    Some(socket),
                    &json!({"op": "window", "action": "focus", "window_id": wid}),
                    300,
                );
            }
            json!({
                "ok": true,
                "pid": pid,
                "app": prepared.meta["app"],
                "url": raw,
                "reused_window": true,
                "socket": socket,
            })
        }
        Err(e) => json!({"ok": false, "error": format!("Failed opening target '{raw}': {e}")}),
    }
}

pub fn stop() -> Value {
    ensure_storage_dirs();
    let sf = state_file();
    if !sf.exists() {
        return json!({"ok": true, "was_running": false});
    }

    let mut desk_pid = None;
    if let Ok(raw) = fs::read_to_string(&sf)
        && let Ok(data) = serde_json::from_str::<Value>(&raw) {
            let pid = |v: &Value| v.as_i64().map(|p| p as i32);
            desk_pid = pid(&data["pid"]);
            terminate_pg(desk_pid);
            terminate_pid(pid(&data["a11y"]["pid"]));
            terminate_pg(pid(&data["notifier"]["pid"]));
            terminate_pg(pid(&data["keyring"]["pid"]));
            terminate_pid(pid(&data["bus"]["pid"]));
            if let Some(dir) = data["a11y"]["dir"].as_str().map(std::path::Path::new) {
                let ours = dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("a11y-"));
                if ours && dir.starts_with(runtime_dir().join("amice")) {
                    let _ = fs::remove_dir_all(dir);
                }
            }
        }

    if let Some(p) = desk_pid.filter(|&p| p > 0) {
        for _ in 0..25 {
            if !is_pid_alive(p) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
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

#[cfg(test)]
mod hardening_tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn shell_join_quotes_every_metacharacter() {
        assert_eq!(shell_join(&s(&["firefox", "https://x.com/?a=1&b=2"])), "firefox 'https://x.com/?a=1&b=2'");
        assert_eq!(shell_join(&s(&["a;b", "c|d", "$(x)", "`y`", "~", "*", "#z"])), "'a;b' 'c|d' '$(x)' '`y`' '~' '*' '#z'");
        assert_eq!(shell_join(&s(&["it's"])), "'it'\"'\"'s'");
        assert_eq!(shell_join(&s(&["", "plain-arg_1.txt"])), "'' plain-arg_1.txt");
    }

    #[test]
    fn shell_join_round_trips_through_sh() {
        let args = s(&["printf", "%s|", "a;b", "c&d", "$HOME", "e f", "it's"]);
        let out = Command::new("sh").arg("-c").arg(shell_join(&args)).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a;b|c&d|$HOME|e f|it's|");
    }

    #[test]
    fn shell_join_round_trips_random_args() {
        // Deterministic xorshift fuzz over shell-hostile characters.
        const CH: &[u8] = b"ab ;&|*~`#$()<>\\\"'!?[]{}%^=+,:@/.-_\t";
        let mut x: u64 = 0x9E3779B97F4A7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..200 {
            let arg: String = (0..(next() % 12) as usize)
                .map(|_| CH[(next() as usize) % CH.len()] as char)
                .collect();
            let args = s(&["printf", "%s", &arg]);
            let out = Command::new("sh").arg("-c").arg(shell_join(&args)).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), arg, "arg {arg:?}");
        }
    }

    #[test]
    fn keyring_secret_is_random_persisted_and_private() {
        let dir = std::env::temp_dir().join(format!("amice-kr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let a = keyring_secret(&dir, None).unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, "0".repeat(32));
        assert_eq!(keyring_secret(&dir, None).unwrap(), a);
        let mode = fs::metadata(dir.join(".unlock")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(keyring_secret(&dir, Some("envpass")).unwrap(), "envpass");
        let _ = fs::remove_dir_all(&dir);
    }
}
