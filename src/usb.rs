use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::oneshot::{self, error::TryRecvError};
use tokio::time::timeout;

use crate::protocol::{
    HalfBattery, KeyboardState, decode_usb_feature2, infer_model, is_zmk_usb_battery_descriptor,
};

// Linux hidraw ioctl: HIDIOCGFEATURE(4) = _IOC(_IOC_READ|_IOC_WRITE, 'H', 0x07, 4)
const HIDIOCGFEATURE_4: libc::Ioctl = ((3u32 << 30) | (4u32 << 16) | ((b'H' as u32) << 8) | 0x07) as libc::Ioctl;

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_hidraw_feature2(dev_path: &Path) -> Option<HalfBattery> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(dev_path)
        .ok()?;
    let mut buf = [2u8, 0, 0, 0];
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), HIDIOCGFEATURE_4, buf.as_mut_ptr()) };
    decode_hidraw_reply(rc, buf)
}

fn decode_hidraw_reply(rc: libc::c_int, buf: [u8; 4]) -> Option<HalfBattery> {
    if rc != buf.len() as libc::c_int {
        return None;
    }
    decode_usb_feature2(&buf)
}

fn read_sysfs_power_supply(hid_device_dir: &Path) -> Option<HalfBattery> {
    let ps_dir = hid_device_dir.join("power_supply");
    let mut entries: Vec<PathBuf> = fs::read_dir(&ps_dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    for entry in entries {
        let Some(cap_raw) = read_trimmed(&entry.join("capacity")) else {
            continue;
        };
        let Ok(level) = cap_raw.parse::<u8>() else {
            continue;
        };
        if level > 100 {
            continue;
        }
        let charging = read_trimmed(&entry.join("status")).and_then(|s| match s.to_lowercase().as_str() {
            "charging" => Some(true),
            "discharging" | "not charging" | "full" => Some(false),
            _ => None,
        });
        return Some(HalfBattery {
            available: true,
            level: Some(level),
            charging,
            power_source: None,
            source: Some("usb-sysfs".to_string()),
        });
    }
    None
}

fn find_usb_interface_info(hid_device_dir: &Path) -> Option<(PathBuf, u8, Option<String>)> {
    let resolved = fs::canonicalize(hid_device_dir).ok()?;
    let interface = resolved
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("bInterfaceNumber").is_file())?;
    let raw = read_trimmed(&interface.join("bInterfaceNumber"))?;
    let iface = u8::from_str_radix(&raw, 16).ok()?;

    // The interface belongs to its immediate USB parent. An upstream hub
    // also has vendor and product IDs and must never stand in for it.
    let usb_dir = interface.parent()?;
    if !usb_dir.join("idVendor").is_file() || !usb_dir.join("idProduct").is_file() {
        return None;
    }
    let product = read_trimmed(&usb_dir.join("product")).filter(|p| !p.is_empty());
    Some((usb_dir.to_path_buf(), iface, product))
}

/// Where to look for hidraw devices. Tests point this at fixture directories.
#[derive(Debug, Clone)]
pub struct UsbRoots {
    pub sys_hidraw: PathBuf,
    pub dev: PathBuf,
}

impl Default for UsbRoots {
    fn default() -> Self {
        Self {
            sys_hidraw: PathBuf::from("/sys/class/hidraw"),
            dev: PathBuf::from("/dev"),
        }
    }
}

pub fn scan_usb_keyboards(name_filter: &str) -> Vec<KeyboardState> {
    let roots = UsbRoots::default();
    scan_usb_keyboards_in(&roots.sys_hidraw, &roots.dev, name_filter)
}

pub fn scan_usb_keyboards_in(
    sys_hidraw_root: &Path,
    dev_root: &Path,
    name_filter: &str,
) -> Vec<KeyboardState> {
    let Ok(read_dir) = fs::read_dir(sys_hidraw_root) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read_dir.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();

    let mut grouped: BTreeMap<PathBuf, Vec<(u8, Option<String>, HalfBattery)>> = BTreeMap::new();
    let mut unreadable = HashSet::new();
    let filter_lower = name_filter.to_lowercase();

    for entry in entries {
        let hid_device = entry.join("device");
        let Some((usb_key, iface_num, product)) = find_usb_interface_info(&hid_device) else {
            continue;
        };
        let Ok(rdesc) = fs::read(hid_device.join("report_descriptor")) else {
            // Without this interface the other half could take its place.
            unreadable.insert(usb_key);
            continue;
        };
        if !is_zmk_usb_battery_descriptor(&rdesc) {
            continue;
        }
        if !filter_lower.is_empty()
            && product
                .as_deref()
                .is_none_or(|p| !p.to_lowercase().contains(&filter_lower))
        {
            continue;
        }

        let dev_name = entry.file_name().unwrap_or_default();
        let half = read_hidraw_feature2(&dev_root.join(dev_name))
            .or_else(|| read_sysfs_power_supply(&hid_device))
            .unwrap_or_default();

        grouped
            .entry(usb_key)
            .or_default()
            .push((iface_num, product, half));
    }

    let mut results = Vec::new();
    for (usb_dir, mut items) in grouped {
        // An unplug while reading either interface invalidates both snapshots.
        if !usb_dir.is_dir() || unreadable.contains(&usb_dir) {
            continue;
        }
        items.sort_by_key(|(iface, _, _)| *iface);
        let product = items
            .iter()
            .find_map(|(_, p, _)| p.clone())
            .unwrap_or_else(|| "ZMK Keyboard".to_string());
        let left = items.first().map(|(_, _, h)| h.clone()).unwrap_or_default();
        let right = items.get(1).map(|(_, _, h)| h.clone()).unwrap_or_default();
        let mut ks = KeyboardState {
            connected: true,
            model: infer_model(Some(&product)),
            name: Some(product),
            transport: "usb".to_string(),
            left,
            right,
            ..Default::default()
        };
        ks.refresh_derived();
        results.push(ks);
    }
    results
}

/// The kernel gives up on a USB request after five seconds.
const USB_TIMEOUT: Duration = Duration::from_secs(6);

/// Scans USB without letting a stuck device hold up the caller. Keeps a scan that
/// outlived its caller.
#[derive(Default)]
pub struct UsbScanner {
    running: Option<oneshot::Receiver<Vec<KeyboardState>>>,
}

impl UsbScanner {
    /// Finds nothing if the scan takes too long or an earlier one is still stuck.
    pub async fn scan(&mut self, roots: &UsbRoots, name_filter: &str) -> Vec<KeyboardState> {
        // An expired scan is out of date whenever it ends. Only make sure it is over.
        if let Some(expired) = &mut self.running
            && expired.try_recv() == Err(TryRecvError::Empty)
        {
            return Vec::new();
        }
        let (done, scan) = oneshot::channel();
        let filter = name_filter.to_string();
        let roots = roots.clone();
        // The runtime would wait for a blocking task when the process exits.
        std::thread::spawn(move || {
            let found = scan_usb_keyboards_in(&roots.sys_hidraw, &roots.dev, &filter);
            let _ = done.send(found);
        });
        let found = timeout(USB_TIMEOUT, self.running.insert(scan)).await;
        if found.is_ok() {
            self.running = None;
        }
        found.ok().and_then(Result::ok).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_feature_reads_allow_sysfs_fallback_but_explicit_absence_does_not() {
        for (rc, buf) in [
            (-1, [2, 0, 0, 0]),
            (0, [2, 0, 0, 0]),
            (1, [2, 0, 0, 0]),
            (2, [2, 1, 0, 0]),
            (3, [2, 1, 42, 0]),
        ] {
            assert_eq!(decode_hidraw_reply(rc, buf), None, "ioctl returned {rc}");
        }
        let absent = decode_hidraw_reply(4, [2, 0, 0, 0]).unwrap();
        assert!(!absent.available);
        assert_eq!(absent.level, None);
        let empty = decode_hidraw_reply(4, [2, 1, 0, 0]).unwrap();
        assert!(empty.available);
        assert_eq!(empty.level, Some(0));
    }
}
