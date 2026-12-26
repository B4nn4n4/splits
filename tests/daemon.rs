mod common;

use std::time::Duration;

use common::bluez::{FakeBluez, Reply};
use common::{PrivateBus, TempDir, eventually};
use splits::daemon::{self, DaemonConfig};
use splits::icon::IconPalette;
use splits::protocol::{KeyboardState, ZMK_STUDIO_SERVICE_UUID};
use splits::usb::UsbRoots;
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};
use zbus::Connection;

fn config(usb_roots: UsbRoots) -> DaemonConfig {
    DaemonConfig {
        poll_interval: Duration::from_millis(200),
        low_threshold: 20,
        name_filter: String::new(),
        enable_tray: false,
        show_disconnected: false,
        notifications_enabled: true,
        icon_palette: IconPalette::default(),
        usb_roots,
        debug: false,
    }
}

async fn get_state(client: &Connection) -> Option<KeyboardState> {
    let reply = client
        .call_method(Some(BUS_NAME), OBJ_PATH, Some(IFACE_NAME), "GetState", &())
        .await
        .ok()?;
    serde_json::from_str(&reply.body().deserialize::<String>().ok()?).ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn publishes_the_keyboard_and_its_disconnect() {
    let session = PrivateBus::start();
    let system = PrivateBus::start();
    let dir = TempDir::new();
    let bluez = FakeBluez::start(&system).await;
    let keyboard = bluez.device("Corneish Zen", "AA:BB:CC:DD:EE:01").await;
    keyboard.service(ZMK_STUDIO_SERVICE_UUID).await;
    keyboard
        .characteristic(splits::protocol::BAS_LEVEL_UUID, Reply::Value(vec![42]))
        .await;

    let (session_bus, system_bus) = (session.connect().await, system.connect().await);
    let config = config(dir.empty_usb_roots());
    let daemon = tokio::spawn(async move {
        daemon::run(session_bus, Some(system_bus), config)
            .await
            .map_err(|err| err.to_string())
    });

    let client = session.connect().await;
    let limit = Duration::from_secs(5);
    eventually("left level 42", limit, async || {
        get_state(&client).await.is_some_and(|s| s.left.level == Some(42))
    })
    .await;
    keyboard.set_connected(false).await;
    eventually("disconnected", limit, async || {
        get_state(&client).await.is_some_and(|s| !s.connected)
    })
    .await;
    daemon.abort();
}
