use std::time::Duration;

use clap::Parser;
use zbus::Connection;

use splits::daemon::{self, DaemonConfig};
use splits::icon::IconPalette;
use splits::usb::UsbRoots;

#[derive(Parser, Debug)]
#[command(name = "splitsd", about = "Daemon for ZMK split keyboards")]
struct Args {
    #[arg(long, env = "SPLITS_POLL_INTERVAL", default_value_t = 10.0)]
    poll_interval: f64,

    #[arg(long, env = "SPLITS_LOW_THRESHOLD", default_value_t = 20)]
    low_threshold: u8,

    #[arg(long, env = "SPLITS_FILTER", default_value = "")]
    filter: String,

    /// Normal tray icon color as #rrggbb; offline halves use it dimmed (status colors are unaffected)
    #[arg(long, env = "SPLITS_ICON_COLOR", value_name = "#rrggbb")]
    icon_color: Option<IconPalette>,

    #[arg(long)]
    no_tray: bool,

    #[arg(long)]
    show_disconnected: bool,

    #[arg(long)]
    no_notifications: bool,

    #[arg(long)]
    debug: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let enable_tray = !args.no_tray && std::env::var("SPLITS_TRAY").ok().as_deref() != Some("0");
    let show_disconnected = args.show_disconnected
        || std::env::var("SPLITS_SHOW_DISCONNECTED").ok().as_deref() == Some("1");
    let notifications_enabled =
        !args.no_notifications && std::env::var("SPLITS_NOTIFICATIONS").ok().as_deref() != Some("0");

    let session_bus = Connection::session().await?;
    let system_bus = Connection::system().await.ok();
    let config = DaemonConfig {
        poll_interval: Duration::from_secs_f64(args.poll_interval.max(1.0)),
        low_threshold: args.low_threshold,
        name_filter: args.filter,
        enable_tray,
        show_disconnected,
        notifications_enabled,
        icon_palette: args.icon_color.unwrap_or_default(),
        usb_roots: UsbRoots::default(),
        debug: args.debug,
    };
    daemon::run(session_bus, system_bus, config).await
}
