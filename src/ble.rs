use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use tokio::time::{Instant, error::Elapsed, timeout};
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::protocol::{
    BAS_BLS_UUID, BAS_LEVEL_UUID, CPF_DESCRIPTOR_UUID, HATSU_CONTROL_UUID,
    SPLIT_BATTERY_PEER_UUID, ZMK_STUDIO_SERVICE_UUID, HalfBattery, HatsuChargerState,
    KeyboardState, decode_bas_level, decode_ble_split_battery, decode_bls, decode_cpf_description,
    decode_hatsu_control, encode_hatsu_limit_command, encode_hatsu_stop_command, infer_model,
};

pub const BLUEZ_BUS: &str = "org.bluez";
const GATT_CHAR_IFACE: &str = "org.bluez.GattCharacteristic1";
const GATT_DESC_IFACE: &str = "org.bluez.GattDescriptor1";
const GATT_SVC_IFACE: &str = "org.bluez.GattService1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const BATTERY_IFACE: &str = "org.bluez.Battery1";

pub type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

#[derive(Debug, Clone)]
pub struct BleDeviceHandles {
    pub path: String,
    pub name: String,
    pub address: Option<String>,
    pub battery_level_fallback: Option<u8>,
    pub bas_level_chars: Vec<(String, Option<String>)>,
    pub bls_char: Option<String>,
    pub split_battery_peer_char: Option<String>,
    pub hatsu_control_char: Option<String>,
    pub has_zmk_studio: bool,
}

fn val_bool(map: &HashMap<String, OwnedValue>, key: &str) -> bool {
    map.get(key)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(false)
}

fn val_str(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .map(|s| s.to_string())
}

fn val_u8(map: &HashMap<String, OwnedValue>, key: &str) -> Option<u8> {
    map.get(key).and_then(|v| u8::try_from(v).ok())
}

pub fn discover_zmk_ble_devices(
    managed: &ManagedObjects,
    name_filter: &str,
) -> Vec<BleDeviceHandles> {
    let mut devices: BTreeMap<String, BleDeviceHandles> = BTreeMap::new();
    let mut chars_by_dev: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut descs_by_char: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut services_by_dev: HashMap<String, HashSet<String>> = HashMap::new();

    let filter_lower = name_filter.to_lowercase();

    for (obj_path, ifaces) in managed {
        let path = obj_path.as_str().to_string();
        if let Some(props) = ifaces.get(DEVICE_IFACE) {
            if !val_bool(props, "Connected") {
                continue;
            }
            let name = val_str(props, "Name")
                .filter(|s| !s.is_empty())
                .or_else(|| val_str(props, "Alias"))
                .unwrap_or_default();
            if !filter_lower.is_empty() && !name.to_lowercase().contains(&filter_lower) {
                continue;
            }
            let address = val_str(props, "Address");
            let batt_pct = ifaces
                .get(BATTERY_IFACE)
                .and_then(|p| val_u8(p, "Percentage"))
                .filter(|&level| level <= 100);
            devices.insert(
                path.clone(),
                BleDeviceHandles {
                    path,
                    name: if name.is_empty() {
                        "ZMK Keyboard".to_string()
                    } else {
                        name
                    },
                    address,
                    battery_level_fallback: batt_pct,
                    bas_level_chars: Vec::new(),
                    bls_char: None,
                    split_battery_peer_char: None,
                    hatsu_control_char: None,
                    has_zmk_studio: false,
                },
            );
        } else if let Some(props) = ifaces.get(GATT_SVC_IFACE) {
            if let Some(uuid) = val_str(props, "UUID") {
                if let Some((dev_path, _)) = path.split_once("/service") {
                    services_by_dev
                        .entry(dev_path.to_string())
                        .or_default()
                        .insert(uuid.to_lowercase());
                }
            }
        } else if let Some(props) = ifaces.get(GATT_CHAR_IFACE) {
            if let Some(uuid) = val_str(props, "UUID") {
                if let Some((dev_path, _)) = path.split_once("/service") {
                    chars_by_dev
                        .entry(dev_path.to_string())
                        .or_default()
                        .push((path, uuid.to_lowercase()));
                }
            }
        } else if let Some(props) = ifaces.get(GATT_DESC_IFACE) {
            if let Some(uuid) = val_str(props, "UUID") {
                if let Some((char_path, _)) = path.rsplit_once("/desc") {
                    descs_by_char
                        .entry(char_path.to_string())
                        .or_default()
                        .insert(uuid.to_lowercase(), path);
                }
            }
        }
    }

    let mut matched = Vec::new();
    for (dev_path, mut handle) in devices {
        if let Some(svcs) = services_by_dev.get(&dev_path) {
            handle.has_zmk_studio = svcs.contains(ZMK_STUDIO_SERVICE_UUID);
        }
        if let Some(chars) = chars_by_dev.get_mut(&dev_path) {
            chars.sort();
            for (char_path, uuid) in chars.iter() {
                match uuid.as_str() {
                    BAS_LEVEL_UUID => {
                        let cpf = descs_by_char
                            .get(char_path)
                            .and_then(|m| m.get(CPF_DESCRIPTOR_UUID))
                            .cloned();
                        handle.bas_level_chars.push((char_path.clone(), cpf));
                    }
                    BAS_BLS_UUID => handle.bls_char = Some(char_path.clone()),
                    SPLIT_BATTERY_PEER_UUID => {
                        handle.split_battery_peer_char = Some(char_path.clone())
                    }
                    HATSU_CONTROL_UUID => handle.hatsu_control_char = Some(char_path.clone()),
                    _ => {}
                }
            }
        }

        let is_zmk = handle.bls_char.is_some()
            || handle.split_battery_peer_char.is_some()
            || handle.hatsu_control_char.is_some()
            || handle.has_zmk_studio
            || handle.bas_level_chars.len() >= 2
            || (!name_filter.is_empty() && !handle.bas_level_chars.is_empty());
        if is_zmk {
            matched.push(handle);
        }
    }

    matched
}

pub struct BluezBackend {
    bus: Connection,
    name_filter: String,
    call_timeout: Duration,
    poll_timeout: Duration,
}

impl BluezBackend {
    pub fn new(bus: Connection, name_filter: String) -> Self {
        Self {
            bus,
            name_filter,
            call_timeout: Duration::from_secs(5),
            poll_timeout: Duration::from_secs(12),
        }
    }

    /// Override the limit for each BlueZ call and for discovery and all reads in one poll.
    pub fn with_timeouts(mut self, call: Duration, poll: Duration) -> Self {
        self.call_timeout = call;
        self.poll_timeout = poll;
        self
    }

    async fn get_managed_objects(&self) -> zbus::Result<ManagedObjects> {
        let proxy = zbus::Proxy::new(
            &self.bus,
            BLUEZ_BUS,
            "/",
            "org.freedesktop.DBus.ObjectManager",
        )
        .await?;
        proxy.call("GetManagedObjects", &()).await
    }

    async fn read_gatt_value(
        &self,
        path: &str,
        iface: &str,
        remaining: Duration,
    ) -> Result<Option<Vec<u8>>, Elapsed> {
        timeout(self.call_timeout.min(remaining), async {
            let proxy = zbus::Proxy::new(&self.bus, BLUEZ_BUS, path, iface)
                .await
                .ok()?;
            let opts: HashMap<&str, Value<'_>> = HashMap::new();
            proxy.call::<_, _, Vec<u8>>("ReadValue", &opts).await.ok()
        })
        .await
    }

    async fn write_gatt_value(&self, path: &str, payload: &[u8]) -> Result<(), String> {
        timeout(self.call_timeout, async {
            let proxy = zbus::Proxy::new(&self.bus, BLUEZ_BUS, path, GATT_CHAR_IFACE).await?;
            let opts = HashMap::from([("type", Value::from("request"))]);
            proxy.call::<_, _, ()>("WriteValue", &(payload, opts)).await
        })
        .await
        .map_err(|_| "BlueZ write timed out. The keyboard may have applied the command.")?
        .map_err(|e| e.to_string())
    }

    async fn selected_device(
        &self,
        remaining: Duration,
    ) -> Result<Option<BleDeviceHandles>, String> {
        let objects = timeout(self.call_timeout.min(remaining), self.get_managed_objects())
            .await
            .map_err(|_| "BlueZ discovery timed out")?
            .map_err(|e| e.to_string())?;
        let handles = discover_zmk_ble_devices(&objects, &self.name_filter);
        Ok(handles.into_iter().min_by_key(|h| {
            std::cmp::Reverse((
                h.hatsu_control_char.is_some(),
                h.split_battery_peer_char.is_some(),
                h.bls_char.is_some(),
                h.bas_level_chars.len(),
            ))
        }))
    }

    async fn control_path(&self) -> Result<String, String> {
        // BlueZ can retain GATT objects after a disconnect. Recheck Device1 on every command.
        self.selected_device(self.call_timeout)
            .await?
            .and_then(|dev| dev.hatsu_control_char)
            .ok_or_else(|| "No connected Hatsu keyboard with charge control over BLE".to_string())
    }

    pub async fn poll(&self) -> Option<KeyboardState> {
        let start = Instant::now();
        let dev = self.selected_device(self.poll_timeout).await.ok()??;
        // Keep partial data, but don't queue more requests for a stalled device.
        let mut timed_out = false;
        let mut read = async |path: &str, iface: &str| {
            if timed_out {
                return None;
            }
            let remaining = self.poll_timeout.checked_sub(start.elapsed())?;
            let result = self.read_gatt_value(path, iface, remaining).await;
            timed_out = result.is_err();
            result.ok().flatten()
        };
        let mut left = HalfBattery::default();
        let mut right = HalfBattery::default();

        // BAS 1.0 battery levels
        let mut bas_readings = Vec::new();
        let mut use_cpf = dev.bas_level_chars.len() > 1
            && dev.bas_level_chars.iter().all(|(_, cpf)| cpf.is_some());
        for (char_path, cpf_path) in &dev.bas_level_chars {
            // A failed read still occupies its half's slot in descriptor order.
            let level = read(char_path, GATT_CHAR_IFACE)
                .await
                .as_deref()
                .and_then(decode_bas_level);
            let order = if use_cpf && let Some(cpf) = cpf_path {
                read(cpf, GATT_DESC_IFACE)
                    .await
                    .as_deref()
                    .and_then(decode_cpf_description)
            } else {
                None
            };
            use_cpf = order.is_some();
            bas_readings.push((order, level));
        }
        // CPF descriptions and handle indices are unrelated. Use one order for all slots.
        if use_cpf {
            bas_readings.sort_by_key(|(order, _)| *order);
        }

        let mut levels = bas_readings.into_iter().map(|(_, level)| level);
        if let Some(lvl) = levels.next().flatten().or(dev.battery_level_fallback) {
            left = HalfBattery {
                available: true,
                level: Some(lvl),
                charging: None,
                power_source: None,
                source: Some("ble".to_string()),
            };
        }

        if let Some(lvl) = levels.next().flatten() {
            right = HalfBattery {
                available: true,
                level: Some(lvl),
                charging: None,
                power_source: None,
                source: Some("ble".to_string()),
            };
        }

        // BAS 1.1 charging state (central half)
        if let Some(bls_path) = &dev.bls_char {
            if let Some(raw) = read(bls_path, GATT_CHAR_IFACE).await {
                if let Some(bls) = decode_bls(&raw) {
                    left.charging = Some(bls.charging);
                }
            }
        }

        // Right-half split battery GATT relay
        if let Some(peer_path) = &dev.split_battery_peer_char {
            if let Some(raw) = read(peer_path, GATT_CHAR_IFACE).await {
                if let Some(peer) = decode_ble_split_battery(&raw) {
                    right = peer;
                }
            }
        }

        // Hatsu charge control (without voltage)
        let mut charger = HatsuChargerState::default();
        if let Some(ctrl_path) = &dev.hatsu_control_char {
            let mut raw = read(ctrl_path, GATT_CHAR_IFACE).await;
            if raw.is_none() {
                // The firmware refuses reads while its sample is stale and renews it within a
                // second. Without a retry the charger controls would vanish until the next poll.
                tokio::time::sleep(Duration::from_millis(500)).await;
                raw = read(ctrl_path, GATT_CHAR_IFACE).await;
            }
            if let Some(raw) = raw {
                if let Some(decoded) = decode_hatsu_control(&raw) {
                    if left.charging.is_none() {
                        left.charging = Some(decoded.mode.as_deref() == Some("charging"));
                    }
                    charger = decoded;
                }
            }
        }

        let mut ks = KeyboardState {
            connected: true,
            model: infer_model(Some(&dev.name)),
            name: Some(dev.name),
            transport: "ble".to_string(),
            ble_address: dev.address,
            ble_path: Some(dev.path),
            left,
            right,
            charger,
            ..Default::default()
        };
        ks.refresh_derived();
        Some(ks)
    }

    async fn limit_status(
        &self,
        path: &str,
        wait_for_save: bool,
    ) -> Result<HatsuChargerState, String> {
        const ATTEMPTS: u32 = 15;
        let retry_delay = Duration::from_millis(200).min(self.call_timeout / ATTEMPTS);
        let start = Instant::now();
        let mut pending = false;
        // The firmware can refuse a stale sample even on a healthy connection.
        // Share one read timeout across retries and never retry the write.
        for attempt in 0..ATTEMPTS {
            if attempt != 0 {
                if self.call_timeout.saturating_sub(start.elapsed()) <= retry_delay {
                    break;
                }
                tokio::time::sleep(retry_delay).await;
            }
            let Some(remaining) = self.call_timeout.checked_sub(start.elapsed()) else {
                break;
            };
            let raw = self
                .read_gatt_value(path, GATT_CHAR_IFACE, remaining)
                .await
                .map_err(|_| "BlueZ read timed out while checking the charging policy")?;
            let Some(ctrl) = raw.as_deref().and_then(decode_hatsu_control) else {
                continue;
            };
            match ctrl.limit80_pending {
                None => return Err("Firmware does not support the 80% charging policy".into()),
                Some(true) if !wait_for_save => {
                    return Err("80% charging policy save already pending".into());
                }
                Some(true) => pending = true,
                Some(false) => return Ok(ctrl),
            }
        }
        if pending {
            Err("80% charging policy save still pending".into())
        } else {
            Err("Could not read the 80% charging policy".into())
        }
    }

    pub async fn set_charge_limit(&self, policy: &str) -> Result<HatsuChargerState, String> {
        let payload = encode_hatsu_limit_command(policy)?;
        let path = self.control_path().await?;
        self.limit_status(&path, false).await?;
        self.write_gatt_value(&path, &payload).await?;

        // Until pending clears the status can still describe the previous save.
        let ctrl = self.limit_status(&path, true).await?;
        let expected = policy.trim().to_ascii_lowercase();
        let effective = match expected.as_str() {
            "on" => Some(true),
            "off" => Some(false),
            _ => ctrl.limit80_default,
        };
        if ctrl.limit80_save_error == Some(true)
            || ctrl.limit80_policy.as_deref() != Some(expected.as_str())
            || ctrl.limit80_effective != effective
        {
            return Err("Could not verify saved 80% charging policy".to_string());
        }
        Ok(ctrl)
    }

    pub async fn stop_charging(&self) -> Result<(), String> {
        let path = self.control_path().await?;
        let payload = encode_hatsu_stop_command();
        self.write_gatt_value(&path, &payload).await
    }
}
