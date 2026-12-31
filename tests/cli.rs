mod common;

use std::process::{Output, Stdio};
use std::time::Duration;

use common::bluez::{FakeBluez, Reply};
use common::usb::{UsbFixture, answer, stall, supply};
use common::{PrivateBus, TempDir, eventually};
use serde_json::{Value, json};
use splits::cli::Snapshot;
use splits::protocol::{
    BAS_LEVEL_UUID, HATSU_CONTROL_UUID, HalfBattery, KeyboardState, ZMK_STUDIO_SERVICE_UUID,
};
use splits::usb::UsbRoots;
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::timeout;
use zbus::Connection;

const LIMIT: Duration = Duration::from_secs(8);

fn keyboard() -> String {
    let state = KeyboardState {
        connected: true,
        name: Some("Hatsu".into()),
        transport: "ble".into(),
        left: HalfBattery {
            available: true,
            level: Some(67),
            ..Default::default()
        },
        lowest_level: Some(67),
        ..Default::default()
    };
    serde_json::to_string(&state).unwrap()
}

enum FakeDaemon {
    Ready,
    ChangesDuringGet,
    Hung,
    Reject,
    NoReply,
}

impl FakeDaemon {
    async fn serve(self, bus: &PrivateBus) -> Connection {
        let conn = bus.connect().await;
        conn.object_server().at(OBJ_PATH, self).await.unwrap();
        conn.request_name(BUS_NAME).await.unwrap();
        conn
    }
}

#[zbus::interface(name = "dev.b4nn4n4.Splits1")]
impl FakeDaemon {
    async fn get_state(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<String> {
        if matches!(self, Self::Hung) {
            std::future::pending::<()>().await;
        }
        if matches!(self, Self::Reject) {
            return Err(zbus::fdo::Error::Failed("state unavailable".into()));
        }
        if matches!(self, Self::ChangesDuringGet) {
            emit(conn, &disconnected()).await;
        }
        Ok(keyboard())
    }

    fn refresh(&self) -> String {
        keyboard()
    }

    fn set_notifications(&self, enabled: bool) -> bool {
        enabled
    }

    fn set_charge_limit(&self, policy: String) -> zbus::fdo::Result<String> {
        if matches!(self, Self::NoReply) {
            return Err(zbus::fdo::Error::NoReply("no reply".into()));
        }
        if matches!(self, Self::Reject) {
            return Err(zbus::fdo::Error::Failed("control not provided".into()));
        }
        match policy.as_str() {
            "on" | "off" | "default" => Ok(json!({"policy": policy}).to_string()),
            _ => Err(zbus::fdo::Error::Failed("invalid policy".into())),
        }
    }

    fn stop_charging(&self) -> zbus::fdo::Result<String> {
        if matches!(self, Self::NoReply) {
            return Err(zbus::fdo::Error::NoReply("no reply".into()));
        }
        if matches!(self, Self::Reject) {
            return Err(zbus::fdo::Error::Failed("control not provided".into()));
        }
        Ok(keyboard())
    }
}

// One-shot status and waybar can fall back to real hidraw paths. Exercise those
// through Snapshot::read with fixture roots, even when the daemon is running.
fn cli(bus: &PrivateBus, args: &[&str]) -> Command {
    assert!(!args.starts_with(&["status"]));
    assert!(!args.starts_with(&["waybar"]) || args.contains(&"--watch"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_splits"));
    cmd.env("DBUS_SESSION_BUS_ADDRESS", bus.address())
        .env("DBUS_SYSTEM_BUS_ADDRESS", bus.address())
        .env("TOKIO_WORKER_THREADS", "1")
        .args(args)
        .kill_on_drop(true);
    cmd
}

async fn run(bus: &PrivateBus, args: &[&str]) -> Output {
    timeout(LIMIT, cli(bus, args).output())
        .await
        .unwrap()
        .unwrap()
}

fn success(out: Output) -> String {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn failure(out: Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}

fn json_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap()
}

#[tokio::test]
async fn daemon_commands_print_one_line_and_forward_arguments() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::Ready.serve(&bus).await;
    for args in [&["refresh"][..], &["do", "stop-charging"]] {
        assert_eq!(success(run(&bus, args).await), format!("{}\n", keyboard()));
    }
    for policy in ["on", "off", "default"] {
        let out = success(run(&bus, &["set", "limit80", policy]).await);
        assert_eq!(out, format!("{{\"policy\":\"{policy}\"}}\n"));
    }
    for (value, enabled) in [("ON", true), ("0", false), (" true ", true), ("off", false)] {
        let out = success(run(&bus, &["set", "notifications", value]).await);
        assert_eq!(out, format!("{{\"notifications_enabled\":{enabled}}}\n"));
    }
}

#[tokio::test]
async fn bad_input_and_daemon_errors_go_to_stderr() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::Ready.serve(&bus).await;
    for (args, message) in [
        (
            &["set", "notifications", "maybe"][..],
            "Expected true/false, got \"maybe\"",
        ),
        (
            &["set", "other", "on"],
            "Unknown setting \"other\"; expected limit80 or notifications",
        ),
        (
            &["do", "sleep"],
            "Unknown action \"sleep\"; expected stop-charging",
        ),
        (
            &["set", "limit80", "bogus"],
            "org.freedesktop.DBus.Error.Failed: invalid policy",
        ),
    ] {
        assert_eq!(
            failure(run(&bus, args).await),
            format!("splits: {message}\n")
        );
    }
    let out = run(&bus, &["set", "notifications"]).await;
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr).unwrap().contains("<VALUE>"));
}

#[tokio::test]
async fn status_and_waybar_prefer_the_daemon() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::Ready.serve(&bus).await;
    let client = bus.connect().await;
    let dir = TempDir::new();
    let roots = dir.empty_usb_roots();
    let query = async |format: Snapshot| {
        format
            .read(
                Some(&client),
                async { panic!("unexpected direct poll") },
                &roots,
                "",
            )
            .await
            .unwrap()
    };
    assert_eq!(query(Snapshot::Status { pretty: false }).await, keyboard());
    assert_eq!(
        query(Snapshot::Status { pretty: true }).await,
        serde_json::to_string_pretty(&json_value(&keyboard())).unwrap()
    );
    assert_eq!(
        json_value(
            &query(Snapshot::Waybar {
                show_disconnected: false
            })
            .await
        ),
        json!({
            "text": "󰌌 67%", "tooltip": "Hatsu (BLE)\nLeft: 67%", "class": ["connected", "ble"], "percentage": 67
        })
    );
}

#[tokio::test]
async fn without_a_daemon_queries_scan_only_fixture_devices_and_honor_the_filter() {
    let bus = PrivateBus::start();
    let client = bus.connect().await;
    let usb = UsbFixture::new();
    let half = usb.interface(&usb.keyboard(1, "Hatsu"), 1, 0);
    supply(&half, "left", "57", "Discharging");
    let roots = usb.roots;

    let status = Snapshot::Status { pretty: false };
    let state = json_value(
        &status
            .read(
                Some(&client),
                async { Ok(bus.connect().await) },
                &roots,
                "hat",
            )
            .await
            .unwrap(),
    );
    assert_eq!(state["transport"], "usb");
    assert_eq!(state["left"]["level"], 57);
    assert_eq!(state["low_battery_threshold"], 20);
    assert_eq!(state["notifications_enabled"], true);
    assert!(state["updated_at"].is_number());
    let waybar = Snapshot::Waybar {
        show_disconnected: true,
    };
    for (filter, expected) in [("HAT", "󰌌 57%"), ("Zen", "󰌌")] {
        let line = waybar
            .read(
                None,
                async { Err(zbus::Error::Failure("offline".into())) },
                &roots,
                filter,
            )
            .await
            .unwrap();
        assert_eq!(json_value(&line)["text"], expected);
    }
}

#[tokio::test]
async fn without_a_daemon_usb_levels_come_from_the_keyboard_on_bluetooth() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
    keyboard
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;
    let usb = UsbFixture::new();
    let zen = usb.interface(&usb.keyboard(1, "Corneish Zen"), 1, 0);
    supply(&zen, "left", "92", "Discharging");
    let hatsu = usb.interface(&usb.keyboard(2, "Hatsu Left"), 1, 1);
    supply(&hatsu, "left", "27", "Charging");

    let state = Snapshot::Status { pretty: false }
        .read(None, async { Ok(bus.connect().await) }, &usb.roots, "")
        .await
        .unwrap();
    let state = json_value(&state);
    assert_eq!(state["transport"], "usb+ble");
    assert_eq!(state["left"]["level"], 27);
}

/// Run a direct query on a runtime of its own, as `splits` does. It answers after
/// that runtime is gone, so anything that would keep the process alive counts too.
/// A query that blocks its thread fails the caller's timeout instead of hanging it.
fn direct_query(
    format: Snapshot,
    system: &PrivateBus,
    roots: &UsbRoots,
) -> oneshot::Receiver<String> {
    let address = system.address().to_string();
    let roots = roots.clone();
    let (done, answer) = oneshot::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let system = async {
            zbus::connection::Builder::address(address.as_str())?
                .build()
                .await
        };
        let line = runtime.block_on(format.read(None, system, &roots, ""));
        drop(runtime);
        let _ = done.send(line.unwrap());
    });
    answer
}

#[tokio::test]
async fn without_a_daemon_stalled_usb_does_not_hold_up_status_or_waybar() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Corneish Zen", "AA:BB:CC:DD:EE:01").await;
    keyboard.service(ZMK_STUDIO_SERVICE_UUID).await;
    let level = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![41]))
        .await;
    // Together with the six second USB limit this only fits LIMIT side by side.
    level.set_read_delay(Duration::from_secs(4));
    let usb = UsbFixture::new();
    let half = usb.interface(&usb.keyboard(1, "Corneish Zen"), 1, 0);
    let capacity = supply(&half, "left", "", "Charging").join("capacity");
    stall(&capacity);

    let waybar = Snapshot::Waybar {
        show_disconnected: false,
    };
    let (status, waybar) = tokio::join!(
        timeout(
            LIMIT,
            direct_query(Snapshot::Status { pretty: false }, &bus, &usb.roots)
        ),
        timeout(LIMIT, direct_query(waybar, &bus, &usb.roots)),
    );
    let status = json_value(&status.expect("status is waiting for USB").unwrap());
    assert_eq!(status["transport"], "ble");
    assert_eq!(status["left"]["level"], 41);
    let waybar = json_value(&waybar.expect("waybar is waiting for USB").unwrap());
    assert_eq!(waybar["class"], json!(["connected", "ble"]));
    assert_eq!(waybar["percentage"], 41);

    // Opening the pipe once lets both scans finish instead of blocking until exit.
    answer(&capacity, "92\n").await;
}

#[tokio::test]
async fn without_a_daemon_only_hardware_commands_fall_back_to_bluez() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
    let mut sample = vec![0; 22];
    sample[19] = 1;
    sample[21] = 3;
    let control = device
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(sample))
        .await;
    let limit = success(run(&bus, &["set", "limit80", "on"]).await);
    assert_eq!(json_value(&limit)["limit80_policy"], "on");
    assert_eq!(
        success(run(&bus, &["do", "stop-charging"]).await),
        "{\"stopped\":true}\n"
    );
    for args in [
        &["refresh"][..],
        &["set", "notifications", "on"],
        &["watch"],
        &["waybar", "--watch"],
    ] {
        let error = failure(run(&bus, args).await);
        assert!(
            error.starts_with("splits: org.freedesktop.DBus.Error.ServiceUnknown:"),
            "{error}"
        );
    }
    assert_eq!(control.writes(), [b"limit:\x01".to_vec(), b"stop".to_vec()]);
}

fn disconnected() -> String {
    serde_json::to_string(&KeyboardState::default()).unwrap()
}

async fn emit(conn: &Connection, payload: &str) {
    conn.emit_signal(
        None::<&str>,
        OBJ_PATH,
        IFACE_NAME,
        "StateChanged",
        &(payload,),
    )
    .await
    .unwrap();
}

async fn check_watch(args: &[&str], initial: String, changed: String) {
    let bus = PrivateBus::start();
    let daemon = FakeDaemon::ChangesDuringGet.serve(&bus).await;
    let mut child = cli(&bus, args).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = async || {
        timeout(LIMIT, lines.next_line())
            .await
            .expect("missing watch output")
            .unwrap()
            .unwrap()
    };
    assert_eq!(next().await, initial);
    assert_eq!(next().await, changed);
    // A different process on the session bus cannot publish the keyboard state.
    emit(&bus.connect().await, &disconnected()).await;
    emit(&daemon, &keyboard()).await;
    assert_eq!(next().await, initial);
    child.kill().await.unwrap();
}

#[tokio::test]
async fn watch_includes_changes_during_get_state() {
    check_watch(&["watch"], keyboard(), disconnected()).await;
}

#[tokio::test]
async fn waybar_watch_includes_changes_during_get_state() {
    check_watch(&["waybar", "--watch", "--show-disconnected"],
        json!({"text":"󰌌 67%", "class":["connected","ble"], "percentage":67, "tooltip":"Hatsu (BLE)\nLeft: 67%"}).to_string(),
        json!({"text":"󰌌", "class":["disconnected"], "tooltip":"ZMK keyboard: not connected"}).to_string()).await;
}

#[tokio::test]
async fn watch_reports_daemon_exit_and_replacement() {
    for args in [&["watch"][..], &["waybar", "--watch"]] {
        let bus = PrivateBus::start();
        let daemon = FakeDaemon::Ready.serve(&bus).await;
        let mut child = cli(&bus, args).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut next = async || {
            let line = timeout(LIMIT, lines.next_line())
                .await
                .expect("missing watch output")
                .unwrap()
                .expect("watch exited");
            json_value(&line)
        };
        let initial = next().await;
        daemon.close().await.unwrap();
        let offline = next().await;
        if args == ["watch"] {
            assert_eq!(initial, json_value(&keyboard()));
            assert_eq!(offline, json_value(&disconnected()));
        } else {
            assert_eq!(initial["percentage"], 67);
            assert_eq!(offline["class"], json!(["disconnected"]));
            assert_eq!(offline["text"], "");
            assert!(offline.get("percentage").is_none());
        }

        // The replacement only sends a signal in response to GetState.
        let replacement = FakeDaemon::ChangesDuringGet.serve(&bus).await;
        assert_eq!(next().await, initial);
        assert_eq!(next().await, offline);
        emit(&replacement, &keyboard()).await;
        assert_eq!(next().await, initial);
        child.kill().await.unwrap();
    }
}

async fn check_failed_reconnect(args: &[&str], replacement: FakeDaemon, error: &str) {
    let bus = PrivateBus::start();
    let daemon = FakeDaemon::Ready.serve(&bus).await;
    let mut child = cli(&bus, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut errors = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut next = async || {
        timeout(LIMIT, lines.next_line())
            .await
            .expect("missing watch output")
            .unwrap()
            .expect("watch exited")
    };
    let initial = next().await;
    daemon.close().await.unwrap();
    assert_ne!(next().await, initial);

    let replacement = replacement.serve(&bus).await;
    let warning = timeout(LIMIT, errors.next_line())
        .await
        .expect("missing reconnect warning")
        .unwrap()
        .unwrap();
    assert!(warning.contains(error), "{warning}");
    emit(&replacement, &keyboard()).await;
    assert_eq!(next().await, initial);
    child.kill().await.unwrap();
}

#[tokio::test]
async fn watch_keeps_listening_when_the_replacement_times_out() {
    check_failed_reconnect(&["watch"], FakeDaemon::Hung, "GetState timed out").await;
}

#[tokio::test]
async fn waybar_watch_keeps_listening_when_the_replacement_rejects_get_state() {
    check_failed_reconnect(
        &["waybar", "--watch"],
        FakeDaemon::Reject,
        "state unavailable",
    )
    .await;
}

#[tokio::test]
async fn closing_the_watch_pipe_after_one_line_exits_quietly() {
    let bus = PrivateBus::start();
    let daemon = FakeDaemon::Ready.serve(&bus).await;
    for args in [&["watch"][..], &["waybar", "--watch"]] {
        let mut child = cli(&bus, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(
            timeout(LIMIT, lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
        drop(lines);
        // A concurrent fork can briefly hold the read end until exec. Keep
        // publishing until the writer observes the closed pipe.
        eventually("watch exited on broken pipe", LIMIT, async || {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            emit(&daemon, &disconnected()).await;
            false
        })
        .await;
        let output = timeout(LIMIT, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(success(output), "");
    }
}

#[tokio::test]
async fn watch_fails_if_the_daemon_never_answers_get_state() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::Hung.serve(&bus).await;
    assert_eq!(
        failure(run(&bus, &["watch"]).await),
        "splits: GetState timed out\n"
    );
}

#[tokio::test]
async fn a_daemon_rejection_never_retries_the_write_over_bluez() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::Reject.serve(&bus).await;
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
    let control = device
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;
    for args in [&["do", "stop-charging"][..], &["set", "limit80", "off"]] {
        let out = run(&bus, args).await;
        assert_eq!(control.writes(), Vec::<Vec<u8>>::new());
        assert_eq!(
            failure(out),
            "splits: org.freedesktop.DBus.Error.Failed: control not provided\n"
        );
    }
}

#[tokio::test]
async fn timed_out_commands_warn_of_possible_success_and_do_not_retry() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::NoReply.serve(&bus).await;
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
    let control = device
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;
    for args in [&["do", "stop-charging"][..], &["set", "limit80", "off"]] {
        let out = run(&bus, args).await;
        assert!(control.writes().is_empty());
        assert_eq!(
            failure(out),
            "splits: Command timed out. The keyboard may still have applied it.\n"
        );
    }
}

#[tokio::test]
async fn status_reads_the_keyboard_itself_if_the_daemon_does_not_answer() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon::Hung.serve(&bus).await;
    let client = zbus::connection::Builder::address(bus.address())
        .unwrap()
        .method_timeout(Duration::from_millis(100))
        .build()
        .await
        .unwrap();
    let usb = UsbFixture::new();
    let half = usb.interface(&usb.keyboard(1, "Hatsu"), 1, 0);
    supply(&half, "left", "57", "Charging");
    let state = Snapshot::Status { pretty: false }
        .read(
            Some(&client),
            async { Err(zbus::Error::Failure("offline".into())) },
            &usb.roots,
            "",
        )
        .await
        .unwrap();
    assert_eq!(json_value(&state)["left"]["level"], 57);
}

#[tokio::test]
async fn a_direct_command_without_a_reply_warns_of_possible_success() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
    let control = device
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;
    control.set_write(Reply::Hang);
    let (out, ()) = tokio::join!(run(&bus, &["do", "stop-charging"]), async {
        eventually("the write", LIMIT, async || !control.writes().is_empty()).await;
        bluez.connection.clone().close().await.unwrap();
    });
    let error = failure(out);
    assert!(
        error.ends_with("The keyboard may still have applied the command.\n"),
        "{error}"
    );
}
