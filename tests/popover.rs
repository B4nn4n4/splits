mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{PrivateBus, eventually};
use splits::popover::view;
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

#[test]
fn view_distinguishes_charging_low_and_missing_halves() {
    let mut state = keyboard();
    state.low_battery_threshold = 12;
    let v = view(&state);
    assert_eq!((v.left.fraction, v.left.percentage.as_str()), (0.53, "53%"));
    assert_eq!(v.left.status, "Charging · USB");
    assert_eq!(v.left.bar_class, Some("charging"));
    assert_eq!(v.left.status_class, Some("charging"));
    assert_eq!(v.right.status, "Low");
    assert_eq!(v.right.bar_class, Some("low"));
    assert_eq!(v.right.percentage_class, Some("low"));
    assert_eq!(v.right.status_class, None);
    assert!(v.notifications);
    assert_eq!(v.notification_subtitle, "Alert at or below 12%");

    state.left.power_source = Some("Qi".into());
    state.right.charging = Some(true);
    let v = view(&state);
    assert_eq!(v.left.status, "Qi");
    assert_eq!(v.left.bar_class, Some("charging-qi"));
    assert_eq!(v.left.status_class, Some("charging-qi"));
    assert_eq!(v.right.status, "Charging");
    assert_eq!(v.right.percentage_class, None);

    state.left.available = false;
    state.right.level = None;
    let v = view(&state);
    for row in [v.left, v.right] {
        assert_eq!(row.fraction, 0.0);
        assert_eq!(row.percentage, "—");
        assert_eq!(row.status, "Offline");
        assert_eq!(row.bar_class, Some("unavailable"));
    }
}

#[test]
fn header_and_controls_reflect_the_effective_policy_and_connection() {
    let mut state = keyboard();
    let v = view(&state);
    assert_eq!(v.title, "Hatsu");
    assert_eq!(v.subtitle, "BLE · CHARGING");
    let charger = v.charger.unwrap();
    assert!(!charger.limit_active);
    assert!(charger.can_stop);
    assert_eq!(charger.limit_subtitle, "Stop USB & Qi charging at 80%");

    state.model = Some("Angry Miao Hatsu".into());
    state.charger.limit80_effective = Some(true);
    state.charger.limit80_pending = Some(true);
    state.charger.can_stop = false;
    let v = view(&state);
    assert_eq!(v.title, "Angry Miao Hatsu");
    let charger = v.charger.unwrap();
    assert!(charger.limit_active);
    assert!(!charger.can_stop);
    assert_eq!(charger.limit_subtitle, "Saving to keyboard flash…");
    state.charger.limit80_capped = Some(true);
    let v = view(&state);
    assert_eq!(v.subtitle, "BLE · CHARGING · 80% CAP");
    assert_eq!(
        v.charger.unwrap().limit_subtitle,
        "Capped at 80% — replug to recharge"
    );

    state.charger.supported = false;
    assert_eq!(view(&state).subtitle, "BLE");
    assert!(view(&state).charger.is_none());
    state.charger.supported = true;
    state.connected = false;
    state.notifications_enabled = false;
    let v = view(&state);
    assert_eq!(v.title, "ZMK Keyboard");
    assert_eq!(v.subtitle, "DISCONNECTED");
    assert_eq!(v.left.status, "Offline");
    assert!(v.charger.is_none());
    assert!(!v.notifications);
}
