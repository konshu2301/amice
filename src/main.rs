mod atspi_client;
mod cdp;
mod colors;
mod client;
mod desk;
mod display;
mod inspector;
mod launcher;
mod mcp_server;
mod paths;
mod snapshot;
mod wm;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::client::capture_png_file;
use crate::display::{current_socket, display_status_with_windows, run_notify_daemon, start, stop};
use crate::inspector::UnifiedInspector;
use crate::launcher::search_applications;
use crate::paths::{get_version, logs_dir, project_root};
use crate::snapshot::parse_ref;
use crate::wm::{list_windows_async, window_action_async};

async fn run_elements_cli(args: &[String]) {
    let mut app: Option<&str> = None;
    let mut scope = "";
    let mut find = "";
    let mut role = "";
    let mut node_ref = "";
    let mut text = false;
    let mut colors = false;
    let mut coords = false;
    let mut as_json = false;
    let mut depth = 0usize;
    let mut limit = 0usize;
    let mut skip = 0usize;

    for raw in args {
        let s = raw.as_str();
        if s == "--json" {
            as_json = true;
        } else if s == "--text" {
            text = true;
        } else if s == "--colors" {
            colors = true;
        } else if s == "--coords" {
            coords = true;
        } else if let Some(v) = s.strip_prefix("--in=") {
            scope = v;
        } else if let Some(v) = s.strip_prefix("--find=") {
            find = v;
        } else if let Some(v) = s.strip_prefix("--role=") {
            role = v;
        } else if let Some(v) = s.strip_prefix("--ref=") {
            node_ref = v;
        } else if let Some(v) = s.strip_prefix("--depth=") {
            depth = v.parse().unwrap_or(0);
        } else if let Some(v) = s.strip_prefix("--limit=") {
            limit = v.parse().unwrap_or(0);
        } else if let Some(v) = s.strip_prefix("--skip=") {
            skip = v.parse().unwrap_or(0);
        } else if !s.starts_with('-') && !s.is_empty() && app.is_none() {
            app = Some(s);
        }
    }

    let insp = UnifiedInspector::new();
    if as_json {
        let res = insp
            .inspect_with_context(app, true, false, (!find.is_empty()).then_some(find), (!role.is_empty()).then_some(role), true)
            .await;
        println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        return;
    }

    match insp.capture_snapshot(app, text, colors).await {
        Ok(mut snap) => {
            snap.show_colors = colors;
            snap.show_coords = coords;
            let lim = if limit == 0 { 0 } else { limit.clamp(1, 500) };
            let out = if !node_ref.is_empty() {
                match parse_ref(node_ref) {
                    Some(r) => snap.render_locate(r),
                    None => format!("error: '{node_ref}' is not a ref (like e34)"),
                }
            } else if !find.is_empty() || !role.is_empty() {
                snap.render_find(find, role, if lim == 0 { 12 } else { lim }, skip)
            } else if !scope.is_empty() {
                snap.render_scope(scope, depth.min(12), lim, skip)
            } else {
                snap.render_default(if lim == 0 { 80 } else { lim }, skip)
            };
            println!("{out}");
        }
        Err(e) => {
            eprintln!("elements error: {e}");
            std::process::exit(1);
        }
    }
}

fn install_connector_and_config() -> Result<Value, String> {
    let root = project_root();
    let bin_amice = root.join("bin").join("amice");
    let bin_mcp = root.join("bin").join("amice-mcp");
    if !bin_amice.exists() {
        return Err(format!("Expected compiled binary at {}", bin_amice.display()));
    }
    for p in [&bin_amice, &bin_mcp] {
        if let Ok(meta) = fs::metadata(p) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = fs::set_permissions(p, perms);
        }
    }
    let target_exec = if bin_mcp.exists() { &bin_mcp } else { &bin_amice };

    let home = std::env::var("HOME").map_err(|_| "HOME not set".to_string())?;
    let connector = PathBuf::from(&home).join(".local/bin/amice-connector");
    if let Some(par) = connector.parent() {
        fs::create_dir_all(par).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let script = format!(
        "#!/usr/bin/env bash\n# amice native Rust MCP connector -> {}\nexec \"{}\" \"$@\"\n",
        root.display(),
        target_exec.display()
    );
    let cfg_path = PathBuf::from(&home).join(".gemini/config/mcp_config.json");
    if let Some(par) = cfg_path.parent() {
        fs::create_dir_all(par).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    // Never treat an unreadable or unparseable config as empty: that would erase the
    // user's other MCP servers. Fail before touching anything instead.
    let mut cfg: Value = match fs::read_to_string(&cfg_path) {
        Ok(s) if s.trim().is_empty() => json!({}),
        Ok(s) => serde_json::from_str(&s).map_err(|e| {
            format!(
                "{} is not valid JSON ({e}); fix it first, nothing was changed",
                cfg_path.display()
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("cannot read {}: {e}", cfg_path.display())),
    };

    let servers = cfg
        .as_object_mut()
        .ok_or_else(|| "Invalid mcp_config.json object".to_string())?
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    let map = servers
        .as_object_mut()
        .ok_or_else(|| "\"mcpServers\" in mcp_config.json is not an object".to_string())?;
    map.insert(
        "amice".to_string(),
        json!({
            "command": connector.to_string_lossy().to_string(),
            "disabled": false,
        }),
    );
    let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;

    // Config is validated: now write the connector, then the config atomically.
    fs::write(&connector, script).map_err(|e| format!("connector write failed: {e}"))?;
    fs::set_permissions(&connector, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod failed: {e}"))?;
    let tmp = cfg_path.with_extension("json.tmp");
    fs::write(&tmp, format!("{text}\n")).map_err(|e| format!("config write failed: {e}"))?;
    fs::rename(&tmp, &cfg_path).map_err(|e| format!("config replace failed: {e}"))?;

    Ok(json!({
        "ok": true,
        "binary": bin_amice.to_string_lossy().to_string(),
        "connector": connector.to_string_lossy().to_string(),
        "config_path": cfg_path.to_string_lossy().to_string(),
    }))
}

fn main() {
    // Inherit defaults so WAYLAND_DISPLAY / XDG_RUNTIME_DIR exist if spawned from minimal env
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        let uid = nix::unistd::getuid();
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", format!("/run/user/{uid}")) };
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        unsafe { std::env::set_var("WAYLAND_DISPLAY", "wayland-0") };
    }

    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "desk") {
        if let Err(e) = desk::run(args[2..].to_vec()) {
            eprintln!("amice desk error: {e}");
            std::process::exit(1);
        }
        return;
    }
    match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime.block_on(run_command(args)),
        Err(e) => {
            eprintln!("amice: cannot start async runtime: {e}");
            std::process::exit(1);
        }
    }
}

async fn run_command(args: Vec<String>) {
    let sub = args.get(1).map(String::as_str).unwrap_or("mcp");

    match sub {
        "mcp" => {
            if let Err(e) = mcp_server::run_mcp_stdio().await {
                eprintln!("amice mcp error: {e}");
                std::process::exit(1);
            }
        }
        "notify" => {
            let bus = args
                .get(2)
                .cloned()
                .or_else(|| std::env::var("DBUS_SESSION_BUS_ADDRESS").ok())
                .unwrap_or_default();
            if bus.is_empty() {
                eprintln!("amice notify: missing bus address");
                std::process::exit(1);
            }
            let log = args.get(3).map(PathBuf::from);
            if let Err(e) = run_notify_daemon(bus, log).await {
                eprintln!("amice notify error: {e}");
                std::process::exit(1);
            }
        }
        "toplevel" => {
            let action = args.get(2).map(String::as_str).unwrap_or("list");
            let selector = args.get(3).map(String::as_str).unwrap_or("");
            let res = if action == "list" || action.is_empty() {
                list_windows_async(None).await
            } else {
                let win_id = selector.strip_prefix("id:").and_then(|s| s.parse::<i64>().ok());
                let query = (win_id.is_none() && !selector.is_empty()).then_some(selector);
                window_action_async(action, query, win_id, None, None).await
            };
            println!("{}", serde_json::to_string(&res).unwrap_or_default());
            if res.get("ok").and_then(Value::as_bool) != Some(true) {
                std::process::exit(1);
            }
        }
        "status" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&display_status_with_windows()).unwrap_or_default()
            );
        }
        "start" => {
            let cmd = if args.len() > 2 {
                Some(args[2..].to_vec())
            } else {
                None
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&start(cmd, None)).unwrap_or_default()
            );
        }
        "launch" if args.len() > 2 => {
            println!("{}", crate::display::launch_app(&crate::display::shell_join(&args[2..])));
        }
        "open" if args.len() > 2 => {
            let res = crate::display::open_url(&args[2]);
            println!("{}", res);
            if res.get("ok").and_then(Value::as_bool) != Some(true) {
                std::process::exit(1);
            }
        }
        "control" => {
            let action = args.get(2).map(String::as_str).unwrap_or("status");
            let res = crate::client::ctl_agent_control(action);
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
            if res.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                std::process::exit(1);
            }
        }
        "stop" => {
            println!("{}", serde_json::to_string_pretty(&stop()).unwrap_or_default());
        }
        "windows" => {
            let res = list_windows_async(None).await;
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "search" => {
            let q = args.get(2).map(String::as_str).unwrap_or("");
            let res = search_applications(q, "", 20, false);
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
        }
        "elements" | "look" => {
            run_elements_cli(&args[2..]).await;
        }
        "screenshot" => {
            let out = args
                .get(2)
                .map(PathBuf::from)
                .unwrap_or_else(|| logs_dir().join("screenshot.png"));
            let sock = current_socket();
            match capture_png_file(&out, sock.as_deref()) {
                Ok(sz) => println!("{}", json!({"ok": true, "path": out, "size": sz})),
                Err(e) => {
                    eprintln!("screenshot error: {e}");
                    std::process::exit(1);
                }
            }
        }
        "install" => match install_connector_and_config() {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
            Err(e) => {
                eprintln!("install error: {e}");
                std::process::exit(1);
            }
        }
        "version" | "--version" | "-V" => {
            println!("amice {} (rust {})", get_version(), env!("CARGO_PKG_VERSION"));
        }
        other => {
            eprintln!("Unknown subcommand '{other}'. Usage: amice [mcp|desk|notify|toplevel|status|control|start|stop|windows|search|elements|look|screenshot|install|version]");
            std::process::exit(1);
        }
    }
}
