mod common;

use std::sync::Arc;
use std::time::Duration;

use common::PrivateBus;
use common::bluez::{Attribute, FakeBluez, Reply};
use splits::ble::{BluezBackend, CommandError};
use splits::protocol::{
    BAS_BLS_UUID, BAS_LEVEL_UUID, CPF_DESCRIPTOR_UUID, HATSU_CONTROL_UUID, SPLIT_BATTERY_PEER_UUID,
    ZMK_STUDIO_SERVICE_UUID,
};
use tokio::time::timeout;

const GUARD: Duration = Duration::from_secs(1);
const SHORT: Duration = Duration::from_millis(150);
const LONG: Duration = Duration::from_secs(3);

fn limit_status(flags: u8) -> Reply {
    let mut status = vec![0; 22];
    status[19] = 1;
    status[20] = 0x80;
    status[21] = flags;
    Reply::Value(status)
}

async fn hatsu_control(bluez: &FakeBluez) -> Arc<Attribute> {
    bluez
        .device("Hatsu", "AA:BB:CC:DD:EE:01")
        .await
        .characteristic(HATSU_CONTROL_UUID, limit_status(0))
        .await
}

#[tokio::test]
async fn a_single_battery_level_needs_a_matching_filter_or_another_zmk_hint() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Travel Board", "AA:BB:CC:DD:EE:01").await;
    device.battery(12).await;
    let client = bus.connect().await;
    let filtered = BluezBackend::new(client.clone(), "aVeL".into());
    assert!(filtered.poll().await.is_none());

    let level = device
        .characteristic(&BAS_LEVEL_UUID.to_uppercase(), Reply::Value(vec![73]))
        .await;
    let unfiltered = BluezBackend::new(client.clone(), String::new());
    assert!(unfiltered.poll().await.is_none());
    assert_eq!(level.reads(), 0);
    assert_eq!(filtered.poll().await.unwrap().left.level, Some(73));

    device
        .service(&ZMK_STUDIO_SERVICE_UUID.to_uppercase())
        .await;
    level.set_read(Reply::Error("Not available"));
    let state = unfiltered.poll().await.unwrap();
    assert_eq!(state.left.level, Some(12));
    assert!(state.any_low);
    assert!(!state.right.available);
    let other = BluezBackend::new(client, "Zen".into());
    assert!(other.poll().await.is_none());
    assert_eq!(level.reads(), 2);
}

#[tokio::test]
async fn poll_selects_one_connected_keyboard_and_never_reads_disconnected_objects() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let client = bus.connect().await;
    let backend = BluezBackend::new(client.clone(), String::new());
    let zen = bluez.device("Zen", "AA:BB:CC:DD:EE:01").await;
    let levels = [
        zen.characteristic(BAS_LEVEL_UUID, Reply::Value(vec![60]))
            .await,
        zen.characteristic(BAS_LEVEL_UUID, Reply::Value(vec![70]))
            .await,
    ];
    let board = bluez.device("Tractyl", "AA:BB:CC:DD:EE:02").await;
    board.battery(48).await;
    let bls = board
        .characteristic(BAS_BLS_UUID, Reply::Value(vec![0, 35, 0]))
        .await;
    let relay = bluez.device("Tractyl BT", "AA:BB:CC:DD:EE:03").await;
    let peer = relay
        .characteristic(SPLIT_BATTERY_PEER_UUID, Reply::Value(vec![1, 1, 68, 1]))
        .await;
    let hatsu = bluez.device("Hatsu", "AA:BB:CC:DD:EE:04").await;
    let ctrl = hatsu
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 20]))
        .await;

    let state = backend.poll().await.unwrap();
    assert_eq!(state.ble_path.as_deref(), Some(hatsu.path.as_str()));
    assert!(state.charger.supported);
    assert_eq!(state.charger.limit80_policy, None);
    assert!(!state.left.available && !state.right.available);
    assert_eq!((levels[0].reads(), bls.reads(), peer.reads()), (0, 0, 0));

    let filtered = BluezBackend::new(client, "tractyl".into());
    let state = filtered.poll().await.unwrap();
    assert_eq!(state.name.as_deref(), Some("Tractyl BT"));
    assert_eq!(state.model.as_deref(), Some("Tractyl"));
    assert!(!state.left.available);
    assert_eq!(state.right.level, Some(68));
    assert_eq!(state.right.power_source.as_deref(), Some("USB"));

    hatsu.set_connected(false).await;
    relay.set_connected(false).await;
    let state = backend.poll().await.unwrap();
    assert_eq!(state.left.level, Some(48));
    assert_eq!(state.left.charging, Some(true));
    assert!(!state.right.available);

    board.set_connected(false).await;
    let state = backend.poll().await.unwrap();
    assert_eq!(state.model.as_deref(), Some("Corneish Zen"));
    assert_eq!((state.left.level, state.right.level), (Some(60), Some(70)));
    assert_eq!((ctrl.reads(), peer.reads(), bls.reads()), (1, 1, 1));
}

#[tokio::test]
async fn hatsu_uses_the_peer_relay_and_falls_back_to_independent_readings() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:01").await;
    device
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![80]))
        .await;
    device
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![50]))
        .await;
    let bls = device
        .characteristic(BAS_BLS_UUID, Reply::Value(vec![0, 81, 0]))
        .await;
    let peer = device
        .characteristic(SPLIT_BATTERY_PEER_UUID, Reply::Value(vec![1, 1, 14, 3]))
        .await;
    let mut charging = vec![0; 22];
    charging[0] = 5;
    charging[19] = 1;
    charging[20] = 0x84;
    charging[21] = 0x03;
    let ctrl = device
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(charging))
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new());

    let state = backend.poll().await.unwrap();
    assert!(state.connected);
    assert_eq!(state.transport, "ble");
    assert_eq!(state.model.as_deref(), Some("Hatsu"));
    assert_eq!(state.left.charging, Some(false)); // BLS takes precedence
    assert_eq!(state.right.level, Some(14));
    assert_eq!(state.right.power_source.as_deref(), Some("Qi"));
    assert_eq!(state.lowest_level, Some(14));
    assert!(state.any_charging && !state.any_low);
    assert!(state.charger.can_stop);
    assert_eq!(state.charger.limit80_policy.as_deref(), Some("on"));

    bls.set_read(Reply::Error("Unavailable"));
    peer.set_read(Reply::Value(vec![1, 0, 0, 0])); // explicitly offline
    let state = backend.poll().await.unwrap();
    assert_eq!(state.left.charging, Some(true));
    assert_eq!(state.left.power_source.as_deref(), Some("Qi"));
    assert!(!state.right.available);
    assert_eq!(state.lowest_level, Some(80));

    ctrl.set_read(Reply::Error("Stale sample"));
    peer.set_read(Reply::Error("Not authorized"));
    let state = backend.poll().await.unwrap();
    assert!(!state.charger.supported);
    assert_eq!(state.left.charging, None);
    assert_eq!((state.left.level, state.right.level), (Some(80), Some(50)));
    assert_eq!(state.right.charging, None);
    assert_eq!(ctrl.reads(), 4, "a refused read is retried once");
}

#[tokio::test]
async fn one_refused_control_read_does_not_hide_the_charger() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    ctrl.queue_reads([Reply::Error("Stale sample"), limit_status(0x03)]);
    let backend = BluezBackend::new(bus.connect().await, String::new());
    let state = backend.poll().await.unwrap();
    assert!(state.charger.supported);
    assert_eq!(state.charger.limit80_effective, Some(true));
    assert_eq!(ctrl.reads(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn poll_reads_both_halves_in_descriptor_order() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Corneish Zen", "AA:BB:CC:DD:EE:01").await;
    let right = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![61]))
        .await;
    keyboard
        .descriptor(
            &right,
            CPF_DESCRIPTOR_UUID,
            Reply::Value(vec![4, 0, 0xAD, 0x27, 1, 1, 0]),
        )
        .await;
    let left = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![84]))
        .await;
    keyboard
        .descriptor(
            &left,
            CPF_DESCRIPTOR_UUID,
            Reply::Value(vec![4, 0, 0xAD, 0x27, 1, 0, 0]),
        )
        .await;

    let backend = BluezBackend::new(bus.connect().await, String::new());
    let state = backend.poll().await.expect("the keyboard is connected");
    assert_eq!(state.left.level, Some(84));
    assert_eq!(state.right.level, Some(61));
    assert_eq!(state.ble_address.as_deref(), Some("AA:BB:CC:DD:EE:01"));

    left.set_read(Reply::Error("Read failed"));
    let state = backend.poll().await.unwrap();
    assert_eq!((state.left.level, state.right.level), (None, Some(61)));
    assert!(!state.left.available);

    keyboard.set_connected(false).await;
    assert!(backend.poll().await.is_none());
}

#[tokio::test]
async fn incomplete_descriptors_use_handle_order_for_both_halves() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Zen", "AA:BB:CC:DD:EE:01").await;
    let left = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![37]))
        .await;
    keyboard
        .descriptor(
            &left,
            CPF_DESCRIPTOR_UUID,
            Reply::Value(vec![4, 0, 0xAD, 0x27, 1, 2, 0]),
        )
        .await;
    let right = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![75]))
        .await;
    let cpf = keyboard
        .descriptor(&right, CPF_DESCRIPTOR_UUID, Reply::Error("Read failed"))
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    let state = backend.poll().await.unwrap();
    assert_eq!((state.left.level, state.right.level), (Some(37), Some(75)));

    cpf.set_read(Reply::Value(vec![4, 0, 0xAD, 0x27, 1, 1, 0]));
    let state = backend.poll().await.unwrap();
    assert_eq!((state.left.level, state.right.level), (Some(75), Some(37)));
}

#[tokio::test]
async fn invalid_bluez_percentage_is_not_reported_as_a_battery_level() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Zen", "AA:BB:CC:DD:EE:01").await;
    keyboard.service(ZMK_STUDIO_SERVICE_UUID).await;
    keyboard.battery(255).await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    let state = backend.poll().await.unwrap();
    assert_eq!(state.lowest_level, None);
    assert!(!state.left.available);
}

#[tokio::test]
async fn invalid_first_level_does_not_move_the_second_to_the_left() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Zen", "AA:BB:CC:DD:EE:01").await;
    keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![255]))
        .await;
    keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![13]))
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    let state = backend.poll().await.unwrap();
    assert_eq!((state.left.level, state.right.level), (None, Some(13)));
    assert!(state.any_low);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_charging_writes_the_stop_command() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:02").await;
    let control = keyboard
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;

    let backend = BluezBackend::new(bus.connect().await, String::new());
    backend.stop_charging().await.unwrap();
    assert_eq!(control.writes(), vec![b"stop".to_vec()]);

    control.set_write(Reply::Error("Not Authorized"));
    let err = backend.stop_charging().await.unwrap_err();
    assert!(err.to_string().contains("Not Authorized"), "{err}");
}

#[tokio::test]
async fn stop_rechecks_the_keyboard_after_disconnect_and_failed_discovery() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let device = bluez.device("Hatsu", "AA:BB:CC:DD:EE:01").await;
    let control = device
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 20]))
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    assert!(backend.poll().await.unwrap().charger.supported);
    bluez.connection.release_name("org.bluez").await.unwrap();
    assert!(backend.poll().await.is_none());
    device.set_connected(false).await;
    bluez.connection.request_name("org.bluez").await.unwrap();

    assert!(backend.stop_charging().await.is_err());
    assert!(control.writes().is_empty());
    device.set_connected(true).await;
    backend.stop_charging().await.unwrap();
    assert_eq!(control.writes(), [b"stop"]);
    assert_eq!(control.reads(), 1, "stop does not need a telemetry poll");
}

#[tokio::test]
async fn limit_uses_the_current_keyboard_even_without_an_intervening_poll() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let old = bluez.device("Hatsu", "AA:BB:CC:DD:EE:01").await;
    let stale = old
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;
    let client = bus.connect().await;
    let backend = BluezBackend::new(client.clone(), String::new());
    assert!(backend.poll().await.unwrap().charger.supported);
    old.set_connected(false).await;
    let current = bluez.device("Hatsu 2", "AA:BB:CC:DD:EE:02").await;
    let control = current
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;

    backend.set_charge_limit("default").await.unwrap();
    assert!(stale.writes().is_empty());
    assert_eq!(control.writes(), [b"limit:\x00"]);
    let filtered = BluezBackend::new(client, "Zen".into());
    assert!(filtered.set_charge_limit("on").await.is_err());
    assert!(filtered.stop_charging().await.is_err());
    assert_eq!(control.writes().len(), 1);
}

#[tokio::test]
async fn unresponsive_bluez_cannot_block_discovery() {
    let bus = PrivateBus::start();
    // Own the name but never dispatch GetManagedObjects.
    let stalled = bus.connect().await;
    stalled.request_name("org.bluez").await.unwrap();
    let backend = BluezBackend::new(bus.connect().await, String::new()).with_timeouts(SHORT, LONG);
    let state = timeout(GUARD, backend.poll()).await.expect("poll hung");
    assert!(state.is_none());
    let err = timeout(GUARD, backend.stop_charging())
        .await
        .expect("stop hung")
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
}

#[tokio::test]
async fn a_read_timeout_keeps_partial_data_and_skips_remaining_reads_until_next_poll() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Hatsu", "AA:BB:CC:DD:EE:01").await;
    keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![47]))
        .await;
    let stalled = keyboard.characteristic(BAS_LEVEL_UUID, Reply::Hang).await;
    let ctrl = keyboard
        .characteristic(HATSU_CONTROL_UUID, Reply::Value(vec![0; 22]))
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new()).with_timeouts(SHORT, LONG);
    let state = timeout(GUARD, backend.poll())
        .await
        .expect("read hung")
        .unwrap();
    assert_eq!((state.left.level, state.right.level), (Some(47), None));
    assert_eq!((stalled.reads(), ctrl.reads()), (1, 0));

    stalled.set_read(Reply::Value(vec![63]));
    let state = backend.poll().await.unwrap();
    assert_eq!(state.right.level, Some(63));
    assert!(state.charger.supported);
}

#[tokio::test]
async fn poll_deadline_can_cut_short_a_descriptor_read() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Zen", "AA:BB:CC:DD:EE:01").await;
    let left = keyboard
        .characteristic(BAS_LEVEL_UUID, Reply::Value(vec![75]))
        .await;
    let desc = keyboard
        .descriptor(
            &left,
            CPF_DESCRIPTOR_UUID,
            Reply::Value(vec![4, 0, 0xAD, 0x27, 1, 0, 0]),
        )
        .await;
    // Both reads individually fit the call timeout. Together they exceed the poll deadline.
    left.set_read_delay(Duration::from_millis(200));
    desc.set_read_delay(Duration::from_millis(200));
    let right = keyboard.characteristic(BAS_LEVEL_UUID, Reply::Hang).await;
    keyboard
        .descriptor(&right, CPF_DESCRIPTOR_UUID, Reply::Hang)
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new())
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(350));
    let state = timeout(GUARD, backend.poll())
        .await
        .expect("poll exceeded its deadline")
        .unwrap();
    assert_eq!(state.left.level, Some(75));
    assert_eq!((desc.reads(), right.reads()), (1, 0));
}

#[tokio::test]
async fn a_write_timeout_reports_an_uncertain_result_and_never_retries() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    ctrl.set_write(Reply::Hang);
    let backend = BluezBackend::new(bus.connect().await, String::new()).with_timeouts(SHORT, LONG);
    let err = timeout(GUARD, backend.stop_charging())
        .await
        .expect("write hung")
        .unwrap_err();
    assert!(matches!(err, CommandError::Unconfirmed(_)), "{err}");
    assert_eq!(ctrl.writes(), [b"stop"]);
}

#[tokio::test]
async fn a_write_without_a_reply_is_uncertain_too() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    ctrl.set_write(Reply::Hang);
    let backend = BluezBackend::new(bus.connect().await, String::new());
    let stop = tokio::spawn(async move { backend.stop_charging().await });
    common::eventually("the write", GUARD, async || ctrl.writes() == [b"stop"]).await;
    bluez.connection.close().await.unwrap();
    let err = timeout(GUARD, stop).await.unwrap().unwrap().unwrap_err();
    assert!(matches!(err, CommandError::Unconfirmed(_)), "{err}");
}

#[tokio::test]
async fn limit_checks_saved_policy_effective_bit_and_storage_error() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    let backend = BluezBackend::new(bus.connect().await, String::new());

    for (policy, flags) in [
        ("on", 0x02),      // saved on, ineffective
        ("off", 0x05),     // saved off, still effective
        ("default", 0x08), // build default on, ineffective
        ("default", 0x01), // build default off, effective
        ("on", 0x09),      // effective, but policy is still default
        ("on", 0x23),      // storage error
    ] {
        ctrl.set_read(limit_status(flags));
        let result = backend.set_charge_limit(policy).await;
        assert!(
            result.is_err(),
            "{policy} with flags {flags:#04x} was accepted"
        );
    }

    let before = ctrl.writes().len();
    for (policy, flags) in [("default", 0x09), ("off", 0x0c), (" ON ", 0x03)] {
        ctrl.set_read(limit_status(flags));
        let state = backend.set_charge_limit(policy).await.unwrap();
        assert_eq!(state.limit80_effective, Some(flags & 1 != 0));
    }
    assert_eq!(
        &ctrl.writes()[before..],
        [b"limit:\x00", b"limit:\x02", b"limit:\x01"]
    );
}

#[tokio::test]
async fn old_firmware_supports_stop_but_never_gets_a_limit_write() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    for len in [20, 21] {
        ctrl.set_read(Reply::Value(vec![0; len]));
        let err = backend.set_charge_limit("off").await.unwrap_err();
        assert!(ctrl.writes().is_empty(), "{len}-byte firmware got a write");
        assert!(err.to_string().contains("support"), "{err}");
    }
    backend.stop_charging().await.unwrap();
    assert_eq!(ctrl.writes(), [b"stop"]);
}

#[tokio::test]
async fn limit_does_not_interrupt_an_existing_save() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    ctrl.queue_reads([limit_status(0x10), limit_status(0x03)]);
    let backend = BluezBackend::new(bus.connect().await, String::new());
    let err = backend.set_charge_limit("on").await.unwrap_err();
    assert!(err.to_string().contains("pending"), "{err}");
    assert!(matches!(err, CommandError::Failed(_)), "{err}");
    assert!(ctrl.writes().is_empty());
}

#[tokio::test]
async fn limit_retries_stale_samples_and_waits_for_flash_without_repeating_the_write() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    ctrl.queue_reads([
        Reply::Error("Stale sample"),
        limit_status(0x20), // an older storage error can be repaired by a new save
        limit_status(0x30), // previous result is still visible while busy
        Reply::Error("Stale sample"),
        limit_status(0x03),
    ]);
    let backend = BluezBackend::new(bus.connect().await, String::new()).with_timeouts(SHORT, LONG);
    let state = backend.set_charge_limit("on").await.unwrap();
    assert_eq!(state.limit80_pending, Some(false));
    assert_eq!(state.limit80_policy.as_deref(), Some("on"));
    assert_eq!(ctrl.reads(), 5);
    assert_eq!(ctrl.writes(), [b"limit:\x01"]);
}

#[tokio::test]
async fn limit_verification_distinguishes_unreadable_status_from_a_pending_save() {
    for (reply, expected) in [
        (Reply::Hang, "timed out"),
        (Reply::Error("Stale sample"), "Could not read"),
        (limit_status(0x10), "still pending"),
    ] {
        // A read that timed out can still reach the fake later, so don't share one.
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus).await;
        let ctrl = hatsu_control(&bluez).await;
        ctrl.queue_reads([limit_status(0), reply]);
        let backend =
            BluezBackend::new(bus.connect().await, String::new()).with_timeouts(SHORT, LONG);
        let err = timeout(GUARD, backend.set_charge_limit("default"))
            .await
            .expect("verification hung")
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert!(matches!(err, CommandError::Unconfirmed(_)), "{err}");
        assert_eq!(ctrl.writes(), [b"limit:\x00"]);
    }
}

#[tokio::test]
async fn limit_rejects_bad_input_and_propagates_a_refused_write_without_retrying() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let ctrl = hatsu_control(&bluez).await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    assert!(backend.set_charge_limit("invalid").await.is_err());
    assert!(ctrl.writes().is_empty());
    assert_eq!(ctrl.reads(), 0);

    ctrl.set_write(Reply::Error("Not Authorized"));
    let err = backend.set_charge_limit("on").await.unwrap_err();
    assert!(err.to_string().contains("Not Authorized"), "{err}");
    assert_eq!(ctrl.writes(), [b"limit:\x01"]);
    assert_eq!(ctrl.reads(), 1);
}

#[tokio::test]
async fn a_poll_that_ran_out_of_time_does_not_wait_to_retry_the_control_read() {
    let bus = PrivateBus::start();
    let bluez = FakeBluez::start(&bus).await;
    let keyboard = bluez.device("Hatsu Left", "AA:BB:CC:DD:EE:01").await;
    keyboard.characteristic(BAS_LEVEL_UUID, Reply::Hang).await;
    let ctrl = keyboard
        .characteristic(HATSU_CONTROL_UUID, limit_status(0))
        .await;
    let backend = BluezBackend::new(bus.connect().await, String::new()).with_timeouts(LONG, SHORT);
    let start = tokio::time::Instant::now();
    assert!(backend.poll().await.unwrap().connected);
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(ctrl.reads(), 0);
}
