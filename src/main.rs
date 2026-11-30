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
use crate::wm::{list_windows_async, window_action_async};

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
    fs::write(&connector, script).map_err(|e| format!("connector write failed: {e}"))?;
    fs::set_permissions(&connector, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod failed: {e}"))?;

    let cfg_path = PathBuf::from(&home).join(".gemini/config/mcp_config.json");
    if let Some(par) = cfg_path.parent() {
        fs::create_dir_all(par).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let mut cfg: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let servers = cfg
        .as_object_mut()
        .ok_or_else(|| "Invalid mcp_config.json object".to_string())?
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if let Some(map) = servers.as_object_mut() {
        map.insert(
            "amice".to_string(),
            json!({
                "command": connector.to_string_lossy().to_string(),
                "disabled": false,
            }),
        );
    }
    let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    fs::write(&cfg_path, format!("{text}\n")).map_err(|e| format!("config write failed: {e}"))?;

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
        "elements" => {
            let app = args.get(2).filter(|s| !s.is_empty()).map(String::as_str);
            let insp = UnifiedInspector::new();
            let res = insp
                .inspect_with_context(app, true, false, None, None, true)
                .await;
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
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
            eprintln!("Unknown subcommand '{other}'. Usage: amice [mcp|desk|notify|toplevel|status|control|start|stop|windows|search|elements|screenshot|install|version]");
            std::process::exit(1);
        }
    }
}
