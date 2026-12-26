mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{PrivateBus, eventually};
use splits::protocol::{HalfBattery, HatsuChargerState, KeyboardState};
use splits::{BUS_NAME, OBJ_PATH};
use tokio::process::Command;
use tokio::time::timeout;
use zbus::Connection;

const LIMIT: Duration = Duration::from_secs(5);

fn keyboard() -> KeyboardState {
    KeyboardState {
        connected: true,
        name: Some("Hatsu".into()),
        transport: "ble".into(),
        left: HalfBattery {
            available: true,
            level: Some(53),
            charging: Some(true),
            ..Default::default()
        },
        right: HalfBattery {
            available: true,
            level: Some(12),
            ..Default::default()
        },
        charger: HatsuChargerState {
            supported: true,
            mode: Some("charging".into()),
            power_source: Some("USB".into()),
            limit80_effective: Some(false),
            can_stop: true,
            ..Default::default()
        },
        notifications_enabled: true,
        ..Default::default()
    }
}

#[derive(Clone, Default)]
struct FakeDaemon {
    refreshes: Arc<AtomicUsize>,
}

impl FakeDaemon {
    async fn serve(&self, bus: &PrivateBus) -> Connection {
        let conn = bus.connect().await;
        conn.object_server()
            .at(OBJ_PATH, self.clone())
            .await
            .unwrap();
        conn.request_name(BUS_NAME).await.unwrap();
        conn
    }
}

#[zbus::interface(name = "dev.b4nn4n4.Splits1")]
impl FakeDaemon {
    fn get_state(&self) -> String {
        serde_json::to_string(&keyboard()).unwrap()
    }

    fn refresh(&self) -> String {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        self.get_state()
    }
}

#[tokio::test]
#[ignore = "run via scripts/check-popover.sh in a private headless compositor"]
async fn second_activation_closes_cleanly() {
    let display = std::env::var("SPLITS_TEST_DISPLAY").expect("use scripts/check-popover.sh");
    let bus = PrivateBus::start();
    let daemon = FakeDaemon::default();
    let _server = daemon.serve(&bus).await;
    let mut ui = Command::new(env!("CARGO_BIN_EXE_splits-ui"));
    ui.env("WAYLAND_DISPLAY", &display)
        .env("DBUS_SESSION_BUS_ADDRESS", bus.address())
        .kill_on_drop(true);
    let mut first = ui.spawn().unwrap();
    eventually(
        "popover opened and requested a refresh",
        LIMIT,
        async || {
            assert!(first.try_wait().unwrap().is_none(), "popover exited early");
            daemon.refreshes.load(Ordering::SeqCst) != 0
        },
    )
    .await;

    if let Ok(path) = std::env::var("SPLITS_TEST_SCREENSHOT")
        && !path.is_empty()
    {
        // Allow the GTK state update and compositor frame to complete before capture.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            Command::new("grim")
                .env("WAYLAND_DISPLAY", display)
                .arg(path)
                .status()
                .await
                .unwrap()
                .success()
        );
    }

    assert!(
        timeout(LIMIT, ui.status())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let status = timeout(LIMIT, first.wait()).await.unwrap().unwrap();
    assert!(status.success(), "first popover exited with {status}");
}
