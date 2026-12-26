use std::io::{self, Write};

use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use serde_json::json;
use zbus::Connection;

use splits::ble::BluezBackend;
use splits::cli::{Snapshot, daemon_get_state};
use splits::protocol::{KeyboardState, format_waybar_payload};
use splits::usb::UsbRoots;
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};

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

async fn print_snapshot(snapshot: Snapshot, filter: &str) {
    let session = Connection::session().await.ok();
    let line = snapshot
        .read(session.as_ref(), Connection::system(), &UsbRoots::default(), filter)
        .await;
    println!("{line}");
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
    let bus = Connection::session().await.map_err(|e| e.to_string())?;
    let proxy = zbus::Proxy::new(&bus, BUS_NAME, OBJ_PATH, IFACE_NAME)
        .await
        .map_err(|e| e.to_string())?;
    // Queue changes from the daemon while the initial snapshot is in flight.
    let stream = proxy
        .receive_signal("StateChanged")
        .await
        .map_err(|e| e.to_string())?;
    let initial = daemon_get_state(&bus).await.map_err(|e| e.to_string())?;
    let changes = stream.filter_map(|msg| std::future::ready(msg.body().deserialize::<String>().ok()));
    let mut lines = futures_util::stream::iter([initial]).chain(changes);
    while let Some(payload) = lines.next().await {
        match emit_line(&payload, waybar, show_disconnected) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => break,
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let res: Result<(), String> = match cli.cmd {
        Command::Status { pretty, filter } => {
            print_snapshot(Snapshot::Status { pretty }, &filter).await;
            Ok(())
        }
        Command::Watch => cmd_watch(false, false).await,
        Command::Refresh => async {
            let bus = Connection::session().await.map_err(|e| e.to_string())?;
            let proxy = zbus::Proxy::new(&bus, BUS_NAME, OBJ_PATH, IFACE_NAME)
                .await
                .map_err(|e| e.to_string())?;
            let payload: String = proxy
                .call("Refresh", &())
                .await
                .map_err(|e| e.to_string())?;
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
                print_snapshot(Snapshot::Waybar { show_disconnected }, &filter).await;
                Ok(())
            }
        }
        Command::Set { key, value } => match key.as_str() {
            "limit80" => async {
                if let Ok(bus) = Connection::session().await {
                    if let Ok(proxy) = zbus::Proxy::new(&bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await
                    {
                        match proxy
                            .call::<_, _, String>("SetChargeLimit", &(value.clone(),))
                            .await
                        {
                            Ok(payload) => {
                                println!("{payload}");
                                return Ok(());
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                if !msg.contains("ServiceUnknown") && !msg.contains("not provided")
                                {
                                    return Err(msg);
                                }
                            }
                        }
                    }
                }
                let sys_bus = Connection::system().await.map_err(|e| e.to_string())?;
                let ctrl = BluezBackend::new(sys_bus, String::new())
                    .set_charge_limit(&value)
                    .await?;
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
                let bus = Connection::session().await.map_err(|e| e.to_string())?;
                let proxy = zbus::Proxy::new(&bus, BUS_NAME, OBJ_PATH, IFACE_NAME)
                    .await
                    .map_err(|e| e.to_string())?;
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
                if let Ok(bus) = Connection::session().await {
                    if let Ok(proxy) = zbus::Proxy::new(&bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await
                    {
                        match proxy.call::<_, _, String>("StopCharging", &()).await {
                            Ok(payload) => {
                                println!("{payload}");
                                return Ok(());
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                if !msg.contains("ServiceUnknown") && !msg.contains("not provided")
                                {
                                    return Err(msg);
                                }
                            }
                        }
                    }
                }
                let sys_bus = Connection::system().await.map_err(|e| e.to_string())?;
                BluezBackend::new(sys_bus, String::new())
                    .stop_charging()
                    .await?;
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
