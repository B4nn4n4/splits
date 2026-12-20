use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use serde_json::json;
use zbus::{Connection, MatchRule, MessageStream};

use splits::ble::BluezBackend;
use splits::protocol::{KeyboardState, format_waybar_payload, merge_keyboard_states};
use splits::usb::scan_usb_keyboards;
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

async fn direct_poll(filter: &str) -> KeyboardState {
    let ble_state = match Connection::system().await {
        Ok(sys_bus) => BluezBackend::new(sys_bus, filter.to_string()).poll().await,
        Err(_) => None,
    };
    let usb_state = scan_usb_keyboards(filter).into_iter().next();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .ok();
    merge_keyboard_states(ble_state, usb_state, true, 20, now)
}

async fn daemon_get_state(bus: &Connection) -> Result<String, zbus::Error> {
    let proxy = zbus::Proxy::new(bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await?;
    proxy.call("GetState", &()).await
}

fn emit_line(payload: &str, waybar: bool, show_disconnected: bool) {
    if waybar {
        if let Ok(st) = serde_json::from_str::<KeyboardState>(payload) {
            let wb = format_waybar_payload(&st, show_disconnected);
            println!("{}", serde_json::to_string(&wb).unwrap_or_default());
        }
    } else {
        println!("{payload}");
    }
    let _ = io::stdout().flush();
}

async fn cmd_watch(waybar: bool, show_disconnected: bool) -> Result<(), String> {
    let bus = Connection::session().await.map_err(|e| e.to_string())?;
    let initial = daemon_get_state(&bus).await.map_err(|e| e.to_string())?;
    emit_line(&initial, waybar, show_disconnected);

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(IFACE_NAME)
        .and_then(|b| b.member("StateChanged"))
        .map(|b| b.build())
        .map_err(|e| e.to_string())?;
    let mut stream = MessageStream::for_match_rule(rule, &bus, None)
        .await
        .map_err(|e| e.to_string())?;

    while let Some(Ok(msg)) = stream.next().await {
        if let Ok(payload) = msg.body().deserialize::<String>() {
            emit_line(&payload, waybar, show_disconnected);
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let res: Result<(), String> = match cli.cmd {
        Command::Status { pretty, filter } => {
            let json_str = match Connection::session().await {
                Ok(bus) => match daemon_get_state(&bus).await {
                    Ok(s) => s,
                    Err(_) => {
                        let st = direct_poll(&filter).await;
                        serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string())
                    }
                },
                Err(_) => {
                    let st = direct_poll(&filter).await;
                    serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string())
                }
            };
            if pretty {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json_str) {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&val).unwrap_or(json_str)
                    );
                } else {
                    println!("{json_str}");
                }
            } else {
                println!("{json_str}");
            }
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
                let st = match Connection::session().await {
                    Ok(bus) => match daemon_get_state(&bus).await {
                        Ok(s) => serde_json::from_str::<KeyboardState>(&s)
                            .unwrap_or_else(|_| KeyboardState::default()),
                        Err(_) => direct_poll(&filter).await,
                    },
                    Err(_) => direct_poll(&filter).await,
                };
                let wb = format_waybar_payload(&st, show_disconnected);
                println!("{}", serde_json::to_string(&wb).unwrap_or_default());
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
