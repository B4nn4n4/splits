use std::io::{self, Write};

use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use serde_json::json;
use zbus::Connection;

use splits::ble::BluezBackend;
use splits::cli::{Snapshot, optional_reply};
use splits::client;
use splits::protocol::{KeyboardState, format_waybar_payload};
use splits::usb::UsbRoots;

#[derive(Parser, Debug)]
#[command(name = "splits", about = "CLI for ZMK split keyboards")]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print current keyboard state as JSON
    Status {
        #[arg(long)]
        pretty: bool,
        #[arg(long, default_value = "")]
        filter: String,
    },
    /// Stream keyboard state JSON lines on every change
    Watch,
    /// Trigger an immediate daemon refresh
    Refresh,
    /// Emit Waybar JSON payload
    Waybar {
        #[arg(long)]
        watch: bool,
        #[arg(long)]
        show_disconnected: bool,
        #[arg(long, default_value = "")]
        filter: String,
    },
    /// Change a keyboard or daemon setting
    Set {
        /// Setting name: limit80 | notifications
        key: String,
        /// Value (on|off|default for limit80; true|false for notifications)
        value: String,
    },
    /// Run a keyboard action
    Do {
        /// Action name: stop-charging
        action: String,
    },
    /// Open or toggle the Wayland popover UI
    Popover,
}

async fn hardware_command(
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> Result<Option<String>, String> {
    let Ok(bus) = client::session().await else {
        return Ok(None);
    };
    let proxy = client::proxy(&bus).await.map_err(|e| e.to_string())?;
    optional_reply(proxy.call(method, body).await).map_err(|err| {
        if client::timed_out(&err) {
            client::TIMEOUT_WARNING.into()
        } else {
            err.to_string()
        }
    })
}

async fn print_snapshot(snapshot: Snapshot, filter: &str) -> Result<(), String> {
    let session = client::session().await.ok();
    let line = snapshot
        .read(
            session.as_ref(),
            Connection::system(),
            &UsbRoots::default(),
            filter,
        )
        .await
        .map_err(|e| e.to_string())?;
    println!("{line}");
    Ok(())
}

fn emit_line(payload: &str, waybar: bool, show_disconnected: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if waybar {
        if let Ok(st) = serde_json::from_str::<KeyboardState>(payload) {
            let wb = format_waybar_payload(&st, show_disconnected);
            writeln!(out, "{wb}")?;
        }
    } else {
        writeln!(out, "{payload}")?;
    }
    out.flush()
}

async fn cmd_watch(waybar: bool, show_disconnected: bool) -> Result<(), String> {
    let bus = client::session().await.map_err(|e| e.to_string())?;
    let proxy = client::proxy(&bus).await.map_err(|e| e.to_string())?;
    let mut owners = proxy
        .receive_owner_changed()
        .await
        .map_err(|e| e.to_string())?;
    let emit = |payload: &str| emit_line(payload, waybar, show_disconnected);
    let follow = async |startup: bool| {
        // Queue changes from the daemon while the initial snapshot is in flight.
        let mut changes = proxy
            .receive_signal("StateChanged")
            .await
            .map_err(io::Error::other)?;
        match client::get_state(&proxy).await {
            Ok(initial) => emit(&initial)?,
            Err(err) if startup => return Err(io::Error::other(err)),
            Err(err) => eprintln!("splits: failed to read state after reconnect: {err}"),
        }
        while let Some(message) = changes.next().await {
            if let Ok(payload) = message.body().deserialize::<String>() {
                emit(&payload)?;
            }
        }
        Ok(())
    };

    // Try GetState immediately at startup. On a restart, discard the previous
    // owner's buffered signals and any pending GetState along with it.
    let mut startup = true;
    let mut online = true;
    let result = loop {
        tokio::select! {
            biased;
            change = owners.next() => {
                let Some(owner) = change else { return Ok(()) };
                startup = false;
                online = owner.is_some();
                if !online {
                    let offline = serde_json::to_string(&KeyboardState::default())
                        .map_err(|e| e.to_string())?;
                    if let Err(err) = emit(&offline) {
                        break Err(err);
                    }
                }
            }
            result = follow(startup), if online => break result,
        }
    };
    match result {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(|e| e.to_string()),
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let res: Result<(), String> = match cli.cmd {
        Command::Status { pretty, filter } => {
            print_snapshot(Snapshot::Status { pretty }, &filter).await
        }
        Command::Watch => cmd_watch(false, false).await,
        Command::Refresh => async {
            let bus = client::session().await.map_err(|e| e.to_string())?;
            let proxy = client::proxy(&bus).await.map_err(|e| e.to_string())?;
            let payload = client::refresh(&proxy).await.map_err(|e| e.to_string())?;
            println!("{payload}");
            Ok(())
        }
        .await,
        Command::Waybar {
            watch,
            show_disconnected,
            filter,
        } => {
            if watch {
                cmd_watch(true, show_disconnected).await
            } else {
                print_snapshot(Snapshot::Waybar { show_disconnected }, &filter).await
            }
        }
        Command::Set { key, value } => match key.as_str() {
            "limit80" => async {
                if let Some(payload) = hardware_command("SetChargeLimit", &(&value,)).await? {
                    println!("{payload}");
                    return Ok(());
                }
                let sys_bus = Connection::system().await.map_err(|e| e.to_string())?;
                let ctrl = BluezBackend::new(sys_bus, String::new())
                    .set_charge_limit(&value)
                    .await
                    .map_err(|e| e.to_string())?;
                println!("{}", serde_json::to_string(&ctrl).unwrap_or_default());
                Ok(())
            }
            .await,
            "notifications" => async {
                let enabled = match value.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "on" => true,
                    "false" | "0" | "off" => false,
                    _ => return Err(format!("Expected true/false, got {value:?}")),
                };
                let bus = client::session().await.map_err(|e| e.to_string())?;
                let proxy = client::proxy(&bus).await.map_err(|e| e.to_string())?;
                let res: bool = proxy
                    .call("SetNotifications", &(enabled,))
                    .await
                    .map_err(|e| e.to_string())?;
                println!("{}", json!({"notifications_enabled": res}));
                Ok(())
            }
            .await,
            _ => Err(format!("Unknown setting {key:?}; expected limit80 or notifications")),
        },
        Command::Do { action } => match action.as_str() {
            "stop-charging" => async {
                if let Some(payload) = hardware_command("StopCharging", &()).await? {
                    println!("{payload}");
                    return Ok(());
                }
                let sys_bus = Connection::system().await.map_err(|e| e.to_string())?;
                BluezBackend::new(sys_bus, String::new())
                    .stop_charging()
                    .await
                    .map_err(|e| e.to_string())?;
                println!("{}", json!({"stopped": true}));
                Ok(())
            }
            .await,
            _ => Err(format!("Unknown action {action:?}; expected stop-charging")),
        },
        Command::Popover => {
            let exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("splits-ui")))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| std::path::PathBuf::from("splits-ui"));
            std::process::Command::new(exe)
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
    };

    if let Err(err) = res {
        eprintln!("splits: {err}");
        std::process::exit(1);
    }
}
