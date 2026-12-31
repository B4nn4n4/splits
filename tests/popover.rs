mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::{PrivateBus, eventually};
use splits::popover::{Action, Target, Update, run_worker, view};
use splits::protocol::{HalfBattery, HatsuChargerState, KeyboardState};
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};
use tokio::process::Command;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::timeout;
use zbus::Connection;

const LIMIT: Duration = Duration::from_secs(5);

fn keyboard() -> KeyboardState {
    KeyboardState {
        connected: true,
        name: Some("Hatsu".into()),
        transport: "ble".into(),
        charger_target: Some(42),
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
    writes: Arc<AtomicUsize>,
    change_during_get: bool,
    reject: bool,
    hang_on_write: bool,
    /// Answer Refresh with the state from before this notification.
    late_refresh: Option<Arc<Notify>>,
    /// Never answer the first GetState call.
    lost_get: Arc<AtomicBool>,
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
    async fn get_state(&self, #[zbus(connection)] conn: &Connection) -> String {
        if self.lost_get.swap(false, Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.change_during_get {
            emit(conn, &KeyboardState::default()).await;
        }
        serde_json::to_string(&keyboard()).unwrap()
    }

    async fn refresh(&self, #[zbus(connection)] conn: &Connection) -> zbus::fdo::Result<String> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        if self.change_during_get {
            return Err(zbus::fdo::Error::Failed("refresh unavailable".into()));
        }
        if let Some(release) = &self.late_refresh {
            release.notified().await;
        } else {
            emit(conn, &keyboard()).await;
        }
        Ok(serde_json::to_string(&keyboard()).unwrap())
    }

    async fn set_charge_limit_for(
        &self,
        target: u64,
        policy: String,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<String> {
        assert_eq!(target, 42);
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.hang_on_write {
            std::future::pending::<()>().await;
        }
        if self.reject {
            return Err(zbus::fdo::Error::Failed("write rejected".into()));
        }
        let mut state = keyboard();
        state.charger.limit80_effective = match policy.as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => return Err(zbus::fdo::Error::Failed(policy)),
        };
        state.charger.limit80_policy = Some(policy);
        emit(conn, &state).await;
        Ok(serde_json::to_string(&state).unwrap())
    }

    async fn stop_charging_for(
        &self,
        target: u64,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<String> {
        assert_eq!(target, 42);
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.reject {
            return Err(zbus::fdo::Error::Failed("stop rejected".into()));
        }
        let mut state = keyboard();
        state.charger.can_stop = false;
        emit(conn, &state).await;
        Ok(serde_json::to_string(&state).unwrap())
    }

    async fn set_notifications(
        &self,
        enabled: bool,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<bool> {
        if self.reject {
            return Err(zbus::fdo::Error::Failed("notifications rejected".into()));
        }
        let mut state = keyboard();
        state.notifications_enabled = enabled;
        emit(conn, &state).await;
        Ok(enabled)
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
                .env("WAYLAND_DISPLAY", &display)
                .arg(path)
                .status()
                .await
                .unwrap()
                .success()
        );
    }

    // Exercise the CLI's sibling binary lookup on the second activation.
    let mut toggle = Command::new(env!("CARGO_BIN_EXE_splits"));
    toggle
        .arg("popover")
        .env("WAYLAND_DISPLAY", &display)
        .env("DBUS_SESSION_BUS_ADDRESS", bus.address())
        .env("TOKIO_WORKER_THREADS", "1")
        .kill_on_drop(true);
    let output = timeout(LIMIT, toggle.output()).await.unwrap().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let status = timeout(LIMIT, first.wait()).await.unwrap().unwrap();
    assert!(status.success(), "first popover exited with {status}");
}

#[test]
fn view_distinguishes_charging_low_and_missing_halves() {
    let mut state = keyboard();
    state.low_battery_threshold = 12;
    let v = view(Some(&state));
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
    let v = view(Some(&state));
    assert_eq!(v.left.status, "Qi");
    assert_eq!(v.left.bar_class, Some("charging-qi"));
    assert_eq!(v.left.status_class, Some("charging-qi"));
    assert_eq!(v.right.status, "Charging");
    assert_eq!(v.right.percentage_class, None);

    state.left.available = false;
    state.right.level = None;
    let v = view(Some(&state));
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
    let v = view(Some(&state));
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
    let v = view(Some(&state));
    assert_eq!(v.title, "Angry Miao Hatsu");
    let charger = v.charger.unwrap();
    assert!(charger.limit_active);
    assert!(!charger.can_stop);
    assert_eq!(charger.limit_subtitle, "Saving to keyboard flash…");
    state.charger.limit80_capped = Some(true);
    let v = view(Some(&state));
    assert_eq!(v.subtitle, "BLE · CHARGING · 80% CAP");
    assert_eq!(
        v.charger.unwrap().limit_subtitle,
        "Capped at 80% — replug to recharge"
    );

    state.charger.supported = false;
    assert_eq!(view(Some(&state)).subtitle, "BLE");
    assert!(view(Some(&state)).charger.is_none());
    state.charger.supported = true;
    state.connected = false;
    state.notifications_enabled = false;
    let v = view(Some(&state));
    assert_eq!(v.title, "ZMK Keyboard");
    assert_eq!(v.subtitle, "DISCONNECTED");
    assert_eq!(v.left.status, "Offline");
    assert!(v.charger.is_none());
    assert!(!v.notifications);
}

async fn emit(conn: &Connection, state: &KeyboardState) {
    let payload = serde_json::to_string(state).unwrap();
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

struct Worker {
    actions: mpsc::UnboundedSender<(Target, Action)>,
    /// The daemon and keyboard behind the last update, which is what a click refers to.
    shown: Target,
    states: mpsc::UnboundedReceiver<Update>,
    task: tokio::task::JoinHandle<zbus::Result<()>>,
}

impl Worker {
    async fn start(bus: &PrivateBus) -> Self {
        Self::with_connection(bus.connect().await)
    }

    fn with_connection(conn: Connection) -> Self {
        let (state_tx, states) = mpsc::unbounded_channel();
        let (actions, action_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move { run_worker(&conn, state_tx, action_rx).await });
        Self {
            actions,
            shown: Target::default(),
            states,
            task,
        }
    }

    async fn next(&mut self) -> KeyboardState {
        self.update().await.expect("daemon unavailable")
    }

    async fn update(&mut self) -> Option<KeyboardState> {
        self.receive().await.state
    }

    async fn receive(&mut self) -> Update {
        let update = timeout(LIMIT, self.states.recv())
            .await
            .expect("missing popover update")
            .expect("worker exited");
        self.shown = update.target();
        update
    }

    fn click(&self, action: Action) {
        self.actions.send((self.shown.clone(), action)).unwrap();
    }
}

#[tokio::test]
async fn worker_refreshes_on_open_and_sends_each_action() {
    let bus = PrivateBus::start();
    let daemon = FakeDaemon::default();
    let server = daemon.serve(&bus).await;
    let mut worker = Worker::start(&bus).await;
    assert_eq!(worker.next().await, keyboard());
    assert_eq!(worker.next().await, keyboard());
    assert_eq!(daemon.refreshes.load(Ordering::SeqCst), 1);

    for (enabled, policy) in [(true, "on"), (false, "off")] {
        worker.click(Action::SetLimit(enabled));
        let state = worker.next().await;
        assert_eq!(state.charger.limit80_policy.as_deref(), Some(policy));
        assert_eq!(view(Some(&state)).charger.unwrap().limit_active, enabled);
    }
    worker.click(Action::StopCharging);
    assert!(!view(Some(&worker.next().await)).charger.unwrap().can_stop);
    worker.click(Action::SetNotifications(false));
    assert!(!view(Some(&worker.next().await)).notifications);
    emit(&server, &KeyboardState::default()).await;
    assert_eq!(view(Some(&worker.next().await)).subtitle, "DISCONNECTED");
    drop(worker.actions);
    timeout(LIMIT, worker.task).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_snapshot_without_a_charger_target_cannot_send_hardware_commands() {
    let bus = PrivateBus::start();
    let daemon = FakeDaemon::default();
    let server = daemon.serve(&bus).await;
    let mut worker = Worker::start(&bus).await;
    worker.next().await;
    worker.next().await;
    let mut legacy = keyboard();
    legacy.charger_target = None;
    emit(&server, &legacy).await;
    assert_eq!(worker.next().await, legacy);
    worker.click(Action::StopCharging);
    let update = worker.receive().await;
    assert!(update.warning.unwrap().contains("Restart splitsd"));
    assert_eq!(daemon.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn worker_keeps_changes_during_the_initial_snapshot_even_if_refresh_fails() {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon {
        change_during_get: true,
        ..Default::default()
    }
    .serve(&bus)
    .await;
    let mut worker = Worker::start(&bus).await;
    assert_eq!(worker.next().await, keyboard());
    assert_eq!(worker.next().await, KeyboardState::default());
}

async fn check_rejection(action: Action, warning: Option<&str>) {
    let bus = PrivateBus::start();
    let _daemon = FakeDaemon {
        reject: true,
        ..Default::default()
    }
    .serve(&bus)
    .await;
    let mut worker = Worker::start(&bus).await;
    assert_eq!(worker.next().await, keyboard());
    assert_eq!(worker.next().await, keyboard());
    worker.click(action);
    // GTK already moved the switch. It needs a new update even if the state didn't change.
    let update = worker.receive().await;
    assert_eq!(update.warning.as_deref(), warning);
    let v = view(update.state.as_ref());
    let charger = v.charger.unwrap();
    assert!(!charger.limit_active);
    assert!(charger.can_stop);
    assert!(v.notifications);
}

#[tokio::test]
async fn rejected_limit_change_restores_the_effective_limit() {
    check_rejection(Action::SetLimit(true), Some("write rejected")).await;
}

#[tokio::test]
async fn rejected_stop_shows_the_error_and_keeps_stop_available() {
    check_rejection(Action::StopCharging, Some("stop rejected")).await;
}

#[tokio::test]
async fn rejected_alert_change_restores_the_notification_switch() {
    check_rejection(Action::SetNotifications(false), None).await;
}

#[tokio::test]
async fn worker_reports_an_absent_daemon_and_picks_up_late_start() {
    let bus = PrivateBus::start();
    let mut worker = Worker::start(&bus).await;
    let state = worker.update().await;
    assert!(state.is_none());
    let offline = view(state.as_ref());
    assert_eq!(offline.subtitle, "DAEMON UNAVAILABLE");
    assert!(offline.charger.is_none());
    assert!(!offline.notifications_sensitive);
    let _daemon = FakeDaemon::default().serve(&bus).await;
    assert_eq!(worker.next().await, keyboard());
}

#[tokio::test]
async fn worker_reads_the_replacement_daemon_without_waiting_for_a_signal() {
    let bus = PrivateBus::start();
    let server = FakeDaemon::default().serve(&bus).await;
    let mut worker = Worker::start(&bus).await;
    assert_eq!(worker.next().await, keyboard());
    assert_eq!(worker.next().await, keyboard());
    server.release_name(BUS_NAME).await.unwrap();
    assert!(worker.update().await.is_none());
    let replacement = FakeDaemon::default();
    let _next_server = replacement.serve(&bus).await;
    assert_eq!(worker.next().await, keyboard());
    eventually("replacement daemon received Refresh", LIMIT, async || {
        replacement.refreshes.load(Ordering::SeqCst) != 0
    })
    .await;
}

#[tokio::test]
async fn a_slow_write_does_not_block_updates_and_reports_an_uncertain_result() {
    let bus = PrivateBus::start();
    let daemon = FakeDaemon {
        hang_on_write: true,
        ..Default::default()
    };
    let server = daemon.serve(&bus).await;
    let conn = zbus::connection::Builder::address(bus.address())
        .unwrap()
        .method_timeout(Duration::from_millis(250))
        .build()
        .await
        .unwrap();
    let mut worker = Worker::with_connection(conn);
    assert_eq!(worker.next().await, keyboard());
    assert_eq!(worker.next().await, keyboard());
    worker.click(Action::SetLimit(true));
    eventually("write started", LIMIT, async || {
        daemon.writes.load(Ordering::SeqCst) != 0
    })
    .await;
    emit(&server, &KeyboardState::default()).await;
    assert_eq!(worker.next().await, KeyboardState::default());
    let result = worker.receive().await;
    assert_eq!(
        result.warning.as_deref(),
        Some("Command timed out. The keyboard may still have applied it.")
    );
    assert_eq!(result.state, Some(keyboard()));
    assert_eq!(daemon.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_replacement_daemon_does_not_get_clicks_meant_for_the_old_one() {
    let bus = PrivateBus::start();
    let old = FakeDaemon {
        hang_on_write: true,
        ..Default::default()
    };
    let server = old.serve(&bus).await;
    let mut worker = Worker::start(&bus).await;
    worker.next().await;
    worker.next().await;
    worker.click(Action::SetLimit(true));
    eventually("first write", LIMIT, async || {
        old.writes.load(Ordering::SeqCst) == 1
    })
    .await;
    worker.click(Action::SetLimit(false));
    let shown = worker.shown.clone();
    server.close().await.unwrap();
    let new = FakeDaemon::default();
    let _new_server = new.serve(&bus).await;
    eventually("Refresh from the replacement", LIMIT, async || {
        new.refreshes.load(Ordering::SeqCst) != 0
    })
    .await;
    // The popover still shows the old daemon until it draws the next updates.
    worker.click(Action::StopCharging);
    while worker.update().await.is_none() || worker.shown == shown {}
    // A click on the new state works, and is the only one to arrive.
    worker.click(Action::SetLimit(true));
    eventually("new click", LIMIT, async || {
        new.writes.load(Ordering::SeqCst) != 0
    })
    .await;
    while worker.next().await.charger.limit80_policy.as_deref() != Some("on") {}
    assert_eq!(new.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_late_refresh_reply_does_not_undo_a_newer_change() {
    let bus = PrivateBus::start();
    let release = Arc::new(Notify::new());
    let daemon = FakeDaemon {
        late_refresh: Some(release.clone()),
        ..Default::default()
    };
    let server = daemon.serve(&bus).await;
    let mut worker = Worker::start(&bus).await;
    assert!(worker.next().await.notifications_enabled);
    eventually("refresh started", LIMIT, async || {
        daemon.refreshes.load(Ordering::SeqCst) != 0
    })
    .await;
    worker.click(Action::SetNotifications(false));
    assert!(!worker.next().await.notifications_enabled);
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    emit(&server, &KeyboardState::default()).await;
    // Nothing from the late reply sits between the two changes.
    assert_eq!(worker.next().await, KeyboardState::default());
}

#[tokio::test]
async fn worker_recovers_when_only_the_first_get_state_is_lost() {
    let bus = PrivateBus::start();
    let release = Arc::new(Notify::new());
    release.notify_one();
    let _server = FakeDaemon {
        lost_get: Arc::new(AtomicBool::new(true)),
        // A real daemon signals nothing if a refresh finds no change.
        late_refresh: Some(release),
        ..Default::default()
    }
    .serve(&bus)
    .await;
    let conn = zbus::connection::Builder::address(bus.address())
        .unwrap()
        .method_timeout(Duration::from_millis(250))
        .build()
        .await
        .unwrap();
    let mut worker = Worker::with_connection(conn);
    assert!(worker.update().await.is_none());
    assert_eq!(worker.next().await, keyboard());
}

#[tokio::test]
async fn a_click_during_a_restart_never_reaches_the_replacement() {
    let bus = PrivateBus::start();
    let server = FakeDaemon::default().serve(&bus).await;
    let (state_tx, mut states) = mpsc::unbounded_channel();
    let (actions, action_rx) = mpsc::unbounded_channel();
    let (freeze, frozen) = oneshot::channel::<oneshot::Sender<()>>();
    let (resume, resumed) = std::sync::mpsc::channel::<()>();
    let address = bus.address().to_string();
    // A thread of its own, as in splits-ui, lets the test hold the worker back.
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let conn = zbus::connection::Builder::address(address.as_str())
                .unwrap()
                .build()
                .await
                .unwrap();
            tokio::spawn(async move {
                frozen.await.unwrap().send(()).unwrap();
                let _ = resumed.recv();
            });
            run_worker(&conn, state_tx, action_rx).await.unwrap();
        });
    });
    let mut update = async || timeout(LIMIT, states.recv()).await.unwrap().unwrap();
    update().await;
    let shown = update().await.target();

    let (confirm, confirmed) = oneshot::channel();
    freeze.send(confirm).unwrap();
    confirmed.await.unwrap();
    actions.send((shown, Action::StopCharging)).unwrap();
    server.close().await.unwrap();
    let new = FakeDaemon::default();
    let _new_server = new.serve(&bus).await;
    drop(resume);
    eventually("Refresh from the replacement", LIMIT, async || {
        new.refreshes.load(Ordering::SeqCst) != 0
    })
    .await;
    assert_eq!(new.writes.load(Ordering::SeqCst), 0);
    drop(states);
    worker.join().unwrap();
}
