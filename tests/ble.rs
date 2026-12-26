mod common;

use common::PrivateBus;
use common::bluez::{FakeBluez, Reply};
use splits::ble::BluezBackend;
use splits::protocol::{BAS_LEVEL_UUID, CPF_DESCRIPTOR_UUID, HATSU_CONTROL_UUID};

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

    let state = BluezBackend::new(bus.connect().await, String::new())
        .poll()
        .await
        .expect("the keyboard is connected");
    assert_eq!(state.left.level, Some(84));
    assert_eq!(state.right.level, Some(61));
    assert_eq!(state.ble_address.as_deref(), Some("AA:BB:CC:DD:EE:01"));

    keyboard.set_connected(false).await;
    let backend = BluezBackend::new(bus.connect().await, String::new());
    assert!(backend.poll().await.is_none());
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
    assert!(err.contains("Not Authorized"), "{err}");
}
