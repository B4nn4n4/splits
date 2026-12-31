//! Runs the packaged programs the way a user does: `splitsd` as a process and
//! `splits` as commands, against a fake keyboard on private buses.
//!
//! `splitsd` always scans `/sys/class/hidraw`, so this only runs inside the
//! sandbox that `scripts/verify.sh` sets up.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::bluez::{Attribute, FakeBluez, FakeDevice, Reply};
use common::{PrivateBus, eventually};
use serde_json::{Value, json};
use splits::protocol::{BAS_LEVEL_UUID, HATSU_CONTROL_UUID, SPLIT_BATTERY_PEER_UUID};
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(5);

/// A running `splitsd` that already shows a fake Hatsu: left 64%, right 58%.
struct Desktop {
    programs: PathBuf,
    session: PrivateBus,
    system: PrivateBus,
    keyboard: FakeDevice,
    left: Arc<Attribute>,
    right: Arc<Attribute>,
    charger: Arc<Attribute>,
    daemon: Child,
    _bluez: FakeBluez,
}

impl Desktop {
    async fn start() -> Self {
        assert!(
            !Path::new("/sys/class/hidraw").exists(),
            "real devices are visible, run scripts/verify.sh instead"
        );
        let programs = PathBuf::from(
            std::env::var_os("SPLITS_BIN_DIR").expect("SPLITS_BIN_DIR names the programs"),
        );
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let bluez = FakeBluez::start(&system).await;
        let keyboard = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:01").await;
        let left = keyboard
            .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![64]))
            .await;
        let right = keyboard
            .characteristic(SPLIT_BATTERY_PEER_UUID, Reply::Value(vec![1, 1, 58, 0]))
            .await;
        let charger = keyboard
            .characteristic(HATSU_CONTROL_UUID, control(0x04))
            .await;
        let daemon = command(&programs, "splitsd", &session, &system)
            .spawn()
            .unwrap();
        let desktop = Self {
            programs,
            session,
            system,
            keyboard,
            left,
            right,
            charger,
            daemon,
            _bluez: bluez,
        };
        // `splits status` would read the keyboard itself until the daemon is there.
        let bus = desktop.session.connect().await;
        eventually("splitsd shows the keyboard", LIMIT, async || {
            bus.call_method(Some(BUS_NAME), OBJ_PATH, Some(IFACE_NAME), "GetState", &())
                .await
                .is_ok_and(|reply| {
                    let state: String = reply.body().deserialize().unwrap();
                    state.contains(r#""level":64"#)
                })
        })
        .await;
        desktop
    }

    /// Run `splits` with `args` and return its exit code, stdout and stderr.
    async fn splits(&self, args: &[&str]) -> (i32, String, String) {
        let mut splits = command(&self.programs, "splits", &self.session, &self.system);
        let output = timeout(Duration::from_secs(15), splits.args(args).output())
            .await
            .unwrap_or_else(|_| panic!("splits {args:?} never returned"))
            .unwrap();
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    async fn json(&self, args: &[&str]) -> Value {
        let (code, stdout, stderr) = self.splits(args).await;
        assert_eq!(code, 0, "splits {args:?}: {stderr}");
        serde_json::from_str(&stdout).unwrap()
    }
}

fn command(programs: &Path, name: &str, session: &PrivateBus, system: &PrivateBus) -> Command {
    let mut command = Command::new(programs.join(name));
    command
        // Without the caller's SPLITS_* settings.
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", session.address())
        .env("DBUS_SYSTEM_BUS_ADDRESS", system.address())
        .kill_on_drop(true);
    command
}

/// A Hatsu control value: charging over USB, with this limit policy byte.
fn control(limit: u8) -> Reply {
    let mut value = vec![0; 22];
    value[0] = 5;
    value[19] = 1;
    value[20] = 0x81;
    value[21] = limit;
    Reply::Value(value)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the sandbox from scripts/verify.sh"]
async fn status_and_waybar_follow_the_keyboard_until_it_disconnects() {
    let mut desktop = Desktop::start().await;
    let state = desktop.json(&["status"]).await;
    assert_eq!(state["model"], "Hatsu");
    assert_eq!(state["right"]["level"], 58);
    assert_eq!(state["charger"]["can_stop"], true);
    let waybar = desktop.json(&["waybar"]).await;
    assert_eq!(waybar["text"], "󰌌 L 64%⚡ R 58%");

    desktop.keyboard.set_connected(false).await;
    eventually("the disconnect", LIMIT, async || {
        desktop.json(&["waybar"]).await["class"] == json!(["disconnected"])
    })
    .await;

    let pid = desktop.daemon.id().unwrap() as libc::pid_t;
    // SAFETY: the target is our own unreaped child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let status = timeout(LIMIT, desktop.daemon.wait()).await.unwrap();
    assert!(status.unwrap().success());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the sandbox from scripts/verify.sh"]
async fn an_idle_daemon_leaves_the_keyboard_alone() {
    let desktop = Desktop::start().await;
    // Any poll after startup used to trigger the next one through its own reads.
    desktop.json(&["refresh"]).await;
    let settled = desktop.left.reads();
    sleep(Duration::from_secs(4)).await;
    assert_eq!(
        desktop.left.reads(),
        settled,
        "splitsd read the keyboard again before its 10 second interval"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the sandbox from scripts/verify.sh"]
async fn watch_prints_the_current_state_and_then_each_change() {
    let mut desktop = Desktop::start().await;
    let mut watch = command(
        &desktop.programs,
        "splits",
        &desktop.session,
        &desktop.system,
    )
    .arg("watch")
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut lines = BufReader::new(watch.stdout.take().unwrap()).lines();
    let mut next_state = async || {
        let line = timeout(LIMIT, lines.next_line()).await.expect("no line");
        serde_json::from_str::<Value>(&line.unwrap().unwrap()).unwrap()
    };
    assert_eq!(next_state().await["left"]["level"], 64);
    desktop.left.set_read(Reply::Value(vec![63]));
    let refreshed = desktop.json(&["refresh"]).await;
    assert_eq!(refreshed["left"]["level"], 63);
    assert_eq!(next_state().await["left"]["level"], 63);
    desktop.daemon.kill().await.unwrap();
    assert_eq!(next_state().await["connected"], false);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the sandbox from scripts/verify.sh"]
async fn low_battery_alerts_escalate_once_on_the_desktop() {
    let desktop = Desktop::start().await;
    let mut notifications = common::desktop::notifications(&desktop.session, false).await;
    for (level, urgency) in [(20, 1), (10, 2)] {
        desktop.right.set_read(Reply::Value(vec![1, 1, level, 0]));
        assert_eq!(desktop.json(&["refresh"]).await["right"]["level"], level);
        let alert = notifications.next().await;
        assert_eq!(alert.urgency, urgency);
        assert!(alert.summary.contains("Right battery low"));
        desktop.json(&["refresh"]).await;
        assert!(notifications.calls.try_recv().is_err(), "alerted twice");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the sandbox from scripts/verify.sh"]
async fn charger_commands_reach_the_keyboard_and_report_failures() {
    let desktop = Desktop::start().await;
    // The keyboard accepts the write but keeps its old policy.
    let (code, _, stderr) = desktop.splits(&["set", "limit80", "on"]).await;
    assert_eq!(code, 1);
    assert!(stderr.contains("Could not verify"), "{stderr}");

    desktop.charger.set_read(control(0x03));
    let state = desktop.json(&["set", "limit80", "on"]).await;
    assert_eq!(state["charger"]["limit80_effective"], true);
    desktop.json(&["do", "stop-charging"]).await;
    let sent: Vec<&[u8]> = vec![b"limit:\x01", b"limit:\x01", b"stop"];
    assert_eq!(desktop.charger.writes(), sent);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the sandbox from scripts/verify.sh"]
async fn a_keyboard_that_stops_answering_freezes_nothing() {
    let desktop = Desktop::start().await;
    desktop.left.set_read(Reply::Hang);
    tokio::join!(
        async {
            let refreshed = desktop.json(&["refresh"]).await;
            assert_eq!(refreshed["connected"], true);
        },
        async {
            sleep(Duration::from_millis(500)).await;
            let asked = Instant::now();
            let cached = desktop.json(&["status"]).await;
            assert!(asked.elapsed() < Duration::from_secs(1), "status waited");
            assert_eq!(cached["left"]["level"], 64);
        }
    );
}
