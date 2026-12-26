mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use common::TempDir;
use splits::protocol::{
    HalfBattery, KeyboardState, decode_ble_split_battery, merge_keyboard_states,
};
use splits::usb::{UsbRoots, scan_usb_keyboards_in};

// usb_battery_report_desc in zmk-config/src/usb_battery.c, with both report IDs expanded.
const DESCRIPTOR: &[u8] = &[
    0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x06, 0x09, 0x20, 0x15, 0x01, 0x25, 0x65,
    0x75, 0x08, 0x95, 0x01, 0x81, 0x02, 0x05, 0x85, 0x09, 0x44, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01,
    0x81, 0x02, 0x75, 0x07, 0x81, 0x03, 0x05, 0x0c, 0x09, 0xe2, 0x75, 0x01, 0x81, 0x02, 0x75, 0x07,
    0x81, 0x03, 0x06, 0x00, 0xff, 0x09, 0x01, 0x85, 0x02, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x03,
    0xb1, 0x02, 0xc0,
];

struct Fixture {
    dir: TempDir,
    roots: UsbRoots,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new();
        let roots = UsbRoots {
            sys_hidraw: dir.path().join("sys/class/hidraw"),
            dev: dir.path().join("dev"),
        };
        fs::create_dir_all(&roots.sys_hidraw).unwrap();
        fs::create_dir(&roots.dev).unwrap();
        Self { dir, roots }
    }

    fn keyboard(&self, port: u8, product: &str) -> PathBuf {
        let usb = self.dir.path().join(format!("sys/devices/usb1/1-{port}"));
        fs::create_dir_all(&usb).unwrap();
        let hub = usb.parent().unwrap();
        fs::write(hub.join("idVendor"), "1d6b\n").unwrap();
        fs::write(hub.join("idProduct"), "0002\n").unwrap();
        fs::write(hub.join("product"), "USB root hub\n").unwrap();
        fs::write(usb.join("idVendor"), "1d50\n").unwrap();
        fs::write(usb.join("idProduct"), "615e\n").unwrap();
        fs::write(usb.join("product"), format!("{product}\n")).unwrap();
        usb
    }

    fn interface(&self, usb: &Path, number: u8, minor: u8) -> PathBuf {
        let port = usb.file_name().unwrap().to_str().unwrap();
        let iface = usb.join(format!("{port}:1.{number}"));
        let hid = iface.join(format!("0003:1D50:615E.{minor:04X}"));
        let name = format!("hidraw{minor}");
        let raw = hid.join("hidraw").join(&name);
        fs::create_dir_all(&raw).unwrap();
        fs::write(iface.join("bInterfaceNumber"), format!("{number:02x}\n")).unwrap();
        fs::write(hid.join("report_descriptor"), DESCRIPTOR).unwrap();
        symlink("../..", raw.join("device")).unwrap();
        symlink(raw, self.roots.sys_hidraw.join(&name)).unwrap();
        // A regular file fails HIDIOCGFEATURE, forcing the power_supply fallback.
        fs::File::create(self.roots.dev.join(name)).unwrap();
        hid
    }

    fn scan(&self, filter: &str) -> Vec<KeyboardState> {
        scan_usb_keyboards_in(&self.roots.sys_hidraw, &self.roots.dev, filter)
    }
}

fn supply(hid: &Path, name: &str, capacity: &str, status: &str) -> PathBuf {
    let path = hid.join("power_supply").join(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("capacity"), format!("{capacity}\n")).unwrap();
    fs::write(path.join("status"), format!("{status}\n")).unwrap();
    path
}

#[test]
fn groups_by_usb_device_and_orders_halves_by_interface() {
    let f = Fixture::new();
    let first = f.keyboard(1, "Hatsu Left");
    let second = f.keyboard(2, "Hatsu Left");
    let zen = f.keyboard(3, "Corneish Zen");
    supply(&f.interface(&first, 2, 1), "hid-right", "0", "Discharging");
    supply(&f.interface(&first, 1, 8), "hid-left", "100", "Charging");
    supply(&f.interface(&second, 1, 4), "hid-left", "42", "Full");
    supply(&f.interface(&zen, 1, 3), "hid-left", "19", "Not charging");

    let states = f.scan("");
    assert_eq!(states.len(), 3);
    let first = &states[0];
    assert!(first.connected);
    assert_eq!(first.transport, "usb");
    assert_eq!(first.name.as_deref(), Some("Hatsu Left"));
    assert_eq!(first.model.as_deref(), Some("Hatsu"));
    assert_eq!(first.left.level, Some(100));
    assert_eq!(first.left.source.as_deref(), Some("usb-sysfs"));
    assert_eq!(first.left.charging, Some(true));
    assert_eq!(first.left.power_source.as_deref(), Some("USB"));
    assert_eq!(first.right.level, Some(0));
    assert_eq!(first.right.charging, Some(false));
    assert_eq!(first.lowest_level, Some(0));
    assert!(first.any_charging && first.any_low);
    assert_eq!(states[1].left.level, Some(42));
    assert_eq!(states[1].left.charging, Some(false));
    assert_eq!(states[1].right, HalfBattery::default());
    assert_eq!(states[2].left.charging, Some(false));
    assert_eq!(f.scan("EisH z"), [states[2].clone()]);
    assert!(f.scan("Tractyl").is_empty());
}

#[test]
fn skips_unrelated_hid_and_incomplete_device_trees() {
    let f = Fixture::new();
    let usb = f.keyboard(1, "Tractyl");
    let ordinary = f.interface(&usb, 0, 0);
    fs::write(ordinary.join("report_descriptor"), b"\x05\x01\x09\x06").unwrap();
    let bad_iface = f.interface(&usb, 1, 1);
    fs::write(bad_iface.parent().unwrap().join("bInterfaceNumber"), "xx").unwrap();
    let truncated = f.interface(&usb, 2, 2);
    fs::write(truncated.join("report_descriptor"), &DESCRIPTOR[..50]).unwrap();
    let other = f.keyboard(2, "Zen");
    f.interface(&other, 1, 3);
    fs::remove_file(other.join("idVendor")).unwrap();
    let missing = f.interface(&f.keyboard(3, "Hatsu"), 1, 4);
    fs::remove_file(missing.join("report_descriptor")).unwrap();
    assert_eq!(f.scan(""), []);
    fs::remove_dir_all(&f.roots.sys_hidraw).unwrap();
    assert!(f.scan("").is_empty());
}

#[test]
fn missing_hidraw_and_bad_sysfs_data_do_not_invent_measurements() {
    let f = Fixture::new();
    let usb = f.keyboard(1, "Tracktyl");
    let left = f.interface(&usb, 1, 3);
    fs::remove_file(f.roots.dev.join("hidraw3")).unwrap();
    supply(&left, "a", "101", "Charging");
    supply(&left, "b", "broken", "Charging");
    supply(&left, "c", "57", "Unknown");
    let right = f.interface(&usb, 2, 5);
    let missing = supply(&right, "hid", "80", "Charging");
    fs::remove_file(missing.join("capacity")).unwrap();
    supply(&right, "invalid", "255", "Full");
    let states = f.scan("");
    assert_eq!(states.len(), 1);
    let state = &states[0];
    assert_eq!(state.model.as_deref(), Some("Tractyl"));
    assert_eq!(state.left.level, Some(57));
    assert_eq!(state.left.charging, None);
    assert_eq!(state.right, HalfBattery::default());
    assert_eq!(state.lowest_level, Some(57));
    assert!(!state.any_low && !state.any_charging);
}

#[test]
fn unnamed_keyboards_require_an_empty_filter() {
    let f = Fixture::new();
    let usb = f.keyboard(1, "Hatsu");
    f.interface(&usb, 1, 0);
    let product = usb.join("product");
    fs::remove_file(&product).unwrap();
    assert!(f.scan("Hatsu").is_empty());
    assert_eq!(f.scan("")[0].name.as_deref(), Some("ZMK Keyboard"));

    fs::write(&product, " \n").unwrap();
    assert!(f.scan("ZMK").is_empty());
    assert_eq!(f.scan("")[0].name.as_deref(), Some("ZMK Keyboard"));
}

#[test]
fn cached_right_capacity_cannot_revive_an_explicitly_absent_ble_peer() {
    let f = Fixture::new();
    let usb = f.keyboard(1, "Hatsu");
    supply(&f.interface(&usb, 1, 0), "left", "78", "Full");
    supply(&f.interface(&usb, 2, 1), "right", "8", "Discharging");
    let mut ble = KeyboardState {
        connected: true,
        name: Some("Hatsu Left".into()),
        transport: "ble".into(),
        ..Default::default()
    };
    // Without a peer characteristic the sysfs fallback is still useful.
    let fallback = merge_keyboard_states(Some(ble.clone()), f.scan(""), true, 20, None);
    assert_eq!(fallback.right.level, Some(8));
    assert!(fallback.any_low);

    ble.right = decode_ble_split_battery(&[1, 0, 0, 0]).unwrap();
    let state = merge_keyboard_states(Some(ble), f.scan(""), true, 20, None);
    assert!(!state.right.available);
    assert_eq!(state.right.level, None);
    assert_eq!(state.lowest_level, Some(78));
    assert!(!state.any_low);
}

#[tokio::test]
async fn unplug_during_capacity_read_does_not_hide_the_next_keyboard() {
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Command;
    use std::time::Duration;

    let f = Fixture::new();
    let unplug = f.keyboard(1, "Hatsu");
    let left = f.interface(&unplug, 1, 0);
    supply(&left, "left", "37", "Charging");
    let right = f.interface(&unplug, 2, 1);
    let capacity = supply(&right, "right", "", "").join("capacity");
    fs::remove_file(&capacity).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&capacity)
            .status()
            .unwrap()
            .success()
    );
    let other = f.interface(&f.keyboard(2, "Zen"), 1, 2);
    supply(&other, "left", "55", "Discharging");

    // Opening the writer succeeds only when the scan has reached this file.
    // Hold it open until unplug so even the already-read left half is stale.
    let roots = f.roots.clone();
    let scan = std::thread::spawn(move || scan_usb_keyboards_in(&roots.sys_hidraw, &roots.dev, ""));
    let mut writer = None;
    common::eventually(
        "scan reading capacity",
        Duration::from_secs(3),
        async || {
            writer = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&capacity)
                .ok();
            writer.is_some()
        },
    )
    .await;
    fs::remove_dir_all(unplug).unwrap();
    drop(writer);

    let states = scan.join().unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].name.as_deref(), Some("Zen"));
    assert_eq!(states[0].left.level, Some(55));
}
