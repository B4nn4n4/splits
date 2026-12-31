mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use common::bluez::{Attribute, FakeBluez, FakeDevice, Reply};
use common::usb::{UsbFixture, answer, stall, supply};
use common::{PrivateBus, TempDir, desktop, eventually};
use futures_util::StreamExt;
use splits::daemon::{self, DaemonConfig};
use splits::icon::IconPalette;
use splits::popover::{Action, run_worker};
use splits::protocol::{
    BAS_LEVEL_UUID, CPF_DESCRIPTOR_UUID, HATSU_CONTROL_UUID, KeyboardState, ZMK_STUDIO_SERVICE_UUID,
};
use splits::tray::{MENU_ID_NOTIFICATIONS, MENU_ID_REFRESH, MENU_PATH, SNI_PATH};
use splits::usb::UsbRoots;
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

const LIMIT: Duration = Duration::from_secs(3);

fn config(usb_roots: UsbRoots) -> DaemonConfig {
    DaemonConfig {
        poll_interval: Duration::from_secs(10),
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

struct Fixture {
    session: PrivateBus,
    system: PrivateBus,
    bluez: FakeBluez,
    config: DaemonConfig,
    dir: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let system = PrivateBus::start();
        let dir = TempDir::new();
        Self {
            session: PrivateBus::start(),
            bluez: FakeBluez::start(&system).await,
            system,
            config: config(dir.empty_usb_roots()),
            dir,
        }
    }

    async fn zen(&self, level: Reply) -> (FakeDevice, Arc<Attribute>) {
        let keyboard = self.bluez.device("Corneish Zen", "AA:BB:CC:DD:EE:01").await;
        keyboard.service(ZMK_STUDIO_SERVICE_UUID).await;
        let level = keyboard.characteristic(BAS_LEVEL_UUID, level).await;
        (keyboard, level)
    }

    async fn hatsu(&self) -> Arc<Attribute> {
        let keyboard = self.bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
        keyboard
            .characteristic(HATSU_CONTROL_UUID, control_value(5, 1, 0x04))
            .await
    }

    async fn start(&self) -> Proxy<'static> {
        let session = self.session.connect().await;
        let system = self.system.connect().await;
        let config = self.config.clone();
        tokio::spawn(async move {
            daemon::run(session, Some(system), config).await.unwrap();
        });
        let api = Proxy::new(
            &self.session.connect().await,
            BUS_NAME,
            OBJ_PATH,
            IFACE_NAME,
        )
        .await
        .unwrap();
        eventually("daemon API", LIMIT, async || {
            api.call::<_, _, String>("GetState", &()).await.is_ok()
        })
        .await;
        api
    }
}

fn decode(json: String) -> KeyboardState {
    serde_json::from_str(&json).unwrap()
}

async fn get_state(api: &Proxy<'_>) -> KeyboardState {
    decode(
        timeout(LIMIT, api.call("GetState", &()))
            .await
            .unwrap()
            .unwrap(),
    )
}

async fn refresh(api: &Proxy<'_>) -> KeyboardState {
    decode(
        timeout(LIMIT, api.call("Refresh", &()))
            .await
            .unwrap()
            .unwrap(),
    )
}

async fn wait_for_level(api: &Proxy<'_>, level: u8) {
    eventually(&format!("left level {level}"), LIMIT, async || {
        get_state(api).await.left.level == Some(level)
    })
    .await;
}

async fn property_change(
    bus: &Connection,
    path: &str,
    interface: &str,
    changed: HashMap<&str, Value<'_>>,
    invalidated: &[&str],
) {
    bus.emit_signal(
        None::<&str>,
        path,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &(interface, changed, invalidated),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn publishes_the_keyboard_and_its_disconnect() {
    let f = Fixture::new().await;
    let (keyboard, _) = f.zen(Reply::Value(vec![42])).await;
    let api = f.start().await;
    wait_for_level(&api, 42).await;
    keyboard.set_connected(false).await;
    eventually("disconnected", LIMIT, async || {
        !get_state(&api).await.connected
    })
    .await;
    keyboard.set_connected(true).await;
    wait_for_level(&api, 42).await;
}

#[tokio::test]
async fn gatt_read_signals_do_not_trigger_more_reads() {
    let f = Fixture::new().await;
    let (keyboard, level) = f.zen(Reply::Value(vec![42])).await;
    let descriptor = keyboard
        .descriptor(
            &level,
            CPF_DESCRIPTOR_UUID,
            Reply::Value(vec![4, 0, 0xad, 0x27, 1, 0, 0]),
        )
        .await;
    // The client only needs descriptors to disambiguate multiple BAS instances.
    let right = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![61]))
        .await;
    keyboard
        .descriptor(
            &right,
            CPF_DESCRIPTOR_UUID,
            Reply::Value(vec![4, 0, 0xad, 0x27, 1, 1, 0]),
        )
        .await;
    let api = f.start().await;
    wait_for_level(&api, 42).await;
    assert_eq!(refresh(&api).await.right.level, Some(61));
    // Allow two 500 ms wakeups, well short of the regular poll interval.
    sleep(Duration::from_millis(1300)).await;
    assert_eq!((level.reads(), descriptor.reads()), (2, 2));
}

#[tokio::test]
async fn other_devices_do_not_make_the_daemon_read_the_keyboard() {
    let f = Fixture::new().await;
    let phone = f.bluez.device("Phone", "AA:BB:CC:DD:EE:03").await;
    let (keyboard, level) = f.zen(Reply::Error("unavailable")).await;
    keyboard.battery(52).await;
    let api = f.start().await;
    wait_for_level(&api, 52).await;
    property_change(
        &f.bluez.connection,
        &phone.path,
        "org.bluez.Device1",
        HashMap::from([("RSSI", Value::from(-72i16))]),
        &[],
    )
    .await;
    // Phones and headphones report their own battery all day.
    property_change(
        &f.bluez.connection,
        &phone.path,
        "org.bluez.Battery1",
        HashMap::from([("Percentage", Value::from(51u8))]),
        &[],
    )
    .await;
    sleep(Duration::from_millis(850)).await;
    assert_eq!(level.reads(), 1);
}

#[tokio::test]
async fn strangers_found_and_dropped_by_a_scan_do_not_poll_the_keyboard() {
    let f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Value(vec![52])).await;
    let api = f.start().await;
    wait_for_level(&api, 52).await;
    // BlueZ announces every advertiser in range during a scan, then forgets it.
    let stranger = ObjectPath::from_static_str_unchecked("/org/bluez/hci0/dev_11_22_33_44_55_66");
    let device = HashMap::from([
        ("Connected", Value::from(false)),
        ("RSSI", Value::from(-80i16)),
    ]);
    let added = HashMap::from([
        ("org.freedesktop.DBus.Properties", HashMap::new()),
        ("org.bluez.Device1", device),
    ]);
    let removed = ["org.freedesktop.DBus.Properties", "org.bluez.Device1"];
    let manager = "org.freedesktop.DBus.ObjectManager";
    let bus = &f.bluez.connection;
    bus.emit_signal(
        None::<&str>,
        "/",
        manager,
        "InterfacesAdded",
        &(&stranger, added),
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(850)).await;
    assert_eq!(level.reads(), 1, "polled for a new stranger");
    bus.emit_signal(
        None::<&str>,
        "/",
        manager,
        "InterfacesRemoved",
        &(&stranger, removed.as_slice()),
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(850)).await;
    assert_eq!(level.reads(), 1, "polled for a forgotten stranger");
}

#[tokio::test]
async fn usb_levels_come_from_the_keyboard_that_is_on_bluetooth() {
    let mut f = Fixture::new().await;
    let usb = UsbFixture::new();
    let zen = usb.interface(&usb.keyboard(1, "Corneish Zen"), 1, 0);
    supply(&zen, "left", "92", "Discharging");
    let hatsu = usb.interface(&usb.keyboard(2, "Hatsu Left"), 1, 1);
    supply(&hatsu, "left", "27", "Charging");
    f.config.usb_roots = usb.roots.clone();
    f.hatsu().await;
    let api = f.start().await;
    wait_for_level(&api, 27).await;
    let state = get_state(&api).await;
    assert_eq!(state.transport, "usb+ble");
    assert_eq!(state.model.as_deref(), Some("Hatsu"));
    assert!(state.charger.supported);
}

#[tokio::test]
async fn discovers_new_objects_and_repolls_on_relevant_property_changes() {
    let f = Fixture::new().await;
    let api = f.start().await;
    assert!(!refresh(&api).await.connected);
    let (keyboard, level) = f.zen(Reply::Value(vec![45])).await;
    wait_for_level(&api, 45).await;
    level.set_read(Reply::Value(vec![46]));
    property_change(
        &f.bluez.connection,
        &keyboard.path,
        "org.bluez.Device1",
        HashMap::from([("ServicesResolved", Value::from(true))]),
        &[],
    )
    .await;
    wait_for_level(&api, 46).await;
    level.set_read(Reply::Value(vec![47]));
    property_change(
        &f.bluez.connection,
        &keyboard.path,
        "org.bluez.Battery1",
        HashMap::from([("Percentage", Value::from(47u8))]),
        &[],
    )
    .await;
    wait_for_level(&api, 47).await;
    level.set_read(Reply::Value(vec![48]));
    property_change(
        &f.bluez.connection,
        "/org/bluez/hci0",
        "org.bluez.Adapter1",
        HashMap::new(),
        &["Powered"],
    )
    .await;
    wait_for_level(&api, 48).await;
    level.set_read(Reply::Value(vec![49]));
    f.bluez
        .connection
        .emit_signal(
            None::<&str>,
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "InterfacesRemoved",
            &(
                ObjectPath::try_from(keyboard.path.as_str()).unwrap(),
                ["org.bluez.Battery1"].as_slice(),
            ),
        )
        .await
        .unwrap();
    wait_for_level(&api, 49).await;
}

#[tokio::test]
async fn notices_bluez_exit_and_return_without_device_signals() {
    let f = Fixture::new().await;
    f.zen(Reply::Value(vec![55])).await;
    let api = f.start().await;
    wait_for_level(&api, 55).await;
    f.bluez.connection.release_name("org.bluez").await.unwrap();
    eventually("BlueZ gone", LIMIT, async || {
        !get_state(&api).await.connected
    })
    .await;
    f.bluez.connection.request_name("org.bluez").await.unwrap();
    wait_for_level(&api, 55).await;
}

async fn next_state(changes: &mut zbus::proxy::SignalStream<'_>) -> KeyboardState {
    let signal = timeout(LIMIT, changes.next()).await.unwrap().unwrap();
    decode(signal.body().deserialize().unwrap())
}

#[tokio::test]
async fn enabling_alerts_while_already_low_notifies_once() {
    let mut f = Fixture::new().await;
    f.config.notifications_enabled = false;
    f.zen(Reply::Value(vec![9])).await;
    let mut notifications = desktop::notifications(&f.session, false).await;
    let api = f.start().await;
    wait_for_level(&api, 9).await;
    assert!(!get_state(&api).await.notifications_enabled);
    assert!(notifications.calls.try_recv().is_err());

    let mut changes = api.receive_signal("StateChanged").await.unwrap();
    assert!(
        api.call::<_, _, bool>("SetNotifications", &(true,))
            .await
            .unwrap()
    );
    assert!(next_state(&mut changes).await.notifications_enabled);
    assert!(refresh(&api).await.notifications_enabled);
    let alert = notifications.next().await;
    assert!(alert.summary.contains("Left battery low (9%)"));
    assert!(alert.body.contains("left"));
    assert_eq!(alert.urgency, 2);

    refresh(&api).await;
    assert!(notifications.calls.try_recv().is_err());
    assert!(
        timeout(Duration::from_millis(100), changes.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stalled_notification_does_not_hold_up_other_polls() {
    let f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Value(vec![40])).await;
    let mut notifications = desktop::notifications(&f.session, true).await;
    let api = f.start().await;
    wait_for_level(&api, 40).await;

    level.set_read(Reply::Value(vec![16]));
    let other = api.clone();
    let first = tokio::spawn(async move { refresh(&other).await });
    assert_eq!(notifications.next().await.urgency, 1);
    assert_eq!(get_state(&api).await.left.level, Some(16));

    level.set_read(Reply::Value(vec![43]));
    let fresh = timeout(Duration::from_millis(500), refresh(&api))
        .await
        .expect("Refresh blocked by Notify");
    assert_eq!(fresh.left.level, Some(43));
    first.await.unwrap();
}

#[tokio::test]
async fn changing_notifications_during_a_read_survives_the_poll() {
    let f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Value(vec![40])).await;
    let api = f.start().await;
    wait_for_level(&api, 40).await;

    level.set_read(Reply::Hang);
    let other = api.clone();
    let pending = tokio::spawn(async move { refresh(&other).await });
    eventually("blocked read", LIMIT, async || level.reads() >= 2).await;
    let enabled: bool = timeout(
        Duration::from_millis(500),
        api.call("SetNotifications", &(false,)),
    )
    .await
    .expect("setting blocked by a poll")
    .unwrap();
    assert!(!enabled);
    assert!(!get_state(&api).await.notifications_enabled);
    f.bluez.connection.clone().close().await.unwrap();
    assert!(!pending.await.unwrap().notifications_enabled);
    assert!(!get_state(&api).await.notifications_enabled);
}

fn control_value(mode: u8, seconds: u16, flags: u8) -> Reply {
    let mut bytes = vec![0; 22];
    bytes[0] = mode;
    bytes[16..18].copy_from_slice(&seconds.to_le_bytes());
    bytes[19] = 1; // valid
    bytes[20] = 1; // VBUS
    bytes[21] = flags;
    Reply::Value(bytes)
}

async fn wait_for_hatsu(api: &Proxy<'_>) {
    eventually("Hatsu charging", LIMIT, async || {
        get_state(api).await.charger.can_stop
    })
    .await;
}

async fn two_keyboards(
    f: &Fixture,
) -> (Proxy<'static>, FakeDevice, Arc<Attribute>, Arc<Attribute>) {
    let hatsu = async |address: &str, level| {
        let device = f.bluez.device("Hatsu Left", address).await;
        device.battery(level).await;
        let control = device
            .characteristic(HATSU_CONTROL_UUID, control_value(5, 1, 0x04))
            .await;
        (device, control)
    };
    let (first, original) = hatsu("AA:BB:CC:DD:EE:01", 65).await;
    let (_, other) = hatsu("AA:BB:CC:DD:EE:02", 32).await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    assert_eq!(
        get_state(&api).await.ble_address.as_deref(),
        Some("AA:BB:CC:DD:EE:01")
    );
    (api, first, original, other)
}

#[tokio::test]
async fn charge_commands_never_follow_a_disconnect_to_another_keyboard() {
    for method in ["StopCharging", "SetChargeLimit"] {
        let f = Fixture::new().await;
        let (api, first, original, other) = two_keyboards(&f).await;

        // Act before the daemon processes the disconnect signal.
        first.set_connected(false).await;
        let result = if method == "SetChargeLimit" {
            api.call::<_, _, String>(method, &("on",)).await
        } else {
            api.call::<_, _, String>(method, &()).await
        };
        assert!(
            original.writes().is_empty(),
            "{method} reached a stale handle"
        );
        assert!(
            other.writes().is_empty(),
            "{method} reached the other keyboard"
        );
        assert!(
            matches!(result, Err(zbus::Error::MethodError(..))),
            "{result:?}"
        );
        assert_eq!(
            get_state(&api).await.ble_address.as_deref(),
            Some("AA:BB:CC:DD:EE:02")
        );
    }
}

#[tokio::test]
async fn stale_popover_clicks_after_refresh_never_write_to_the_replacement() {
    let f = Fixture::new().await;
    let (api, first, original, other) = two_keyboards(&f).await;
    let (updates, mut states) = mpsc::unbounded_channel();
    let (actions, clicks) = mpsc::unbounded_channel();
    let bus = f.session.connect().await;
    let worker = tokio::spawn(async move { run_worker(&bus, updates, clicks).await });
    let shown = timeout(LIMIT, states.recv()).await.unwrap().unwrap();
    assert_eq!(
        shown.state.as_ref().unwrap().ble_address.as_deref(),
        Some("AA:BB:CC:DD:EE:01")
    );

    // Leave the new update in GTK's queue until after clicking the old controls.
    first.set_connected(false).await;
    assert_eq!(
        refresh(&api).await.ble_address.as_deref(),
        Some("AA:BB:CC:DD:EE:02")
    );
    for action in [Action::SetLimit(true), Action::StopCharging] {
        actions.send((shown.target(), action)).unwrap();
    }
    // The worker handles clicks serially. Wait for both replies.
    drop(actions);
    timeout(LIMIT, worker).await.unwrap().unwrap().unwrap();
    assert!(original.writes().is_empty());
    assert!(
        other.writes().is_empty(),
        "stale writes: {:?}",
        other.writes()
    );
    let mut warnings = Vec::new();
    while let Ok(update) = states.try_recv() {
        if let Some(warning) = update.warning {
            warnings.push(warning);
        }
    }
    assert_eq!(warnings.len(), 2);
    assert!(warnings.iter().all(|w| w.contains("Keyboard changed")));
}

enum ChargerPress {
    Stop,
    Limit,
    Space,
    RepeatedSpace,
}

async fn held_charger_click(gesture: ChargerPress) {
    use tokio::process::Command;

    let display = std::env::var("SPLITS_TEST_DISPLAY").expect("use scripts/check-popover.sh");
    let xdisplay = std::env::var("SPLITS_TEST_XDISPLAY").expect("use scripts/check-popover.sh");
    let input = async |args: &[&str]| {
        let status = Command::new("xdotool")
            .env("DISPLAY", &xdisplay)
            .args(args)
            .status()
            .await
            .unwrap();
        assert!(status.success(), "xdotool {args:?}");
    };
    let capture = async |region: &str| {
        let frame = Command::new("grim")
            .env("WAYLAND_DISPLAY", &display)
            .args(["-g", region, "-t", "ppm", "-"])
            .output()
            .await
            .unwrap();
        assert!(frame.status.success());
        frame.stdout
    };
    let f = Fixture::new().await;
    let (api, first, original, other) = two_keyboards(&f).await;
    let reads = original.reads();
    let mut ui = Command::new(env!("CARGO_BIN_EXE_splits-ui"))
        .env("WAYLAND_DISPLAY", &display)
        .env("DBUS_SESSION_BUS_ADDRESS", f.session.address())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    eventually("popover refresh", LIMIT, async || original.reads() > reads).await;
    sleep(Duration::from_millis(300)).await;
    let (press, release): (&[&str], &[&str]) = match gesture {
        ChargerPress::Stop => (
            &["mousemove", "1072", "219", "mousedown", "1"],
            &["mouseup", "1"],
        ),
        ChargerPress::Limit => (
            &["mousemove", "1227", "175", "mousedown", "1"],
            &["mouseup", "1"],
        ),
        ChargerPress::Space | ChargerPress::RepeatedSpace => {
            // Start on the limit switch, where GTK also puts focus after
            // replacing the controls. Tab moves to Stop Charging.
            input(&["key", "Tab"]).await;
            (&["key", "Tab", "keydown", "space"], &["keyup", "space"])
        }
    };
    // The daemon can already show B before GTK processes the update. Watch
    // the battery row (65% on A, 32% on B), away from the pointer.
    let battery = "905,90 345x40";
    let before = capture(battery).await;
    input(press).await;
    sleep(Duration::from_millis(50)).await;
    first.set_connected(false).await;
    // Refresh immediately, before GTK's keyboard activation timeout.
    assert_eq!(
        refresh(&api).await.ble_address.as_deref(),
        Some("AA:BB:CC:DD:EE:02")
    );
    eventually("GTK displayed B", LIMIT, async || {
        capture(battery).await != before
    })
    .await;
    if matches!(gesture, ChargerPress::RepeatedSpace) {
        // Hold beyond Sway's 600 ms repeat delay, after GTK moves focus.
        sleep(Duration::from_millis(950)).await;
    }
    input(release).await;
    // Allow the switch animation and the daemon's debounced poll to finish.
    sleep(Duration::from_millis(600)).await;
    assert!(original.writes().is_empty());
    assert!(
        other.writes().is_empty(),
        "stale writes: {:?}",
        other.writes()
    );

    // Prove the input reached the control. A fresh press on B must survive
    // a refresh of the same keyboard, here a change to the alerts switch.
    let alerts = "1190,260 65x40";
    let before = capture(alerts).await;
    input(press).await;
    api.call::<_, _, bool>("SetNotifications", &(false,))
        .await
        .unwrap();
    eventually("GTK updated alerts", LIMIT, async || {
        capture(alerts).await != before
    })
    .await;
    let (expected, readback): (&[u8], _) = match gesture {
        ChargerPress::Limit => (b"limit:\x01", control_value(5, 2, 0x03)),
        _ => (b"stop", control_value(6, 2, 0x04)),
    };
    other.set_read(readback);
    input(release).await;
    eventually("readback after a fresh click on B", LIMIT, async || {
        get_state(&api).await.charger.seconds == Some(2)
    })
    .await;
    assert_eq!(other.writes(), [expected]);
    ui.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "run via scripts/check-popover.sh in a private headless compositor"]
async fn gtk_held_stop_does_not_follow_the_keyboard() {
    held_charger_click(ChargerPress::Stop).await;
}

#[tokio::test]
#[ignore = "run via scripts/check-popover.sh in a private headless compositor"]
async fn gtk_held_space_on_stop_does_not_follow_the_keyboard() {
    held_charger_click(ChargerPress::Space).await;
}

#[tokio::test]
#[ignore = "run via scripts/check-popover.sh in a private headless compositor"]
async fn gtk_held_space_does_not_repeat_on_the_replacement() {
    held_charger_click(ChargerPress::RepeatedSpace).await;
}

#[tokio::test]
#[ignore = "run via scripts/check-popover.sh in a private headless compositor"]
async fn gtk_held_limit_does_not_follow_the_keyboard() {
    held_charger_click(ChargerPress::Limit).await;
}

async fn charger_items(menu: &Proxy<'_>) -> (i32, i32) {
    let (_, (_, _, children)) = layout(menu).await;
    let items = children
        .into_iter()
        .map(|child| MenuItem::try_from(child).unwrap());
    let ids: HashMap<_, _> = items
        .filter_map(|(id, mut props, _)| {
            Some((String::try_from(props.remove("label")?).unwrap(), id))
        })
        .collect();
    (ids["80% Charge Limit"], ids["Stop Charging"])
}

#[tokio::test]
async fn stale_tray_clicks_after_refresh_never_write_to_the_replacement() {
    let mut f = Fixture::new().await;
    f.config.enable_tray = true;
    let (api, first, original, other) = two_keyboards(&f).await;
    let menu = menu(&api).await;
    let (limit, stop) = charger_items(&menu).await;
    first.set_connected(false).await;
    assert_eq!(
        refresh(&api).await.ble_address.as_deref(),
        Some("AA:BB:CC:DD:EE:02")
    );
    // A second host can already have fetched the replacement's layout.
    let (new_limit, new_stop) = charger_items(&menu).await;
    click(&menu, stop).await;
    let events =
        [limit, stop, MENU_ID_NOTIFICATIONS].map(|id| (id, "clicked", Value::from(0), 0u32));
    let missing: Vec<i32> = menu
        .call("EventGroup", &(events.as_slice(),))
        .await
        .unwrap();
    eventually("notification toggle", LIMIT, async || {
        !get_state(&api).await.notifications_enabled
    })
    .await;
    assert!(original.writes().is_empty());
    assert!(
        other.writes().is_empty(),
        "stale writes: {:?}",
        other.writes()
    );
    assert_eq!(missing, [limit, stop]);
    assert_ne!(limit, new_limit);
    assert_ne!(stop, new_stop);

    click(&menu, new_stop).await;
    eventually("stop on the new layout", LIMIT, async || {
        !other.writes().is_empty()
    })
    .await;
    assert_eq!(other.writes(), [b"stop"]);
}

#[tokio::test]
async fn targeted_charger_commands_survive_updates_to_the_same_keyboard() {
    let f = Fixture::new().await;
    let control = f.hatsu().await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    let target = get_state(&api).await.charger_target.unwrap();
    control.set_read(control_value(5, 2, 0x04));
    assert_eq!(refresh(&api).await.charger_target, Some(target));

    control.set_read(control_value(5, 3, 0x03));
    api.call::<_, _, String>("SetChargeLimitFor", &(target, "on"))
        .await
        .unwrap();
    api.call::<_, _, String>("StopChargingFor", &(target,))
        .await
        .unwrap();
    assert_eq!(control.writes(), [b"limit:\x01".to_vec(), b"stop".to_vec()]);
}

#[tokio::test]
async fn charge_commands_publish_readback_and_return_it() {
    let f = Fixture::new().await;
    let control = f.hatsu().await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    let mut changes = api.receive_signal("StateChanged").await.unwrap();

    control.set_read(control_value(5, 2, 0x03)); // limit on
    let limited = decode(api.call("SetChargeLimit", &("on",)).await.unwrap());
    assert_eq!(limited.charger.limit80_effective, Some(true));
    assert_eq!(limited, next_state(&mut changes).await);
    assert_eq!(limited, get_state(&api).await);

    control.set_read(control_value(6, 0, 0x03)); // stopping
    let stopped = decode(api.call("StopCharging", &()).await.unwrap());
    assert_eq!(stopped.charger.mode.as_deref(), Some("stopping"));
    assert_eq!(stopped, next_state(&mut changes).await);
    assert_eq!(stopped, get_state(&api).await);
    assert_eq!(control.writes(), [b"limit:\x01".to_vec(), b"stop".to_vec()]);
}

#[tokio::test]
async fn concurrent_limit_changes_send_only_one_write() {
    // Race the second command against both the preflight and the confirmation read.
    for read in [1, 2] {
        let f = Fixture::new().await;
        let control = f.hatsu().await;
        let api = f.start().await;
        wait_for_hatsu(&api).await;
        let before = control.reads();
        control.set_read_delay(Duration::from_millis(150));
        control.queue_reads([control_value(5, 1, 0x04), control_value(5, 2, 0x03)]);

        let on = api.call("SetChargeLimit", &("on",));
        let off = async {
            eventually("policy read", LIMIT, async || {
                control.reads() >= before + read
            })
            .await;
            api.call::<_, _, String>("SetChargeLimit", &("off",)).await
        };
        let (on, off) = tokio::join!(on, off);
        let state = decode(on.unwrap());
        assert_eq!(control.writes(), [b"limit:\x01"], "during read {read}");
        assert_eq!(state.charger.limit80_effective, Some(true));
        let err = off.unwrap_err();
        assert!(err.to_string().contains("pending"), "{err}");
    }
}

#[tokio::test]
async fn failed_limit_save_reports_the_error_and_updates_state() {
    let f = Fixture::new().await;
    let control = f.hatsu().await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    let mut changes = api.receive_signal("StateChanged").await.unwrap();

    control.set_read(control_value(5, 4, 0x24)); // save failed, still off
    let err = api
        .call::<_, _, String>("SetChargeLimit", &("on",))
        .await
        .unwrap_err();
    assert!(matches!(err, zbus::Error::MethodError(..)), "{err}");
    let state = get_state(&api).await;
    assert_eq!(state.charger.limit80_save_error, Some(true));
    assert_eq!(state.charger.limit80_effective, Some(false));
    assert_eq!(next_state(&mut changes).await, state);
}

#[tokio::test]
async fn failed_stop_reports_the_error_and_updates_state() {
    let f = Fixture::new().await;
    let control = f.hatsu().await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    let mut changes = api.receive_signal("StateChanged").await.unwrap();

    control.set_write(Reply::Error("Not Authorized"));
    control.set_read(control_value(7, 0, 0x04)); // already done
    let err = api
        .call::<_, _, String>("StopCharging", &())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Not Authorized"), "{err}");
    let state = get_state(&api).await;
    assert_eq!(state.charger.mode.as_deref(), Some("done"));
    assert!(!state.charger.can_stop);
    assert_eq!(next_state(&mut changes).await, state);
}

async fn menu(api: &Proxy<'_>) -> Proxy<'static> {
    Proxy::new(
        api.connection(),
        BUS_NAME,
        MENU_PATH,
        "com.canonical.dbusmenu",
    )
    .await
    .unwrap()
}

async fn tray(api: &Proxy<'_>) -> Proxy<'static> {
    Proxy::new(
        api.connection(),
        BUS_NAME,
        SNI_PATH,
        "org.kde.StatusNotifierItem",
    )
    .await
    .unwrap()
}

async fn click(menu: &Proxy<'_>, id: i32) {
    menu.call::<_, _, ()>("Event", &(id, "clicked", Value::from(0), 0u32))
        .await
        .unwrap();
}

#[tokio::test]
async fn tray_refresh_and_menu_commands_reach_the_daemon() {
    let mut f = Fixture::new().await;
    f.config.enable_tray = true;
    let control = f.hatsu().await;
    let mut notifications = desktop::notifications(&f.session, false).await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    let menu = menu(&api).await;
    let mut changes = api.receive_signal("StateChanged").await.unwrap();

    control.set_read(control_value(5, 2, 0x04));
    tray(&api)
        .await
        .call::<_, _, ()>("SecondaryActivate", &(0, 0))
        .await
        .unwrap();
    assert_eq!(next_state(&mut changes).await.charger.seconds, Some(2));

    control.set_read(control_value(5, 3, 0x04));
    click(&menu, MENU_ID_REFRESH).await;
    assert_eq!(next_state(&mut changes).await.charger.seconds, Some(3));

    click(&menu, MENU_ID_NOTIFICATIONS).await;
    assert!(!next_state(&mut changes).await.notifications_enabled);
    assert!(!get_state(&api).await.notifications_enabled);

    let (limit, stop) = charger_items(&menu).await;
    for (flags, on) in [(0x03, true), (0x04, false)] {
        control.set_read(control_value(5, 4, flags));
        click(&menu, limit).await;
        assert_eq!(
            next_state(&mut changes).await.charger.limit80_effective,
            Some(on)
        );
    }

    control.set_write(Reply::Error("Rejected"));
    click(&menu, stop).await;
    let failure = notifications.next().await;
    assert!(failure.summary.contains("action failed"));
    assert!(failure.body.contains("Rejected"));
    assert_eq!(
        control.writes(),
        [
            b"limit:\x01".to_vec(),
            b"limit:\x02".to_vec(),
            b"stop".to_vec()
        ]
    );
}

#[tokio::test]
async fn tray_announces_a_new_keyboard_title() {
    let mut f = Fixture::new().await;
    f.config.enable_tray = true;
    f.zen(Reply::Value(vec![68])).await;
    let api = f.start().await;
    wait_for_level(&api, 68).await;
    let tray = tray(&api).await;
    let mut titles = tray.receive_signal("NewTitle").await.unwrap();
    f.hatsu().await;
    wait_for_hatsu(&api).await;
    timeout(Duration::from_secs(1), titles.next())
        .await
        .expect("missing NewTitle")
        .unwrap();
    assert_eq!(tray.get_property::<String>("Title").await.unwrap(), "Hatsu");
}

type MenuItem = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

async fn layout(menu: &Proxy<'_>) -> (u32, MenuItem) {
    menu.call("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
        .await
        .unwrap()
}

#[tokio::test]
async fn elapsed_seconds_reach_clients_without_invalidating_the_menu() {
    let mut f = Fixture::new().await;
    f.config.enable_tray = true;
    let control = f.hatsu().await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    let menu = menu(&api).await;
    let mut changes = api.receive_signal("StateChanged").await.unwrap();
    let mut layouts = menu.receive_signal("LayoutUpdated").await.unwrap();
    let (rev, items) = layout(&menu).await;

    control.set_read(control_value(5, 11, 0x04));
    refresh(&api).await;
    assert_eq!(next_state(&mut changes).await.charger.seconds, Some(11));
    let (next_rev, next_items) = layout(&menu).await;
    assert_eq!(items, next_items);
    assert_eq!(rev, next_rev);

    control.set_read(control_value(7, 0, 0x04));
    refresh(&api).await;
    let update = timeout(LIMIT, layouts.next()).await.unwrap().unwrap();
    let (published, parent): (u32, i32) = update.body().deserialize().unwrap();
    let (new_rev, new_items) = layout(&menu).await;
    assert_ne!(items, new_items);
    assert!(new_rev > rev);
    assert_eq!((published, parent), (new_rev, 0));
}

#[tokio::test]
async fn startup_serves_the_tray_and_cached_state_while_bluez_is_stuck() {
    let mut f = Fixture::new().await;
    f.config.enable_tray = true;
    f.config.show_disconnected = true;
    let (_, level) = f.zen(Reply::Hang).await;
    let mut watcher = desktop::watcher(&f.session, false).await;
    let api = f.start().await;
    eventually("blocked initial read", LIMIT, async || level.reads() > 0).await;
    let state = timeout(Duration::from_millis(500), get_state(&api))
        .await
        .unwrap();
    assert!(!state.connected);
    assert_eq!(state.updated_at, None);
    let name = watcher.next().await;
    let item = Proxy::new(
        api.connection(),
        name,
        SNI_PATH,
        "org.kde.StatusNotifierItem",
    )
    .await
    .unwrap();
    assert_eq!(
        item.get_property::<String>("Status").await.unwrap(),
        "Active"
    );
    click(&menu(&api).await, MENU_ID_NOTIFICATIONS).await;
    eventually("responsive tray", LIMIT, async || {
        !get_state(&api).await.notifications_enabled
    })
    .await;
}

#[tokio::test]
async fn stuck_tray_watcher_does_not_block_commands_or_reregistration() {
    let mut f = Fixture::new().await;
    f.config.enable_tray = true;
    let mut stuck = desktop::watcher(&f.session, true).await;
    let api = f.start().await;
    let name = stuck.next().await;
    click(&menu(&api).await, MENU_ID_NOTIFICATIONS).await;
    eventually(
        "tray command during registration",
        Duration::from_millis(500),
        async || !get_state(&api).await.notifications_enabled,
    )
    .await;
    stuck
        .connection
        .release_name("org.kde.StatusNotifierWatcher")
        .await
        .unwrap();
    let mut replacement = desktop::watcher(&f.session, false).await;
    assert_eq!(replacement.next().await, name);
}

#[tokio::test]
async fn ctrl_c_during_initial_poll_shuts_down_cleanly() {
    // Deliver SIGINT only to a child running this one test, never to the test suite.
    if let Ok(address) = std::env::var("SPLITS_TEST_SESSION") {
        let session = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let system_address = std::env::var("SPLITS_TEST_SYSTEM").unwrap();
        let system = zbus::connection::Builder::address(system_address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let usb = std::path::PathBuf::from(std::env::var_os("SPLITS_TEST_USB").unwrap());
        let mut config = config(UsbRoots {
            sys_hidraw: usb.join("sys/class/hidraw"),
            dev: usb.join("dev"),
        });
        config.enable_tray = true;
        daemon::run(session, Some(system), config).await.unwrap();
        return;
    }
    let f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Hang).await;
    let usb = UsbFixture::new();
    let half = usb.interface(&usb.keyboard(1, "Corneish Zen"), 1, 0);
    stall(&supply(&half, "left", "92", "Discharging").join("capacity"));
    // Only the stub next to this copy of the test executable can be launched.
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let bin = f.dir.path();
    let exe = bin.join("daemon-test");
    let source = std::env::current_exe().unwrap();
    if fs::hard_link(&source, &exe).is_err() {
        fs::copy(source, &exe).unwrap();
    }
    let stub = bin.join("splits-ui");
    fs::write(&stub, "#!/bin/sh\necho open >> opened\n").unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = tokio::process::Command::new(exe);
    command
        .current_dir(bin)
        .stdout(std::process::Stdio::null())
        .env("PATH", bin)
        .args(["--exact", "ctrl_c_during_initial_poll_shuts_down_cleanly"])
        .env("SPLITS_TEST_SESSION", f.session.address())
        .env("SPLITS_TEST_SYSTEM", f.system.address())
        .env("SPLITS_TEST_USB", usb.dir.path())
        .kill_on_drop(true);
    let mut child = None;
    eventually("daemon process", LIMIT, async || {
        // A process that another test starts can briefly hold the copy open for writing.
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {}
            other => child = Some(other.unwrap()),
        }
        child.is_some()
    })
    .await;
    let mut child = child.unwrap();
    eventually("child's blocked initial read", LIMIT, async || {
        level.reads() > 0
    })
    .await;
    let api = Proxy::new(&f.session.connect().await, BUS_NAME, OBJ_PATH, IFACE_NAME)
        .await
        .unwrap();
    tray(&api)
        .await
        .call::<_, _, ()>("Activate", &(0, 0))
        .await
        .unwrap();
    click(&menu(&api).await, splits::tray::MENU_ID_OPEN).await;
    eventually("both popover commands", LIMIT, async || {
        fs::read_to_string(bin.join("opened")).is_ok_and(|s| s.lines().count() == 2)
    })
    .await;
    let pid = child.id().unwrap() as libc::pid_t;
    // SAFETY: the target is our own unreaped child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let status = timeout(Duration::from_secs(1), child.wait())
        .await
        .expect("SIGINT ignored")
        .unwrap();
    assert!(status.success(), "daemon failed to handle SIGINT: {status}");
}

#[tokio::test]
async fn refresh_recovers_after_a_stalled_bluez_read() {
    let f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Value(vec![56])).await;
    let api = f.start().await;
    wait_for_level(&api, 56).await;

    level.set_read(Reply::Hang);
    let other = api.clone();
    let pending = tokio::spawn(async move { other.call::<_, _, String>("Refresh", &()).await });
    eventually("blocked refresh", LIMIT, async || level.reads() >= 2).await;
    let cached = timeout(Duration::from_millis(500), get_state(&api))
        .await
        .unwrap();
    assert_eq!(cached.left.level, Some(56));

    // The production BlueZ call timeout is five seconds. Never unblock that
    // read in the fake. Only subsequent requests can get a response.
    level.set_read(Reply::Value(vec![57]));
    let reply = timeout(Duration::from_secs(8), pending)
        .await
        .expect("Refresh never recovered from the missing BlueZ reply")
        .unwrap()
        .unwrap();
    assert_ne!(decode(reply).updated_at, cached.updated_at);
    assert_eq!(refresh(&api).await.left.level, Some(57));
}

#[tokio::test]
async fn stalled_usb_does_not_hold_back_bluetooth_and_recovers() {
    let mut f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Value(vec![41])).await;
    let usb = UsbFixture::new();
    f.config.usb_roots = usb.roots.clone();
    let api = f.start().await;
    wait_for_level(&api, 41).await;

    let half = usb.interface(&usb.keyboard(1, "Corneish Zen"), 1, 0);
    let capacity = supply(&half, "left", "", "Charging").join("capacity");
    stall(&capacity);
    level.set_read(Reply::Value(vec![59]));
    let reply = timeout(
        Duration::from_secs(8),
        api.call::<_, _, String>("Refresh", &()),
    )
    .await
    .expect("Refresh is waiting for USB")
    .unwrap();
    assert_eq!(decode(reply).left.level, Some(59));

    // The scan is still stuck. Later polls neither wait for it nor use its old reading.
    let reply = timeout(Duration::from_secs(2), refresh(&api)).await;
    assert_eq!(reply.expect("waited for USB again").left.level, Some(59));
    answer(&capacity, "60\n").await;
    std::fs::remove_file(&capacity).unwrap();
    std::fs::write(&capacity, "61\n").unwrap();
    eventually("USB level", LIMIT, async || {
        let level = refresh(&api).await.left.level;
        assert_ne!(level, Some(60), "used an expired USB reading");
        level == Some(61)
    })
    .await;
}

#[tokio::test]
async fn waiting_refreshes_share_one_read_that_started_after_them() {
    let f = Fixture::new().await;
    let (_, level) = f.zen(Reply::Value(vec![41])).await;
    let api = f.start().await;
    wait_for_level(&api, 41).await;
    let before = level.reads();
    level.set_read_delay(Duration::from_millis(300));
    let other = api.clone();
    let running = tokio::spawn(async move { refresh(&other).await });
    eventually("first refresh", LIMIT, async || level.reads() > before).await;

    level.set_read(Reply::Value(vec![59]));
    let refresh = async || refresh(&api).await.left.level;
    let levels = tokio::join!(refresh(), refresh(), refresh());
    assert_eq!(levels, (Some(59), Some(59), Some(59)));
    assert_eq!(running.await.unwrap().left.level, Some(41));
    assert_eq!(level.reads() - before, 2);
}

#[tokio::test]
async fn a_low_battery_alert_waits_for_the_notification_service() {
    let f = Fixture::new().await;
    f.zen(Reply::Value(vec![9])).await;
    let api = f.start().await;
    wait_for_level(&api, 9).await;
    refresh(&api).await;
    let mut notifications = desktop::notifications(&f.session, false).await;
    refresh(&api).await;
    assert_eq!(notifications.next().await.urgency, 2);
    refresh(&api).await;
    assert!(notifications.calls.try_recv().is_err(), "alerted twice");
}

#[tokio::test]
async fn clients_can_tell_a_command_with_an_unknown_result() {
    let f = Fixture::new().await;
    let control = f.hatsu().await;
    let api = f.start().await;
    wait_for_hatsu(&api).await;
    control.set_write(Reply::Hang);
    let error = timeout(
        Duration::from_secs(8),
        api.call::<_, _, String>("StopCharging", &()),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(splits::client::timed_out(&error), "{error}");
    assert_eq!(control.writes(), [b"stop"]);
}
