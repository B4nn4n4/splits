use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// Standard BLE GATT UUIDs
pub const BAS_SERVICE_UUID: &str = "0000180f-0000-1000-8000-00805f9b34fb";
pub const BAS_LEVEL_UUID: &str = "00002a19-0000-1000-8000-00805f9b34fb";
pub const BAS_BLS_UUID: &str = "00002bed-0000-1000-8000-00805f9b34fb";
pub const CPF_DESCRIPTOR_UUID: &str = "00002904-0000-1000-8000-00805f9b34fb";
pub const ZMK_STUDIO_SERVICE_UUID: &str = "00000000-0196-6107-c967-c5cfb1c2482a";

// Hatsu custom BLE GATT charge control UUIDs (from zmk-config)
pub const HATSU_CONTROL_SERVICE_UUID: &str = "5f81c647-9ff0-4967-b36e-14f024d0479f";
pub const HATSU_CONTROL_UUID: &str = "122b16e4-2904-40d1-973e-ab0d508967fd";

// Shared ZMK split battery BLE GATT UUIDs (from zmk-config/src/ble_split_battery.c)
pub const SPLIT_BATTERY_SERVICE_UUID: &str = "60f554b9-ec21-443a-b22f-2eb6d9b88d27";
pub const SPLIT_BATTERY_PEER_UUID: &str = "f22910da-805a-4335-88bc-e3053bb77382";

// Exact HID report descriptor fragments from zmk-config/src/usb_battery.c
pub const USB_BATTERY_DESC_FRAGMENTS: &[&[u8]] = &[
    b"\x05\x0c\x09\x01",             // Usage Page (Consumer), Usage (Consumer Control)
    b"\x05\x06\x09\x20",             // Usage Page (Generic Device Controls), Usage (Battery Strength)
    b"\x05\x85\x09\x44",             // Usage Page (Battery System), Usage (Charging)
    b"\x06\x00\xff\x09\x01\x85\x02", // Vendor Feature Report 2 (validity + snapshot)
];

const HATSU_MODES: &[&str] = &[
    "no-usb",
    "idle",
    "probing",
    "verifying",
    "ready",
    "charging",
    "stopping",
    "done",
    "locked",
    "armed",
    "settling",
    "replug",
    "qi-present",
    "qi-loss",
];

const HATSU_REASONS: &[&str] = &[
    "ok", "io", "pin", "power", "cell", "fault", "config", "phase", "timeout", "stalled",
];

const HATSU_POLICIES: &[&str] = &["default", "on", "off", "invalid"];
const BLS_POWER_STATES: &[&str] = &["not_connected", "connected", "unknown", "rfu"];
const BLS_CHARGE_STATES: &[&str] = &[
    "unknown",
    "charging",
    "discharging_active",
    "discharging_inactive",
];

const ACTIVE_CHARGER_MODES: &[&str] = &["probing", "verifying", "ready", "charging", "qi-present"];

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HalfBattery {
    pub available: bool,
    pub level: Option<u8>,
    pub charging: Option<bool>,
    #[serde(default)]
    pub power_source: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HatsuChargerState {
    pub supported: bool,
    pub mode: Option<String>,
    pub reason: Option<String>,
    pub seconds: Option<u16>,
    pub valid: bool,
    pub vbus: Option<bool>,
    pub p0_05: Option<bool>,
    pub qi_source: Option<bool>,
    pub qi_auto: Option<bool>,
    pub qi_awake: Option<bool>,
    pub idle: Option<bool>,
    pub green80: Option<bool>,
    pub limit80_effective: Option<bool>,
    pub limit80_policy: Option<String>,
    pub limit80_default: Option<bool>,
    pub limit80_pending: Option<bool>,
    pub limit80_save_error: Option<bool>,
    pub limit80_capped: Option<bool>,
    #[serde(default)]
    pub can_stop: bool,
    #[serde(default)]
    pub is_locked: bool,
    #[serde(default)]
    pub power_source: Option<String>,
}

impl HatsuChargerState {
    pub fn refresh_derived(&mut self) {
        self.can_stop = self.supported
            && self
                .mode
                .as_deref()
                .is_some_and(|m| ACTIVE_CHARGER_MODES.contains(&m));
        self.is_locked = self.supported && self.mode.as_deref() == Some("locked");
        self.power_source = if !self.supported {
            None
        } else if self.qi_source == Some(true) {
            Some("Qi".to_string())
        } else if self.vbus == Some(true) {
            Some("USB".to_string())
        } else {
            None
        };
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyboardState {
    pub connected: bool,
    pub name: Option<String>,
    pub model: Option<String>,
    pub transport: String,
    pub ble_address: Option<String>,
    #[serde(skip_serializing, default)]
    pub ble_path: Option<String>,
    /// Opaque ID of this daemon's current charger selection. Never expose the BlueZ path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charger_target: Option<u64>,
    pub left: HalfBattery,
    pub right: HalfBattery,
    pub charger: HatsuChargerState,
    pub lowest_level: Option<u8>,
    pub any_charging: bool,
    pub any_low: bool,
    pub notifications_enabled: bool,
    pub low_battery_threshold: u8,
    pub updated_at: Option<f64>,
}

impl Default for KeyboardState {
    fn default() -> Self {
        Self {
            connected: false,
            name: None,
            model: None,
            transport: "none".to_string(),
            ble_address: None,
            ble_path: None,
            charger_target: None,
            left: HalfBattery::default(),
            right: HalfBattery::default(),
            charger: HatsuChargerState::default(),
            lowest_level: None,
            any_charging: false,
            any_low: false,
            notifications_enabled: true,
            low_battery_threshold: 20,
            updated_at: None,
        }
    }
}

impl KeyboardState {
    pub fn refresh_derived(&mut self) {
        self.charger.refresh_derived();
        if self.left.charging == Some(true) {
            if let Some(src) = &self.charger.power_source {
                self.left.power_source = Some(src.clone());
            } else if self.left.power_source.is_none() {
                self.left.power_source = Some("USB".to_string());
            }
        } else {
            self.left.power_source = None;
        }
        if self.right.charging != Some(true) {
            self.right.power_source = None;
        }
        self.lowest_level = [&self.left, &self.right]
            .into_iter()
            .filter_map(|h| if h.available { h.level } else { None })
            .min();
        self.any_charging = [&self.left, &self.right]
            .into_iter()
            .any(|h| h.available && h.charging == Some(true));
        self.any_low = [&self.left, &self.right].into_iter().any(|h| {
            h.available
                && h.level.is_some_and(|lvl| lvl <= self.low_battery_threshold)
                && h.charging != Some(true)
        });
    }

    /// Compare states ignoring `updated_at` and `ble_path`.
    pub fn comparable_eq(&self, other: &Self) -> bool {
        self.connected == other.connected
            && self.name == other.name
            && self.model == other.model
            && self.transport == other.transport
            && self.ble_address == other.ble_address
            && self.charger_target == other.charger_target
            && self.left == other.left
            && self.right == other.right
            && self.charger == other.charger
            && self.notifications_enabled == other.notifications_enabled
            && self.low_battery_threshold == other.low_battery_threshold
    }
}

const MODEL_ALIASES: &[(&str, &str)] = &[
    ("hatsu", "Hatsu"),
    ("zen", "Corneish Zen"),
    ("corneish", "Corneish Zen"),
    ("corneishzen", "Corneish Zen"),
    ("tracktyl", "Tractyl"),
    ("tractyl", "Tractyl"),
];

pub fn infer_model(name: Option<&str>) -> Option<String> {
    let raw = name?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_lowercase();
    let model = MODEL_ALIASES
        .iter()
        .find_map(|&(alias, model)| lower.contains(alias).then_some(model));
    Some(model.unwrap_or(raw).to_string())
}

pub fn decode_bas_level(data: &[u8]) -> Option<u8> {
    let level = *data.first()?;
    (level <= 100).then_some(level)
}

pub fn decode_cpf_description(data: &[u8]) -> Option<u16> {
    if data.len() < 7 {
        return None;
    }
    Some(u16::from_le_bytes([data[5], data[6]]))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlsReading {
    pub battery_present: bool,
    pub wired_power: &'static str,
    pub wireless_power: &'static str,
    pub charge_state: &'static str,
    pub charging: bool,
    pub raw_power_state: u16,
}

pub fn decode_bls(data: &[u8]) -> Option<BlsReading> {
    if data.len() < 3 {
        return None;
    }
    let power_state = u16::from_le_bytes([data[1], data[2]]);
    let wired_idx = ((power_state >> 1) & 0x03) as usize;
    let wireless_idx = ((power_state >> 3) & 0x03) as usize;
    let charge_idx = ((power_state >> 5) & 0x03) as usize;
    Some(BlsReading {
        battery_present: (power_state & 0x01) != 0,
        wired_power: BLS_POWER_STATES[wired_idx],
        wireless_power: BLS_POWER_STATES[wireless_idx],
        charge_state: BLS_CHARGE_STATES[charge_idx],
        charging: charge_idx == 1,
        raw_power_state: power_state,
    })
}

pub fn decode_hatsu_control(data: &[u8]) -> Option<HatsuChargerState> {
    if !(20..=22).contains(&data.len()) {
        return None;
    }
    let mode = HATSU_MODES
        .get(data[0] as usize)
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| format!("unknown({})", data[0]));
    let reason = HATSU_REASONS
        .get(data[1] as usize)
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| format!("unknown({})", data[1]));
    let valid = data[19] != 0;
    let seconds = u16::from_le_bytes([data[16], data[17]]);

    let mut state = HatsuChargerState {
        supported: true,
        mode: Some(mode),
        reason: Some(reason),
        seconds: Some(seconds),
        valid,
        ..Default::default()
    };

    if data.len() >= 21 {
        let source = data[20];
        state.vbus = Some((source & 0x01) != 0);
        state.p0_05 = Some(((source >> 1) & 0x01) != 0);
        state.qi_source = Some(((source >> 2) & 0x01) != 0);
        state.qi_auto = Some(((source >> 3) & 0x01) != 0);
        if (source & 0x80) != 0 {
            state.qi_awake = Some(((source >> 4) & 0x01) != 0);
            state.idle = Some(((source >> 5) & 0x01) != 0);
            state.green80 = Some(((source >> 6) & 0x01) != 0);
        }
    }

    if data.len() >= 22 {
        let flags = data[21];
        let policy_idx = ((flags >> 1) & 0x03) as usize;
        state.limit80_effective = Some((flags & 0x01) != 0);
        state.limit80_policy = Some(HATSU_POLICIES[policy_idx].to_string());
        state.limit80_default = Some(((flags >> 3) & 0x01) != 0);
        state.limit80_pending = Some(((flags >> 4) & 0x01) != 0);
        state.limit80_save_error = Some(((flags >> 5) & 0x01) != 0);
        state.limit80_capped = Some(((flags >> 6) & 0x01) != 0);
    }

    state.refresh_derived();
    Some(state)
}

pub fn encode_hatsu_limit_command(policy: &str) -> Result<Vec<u8>, String> {
    let byte = match policy.trim().to_ascii_lowercase().as_str() {
        "default" => 0u8,
        "on" => 1u8,
        "off" => 2u8,
        _ => {
            return Err(format!(
                "Invalid limit80 policy {policy:?}; expected on, off, or default"
            ));
        }
    };
    let mut out = b"limit:".to_vec();
    out.push(byte);
    Ok(out)
}

pub fn encode_hatsu_stop_command() -> Vec<u8> {
    b"stop".to_vec()
}

pub fn is_zmk_usb_battery_descriptor(rdesc: &[u8]) -> bool {
    if rdesc.is_empty() {
        return false;
    }
    USB_BATTERY_DESC_FRAGMENTS
        .iter()
        .all(|frag| rdesc.windows(frag.len()).any(|w| w == *frag))
}

pub fn decode_ble_split_battery(data: &[u8]) -> Option<HalfBattery> {
    if data.len() < 4 || data[0] != 1 || data[1] > 1 {
        return None;
    }
    if data[1] == 0 {
        return Some(HalfBattery {
            available: false,
            level: None,
            charging: None,
            power_source: None,
            source: Some("ble".to_string()),
        });
    }
    let level = data[2];
    if level > 100 {
        return None;
    }
    let charging = data[3] & 0x01 != 0;
    let qi = data[3] & 0x02 != 0;
    Some(HalfBattery {
        available: true,
        level: Some(level),
        charging: Some(charging),
        power_source: charging.then(|| if qi { "Qi" } else { "USB" }.to_string()),
        source: Some("ble".to_string()),
    })
}

pub fn decode_usb_feature2(data: &[u8]) -> Option<HalfBattery> {
    if data.len() < 4 || data[0] != 2 || data[1] > 1 {
        return None;
    }
    if data[1] == 0 {
        return Some(HalfBattery {
            available: false,
            level: None,
            charging: None,
            power_source: None,
            source: Some("usb-hidraw".to_string()),
        });
    }
    let level = data[2];
    if level > 100 || data[3] > 1 {
        return None;
    }
    Some(HalfBattery {
        available: true,
        level: Some(level),
        charging: Some(data[3] != 0),
        power_source: None,
        source: Some("usb-hidraw".to_string()),
    })
}

fn merge_half(usb: &HalfBattery, ble: &HalfBattery) -> HalfBattery {
    // Linux can cache the last power_supply reading after a split disconnect.
    // A BLE peer report with available=0 explicitly invalidates that sample.
    if !ble.available
        && ble.source.as_deref() == Some("ble")
        && usb.source.as_deref() == Some("usb-sysfs")
    {
        return ble.clone();
    }
    let available = usb.available || ble.available;
    let level = if usb.available { usb.level } else { ble.level };
    let charging = if usb.available && usb.charging.is_some() {
        usb.charging
    } else {
        ble.charging
    };
    let source = if usb.available && ble.available {
        Some("usb+ble".to_string())
    } else if usb.available {
        usb.source.clone()
    } else if ble.available {
        ble.source.clone()
    } else {
        usb.source.clone().or_else(|| ble.source.clone())
    };
    HalfBattery {
        available,
        level,
        charging,
        power_source: ble.power_source.clone().or_else(|| usb.power_source.clone()),
        source,
    }
}

// Display names allow substrings. For pairing require an unambiguous model word:
// e.g. "Frozen" contains "zen", and a custom BLE name may differ from USB.
fn known_model(state: &KeyboardState) -> Option<&'static str> {
    let name = state.name.as_deref().or(state.model.as_deref())?;
    let mut models = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| {
            MODEL_ALIASES
                .iter()
                .find_map(|&(alias, model)| word.eq_ignore_ascii_case(alias).then_some(model))
        });
    let first = models.next()?;
    models.all(|model| model == first).then_some(first)
}

fn select_usb_keyboard(
    ble: Option<&KeyboardState>,
    usb: impl IntoIterator<Item = KeyboardState>,
) -> Option<KeyboardState> {
    let mut candidates = usb.into_iter();
    let Some(target) = ble.and_then(known_model) else {
        return candidates.next();
    };
    let mut fallback = None;
    for candidate in candidates {
        match known_model(&candidate) {
            Some(model) if model == target => return Some(candidate),
            None if fallback.is_none() => fallback = Some(candidate),
            _ => {}
        }
    }
    fallback
}

/// Pass the full USB scan to prefer a matching model, or one optional keyboard.
pub fn merge_keyboard_states(
    ble: Option<KeyboardState>,
    usb: impl IntoIterator<Item = KeyboardState>,
    notifications_enabled: bool,
    low_battery_threshold: u8,
    updated_at: Option<f64>,
) -> KeyboardState {
    let usb = select_usb_keyboard(ble.as_ref(), usb);
    let mut merged = match (ble, usb) {
        (None, None) => KeyboardState::default(),
        (Some(b), None) => b,
        (None, Some(u)) => u,
        (Some(b), Some(u)) => {
            let name = b.name.clone().or_else(|| u.name.clone());
            let model = infer_model(name.as_deref());
            KeyboardState {
                connected: true,
                name,
                model,
                transport: "usb+ble".to_string(),
                ble_address: b.ble_address,
                ble_path: b.ble_path,
                left: merge_half(&u.left, &b.left),
                right: merge_half(&u.right, &b.right),
                charger: b.charger,
                ..Default::default()
            }
        }
    };
    merged.notifications_enabled = notifications_enabled;
    merged.low_battery_threshold = low_battery_threshold;
    merged.updated_at = updated_at;
    merged.refresh_derived();
    merged
}

fn format_half_level(half: &HalfBattery) -> Option<String> {
    if !half.available {
        return None;
    }
    let level = half.level?;
    let bolt = if half.charging == Some(true) {
        "⚡"
    } else {
        ""
    };
    Some(format!("{level}%{bolt}"))
}

pub fn format_half_summary(label: &str, half: &HalfBattery) -> Option<String> {
    Some(format!("{label} {}", format_half_level(half)?))
}

pub fn format_tooltip(state: &KeyboardState) -> String {
    if !state.connected {
        return "ZMK keyboard: not connected".to_string();
    }
    let title = state
        .model
        .as_deref()
        .or(state.name.as_deref())
        .unwrap_or("ZMK Keyboard");
    let mut lines = vec![format!("{title} ({})", state.transport.to_uppercase())];

    if let Some(mut left_line) = format_half_summary("Left:", &state.left) {
        if state.left.charging == Some(true)
            && let Some(src) = &state.charger.power_source
        {
            left_line.push_str(&format!(" · {src}"));
        }
        lines.push(left_line);
    }

    if let Some(right_line) = format_half_summary("Right:", &state.right) {
        lines.push(right_line);
    }

    if state.charger.supported
        && let Some(mode) = &state.charger.mode
    {
        let mut bits = vec![format!("Charger: {mode}")];
        if let Some(policy) = &state.charger.limit80_policy {
            let eff = if state.charger.limit80_effective == Some(true) {
                "on"
            } else {
                "off"
            };
            bits.push(format!("80% limit: {policy} ({eff})"));
        }
        if state.charger.limit80_capped == Some(true) {
            bits.push("capped".to_string());
        }
        lines.push(bits.join(" · "));
    }

    lines.join("\n")
}

pub fn format_waybar_payload(state: &KeyboardState, show_disconnected: bool) -> Value {
    if !state.connected {
        return json!({
            "text": if show_disconnected { "󰌌" } else { "" },
            "tooltip": "ZMK keyboard: not connected",
            "class": ["disconnected"],
        });
    }

    let left = format_half_level(&state.left);
    let right = format_half_level(&state.right);
    let text = match (left, right) {
        (None, None) => "󰌌".to_string(),
        (Some(level), None) | (None, Some(level)) => format!("󰌌 {level}"),
        (Some(l), Some(r)) => format!("󰌌 L {l} R {r}"),
    };

    let mut classes = vec!["connected".to_string(), state.transport.replace('+', "-")];
    if state.any_charging {
        classes.push("charging".to_string());
    }
    if state.any_low {
        classes.push("low".to_string());
    }
    if state.charger.is_locked {
        classes.push("fault".to_string());
    }

    let mut payload = json!({
        "text": text,
        "tooltip": format_tooltip(state),
        "class": classes,
    });
    if let Some(lowest) = state.lowest_level {
        payload["percentage"] = json!(lowest);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard(name: &str, transport: &str, level: u8) -> KeyboardState {
        KeyboardState {
            connected: true,
            name: Some(name.into()),
            model: infer_model(Some(name)),
            transport: transport.into(),
            left: HalfBattery {
                available: true,
                level: Some(level),
                source: Some(transport.into()),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn different_known_models_keep_ble_batteries_and_controls_together() {
        let mut ble = keyboard("Hatsu Left", "ble", 23);
        ble.ble_path = Some("/keyboard".into());
        ble.charger = decode_hatsu_control(&[0; 20]).unwrap();
        let expected = merge_keyboard_states(Some(ble.clone()), None, false, 23, Some(1.5));
        assert!(expected.any_low);
        for product in ["Corneish Zen", "TRACKTYL"] {
            let usb = keyboard(product, "usb", 92);
            let merged = merge_keyboard_states(Some(ble.clone()), Some(usb), false, 23, Some(1.5));
            assert_eq!(merged, expected);
        }
    }

    #[test]
    fn aliases_and_unknown_product_names_still_merge() {
        for (name, product) in [
            ("Tracktyl", "Tractyl Left"),
            ("Corneish Zen", "ZEN"),
            ("Hatsu Left", "ZMK Keyboard"),
            ("Hatsu Left", "Frozen Split"),
            ("My board", "Zen"),
            ("Custom BLE", "Custom USB"),
        ] {
            let ble = keyboard(name, "ble", 32);
            let usb = keyboard(product, "usb", 81);
            let state = merge_keyboard_states(Some(ble), Some(usb), true, 20, None);
            assert_eq!(state.transport, "usb+ble", "{name} / {product}");
            assert_eq!(state.name.as_deref(), Some(name));
            assert_eq!(state.left.level, Some(81));
        }
    }

    #[test]
    fn prefers_a_matching_usb_model_but_keeps_scan_order_without_ble() {
        let usb = [
            keyboard("Corneish Zen", "usb", 92),
            keyboard("ZMK Keyboard", "usb", 60),
            keyboard("Angry Miao Hatsu", "usb", 27),
        ];
        let ble = keyboard("Hatsu Left", "ble", 23);
        let merged = merge_keyboard_states(Some(ble), usb.clone(), true, 20, None);
        assert_eq!(merged.left.level, Some(27));
        assert_eq!(merged.transport, "usb+ble");
        let first = merge_keyboard_states(None, usb, true, 20, None);
        assert_eq!(first.left.level, Some(92));
        assert_eq!(first.transport, "usb");
    }

    #[test]
    fn waybar_uses_the_only_reported_level_in_partial_state_json() {
        let mut state = keyboard("Zen", "ble", 41);
        state.left.level = None;
        state.right = decode_ble_split_battery(&[1, 1, 76, 1]).unwrap();
        state.refresh_derived();
        // The CLI accepts optional levels from GetState and StateChanged.
        let payload = serde_json::to_string(&state).unwrap();
        let received: KeyboardState = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            format_waybar_payload(&received, false),
            json!({
                "text": "󰌌 76%⚡",
                "tooltip": "Corneish Zen (BLE)\nRight: 76%⚡",
                "class": ["connected", "ble", "charging"],
                "percentage": 76
            })
        );
    }

    #[test]
    fn bas_level_and_cpf() {
        assert_eq!(decode_bas_level(&[29]), Some(29));
        assert_eq!(decode_bas_level(&[0]), Some(0));
        assert_eq!(decode_bas_level(&[100]), Some(100));
        assert_eq!(decode_bas_level(&[101]), None);
        assert_eq!(decode_bas_level(&[]), None);
        assert_eq!(
            decode_cpf_description(&[4, 0, 0xAD, 0x27, 1, 0x01, 0x00]),
            Some(1)
        );
        assert_eq!(decode_cpf_description(&[1, 2, 3]), None);
        assert_eq!(decode_cpf_description(&[4, 0, 0xad, 0x27, 1, 1]), None);
        assert_eq!(
            decode_cpf_description(&[4, 0, 0xad, 0x27, 1, 0x34, 0x12]),
            Some(0x1234)
        );
    }

    #[test]
    fn bls_decoding() {
        let dis = decode_bls(&[0, 81, 0]).unwrap();
        assert!(dis.battery_present);
        assert_eq!(dis.wired_power, "not_connected");
        assert_eq!(dis.charge_state, "discharging_active");
        assert!(!dis.charging);

        let chg = decode_bls(&[0, 35, 0]).unwrap();
        assert!(chg.charging);
        assert_eq!(chg.wired_power, "connected");
        assert_eq!(chg.charge_state, "charging");

        // charge_state.c: powered but inactive at the Hatsu cutoff. The
        // firmware keeps wireless power unknown even on Qi-capable boards.
        let idle = decode_bls(&[0, 0x73, 0]).unwrap();
        assert_eq!(idle.wired_power, "connected");
        assert_eq!(idle.wireless_power, "unknown");
        assert_eq!(idle.charge_state, "discharging_inactive");
        assert!(!idle.charging);
        assert!(decode_bls(&[0, 0x73]).is_none());
    }

    #[test]
    fn hatsu_control_and_commands() {
        let sample = [
            9, 0, 1, 68, 160, 10, 0, 129, 0, 88, 159, 128, 0, 0, 100, 14, 103, 8, 0, 1, 168, 0,
        ];
        let ctrl = decode_hatsu_control(&sample).unwrap();
        assert!(ctrl.supported);
        assert_eq!(ctrl.mode.as_deref(), Some("armed"));
        assert_eq!(ctrl.reason.as_deref(), Some("ok"));
        assert!(ctrl.valid);
        assert_eq!(ctrl.seconds, Some(103 + 256 * 8));
        assert_eq!(ctrl.vbus, Some(false));
        assert_eq!(ctrl.qi_auto, Some(true));
        assert_eq!(ctrl.limit80_policy.as_deref(), Some("default"));
        assert_eq!(ctrl.limit80_effective, Some(false));
        assert!(!ctrl.can_stop);
        assert!(!ctrl.is_locked);

        let mut qi = sample;
        qi[0] = 5;
        qi[20] = 0x80 | 0x04 | 0x08 | 0x10;
        qi[21] = 0x01 | (1 << 1);
        let ctrl_qi = decode_hatsu_control(&qi).unwrap();
        assert!(ctrl_qi.can_stop);
        assert_eq!(ctrl_qi.power_source.as_deref(), Some("Qi"));
        assert_eq!(ctrl_qi.limit80_policy.as_deref(), Some("on"));
        assert_eq!(ctrl_qi.limit80_effective, Some(true));

        assert_eq!(encode_hatsu_limit_command("default").unwrap(), b"limit:\x00");
        assert_eq!(encode_hatsu_limit_command("on").unwrap(), b"limit:\x01");
        assert_eq!(encode_hatsu_limit_command("off").unwrap(), b"limit:\x02");
        assert_eq!(encode_hatsu_limit_command(" OFF ").unwrap(), b"limit:\x02");
        assert!(encode_hatsu_limit_command("invalid").is_err());
        assert_eq!(encode_hatsu_stop_command(), b"stop");
    }

    #[test]
    fn hatsu_control_extensions_follow_the_firmware_build() {
        // hatsu_charger.c read_control: status, optional source byte,
        // then hatsu_limit_status() with the session's capped bit.
        let mut frame = [0; 23];
        frame[0] = 8;
        frame[1] = 5;
        frame[16..18].copy_from_slice(&[0xff, 0xff]);
        frame[20] = 0x03;
        assert!(decode_hatsu_control(&frame[..19]).is_none());
        assert!(decode_hatsu_control(&frame).is_none());
        let base = decode_hatsu_control(&frame[..20]).unwrap();
        assert_eq!(base.mode.as_deref(), Some("locked"));
        assert_eq!(base.reason.as_deref(), Some("fault"));
        assert_eq!(base.seconds, Some(u16::MAX));
        assert!(base.is_locked && !base.can_stop && !base.valid);
        assert_eq!(base.vbus, None);
        assert_eq!(base.power_source, None);

        let wired = decode_hatsu_control(&frame[..21]).unwrap();
        assert_eq!(wired.power_source.as_deref(), Some("USB"));
        assert_eq!(wired.p0_05, Some(true));
        assert_eq!(wired.qi_awake, None);
        assert_eq!(wired.idle, None);
        assert_eq!(wired.green80, None);
        assert_eq!(wired.limit80_policy, None);

        frame[0] = 13;
        frame[20] = 0xe8;
        frame[21] = 0x3c;
        let extended = decode_hatsu_control(&frame[..22]).unwrap();
        assert_eq!(extended.mode.as_deref(), Some("qi-loss"));
        assert!(!extended.can_stop && !extended.is_locked);
        assert_eq!(extended.qi_awake, Some(false));
        assert_eq!(extended.idle, Some(true));
        assert_eq!(extended.green80, Some(true));
        assert_eq!(extended.limit80_effective, Some(false));
        assert_eq!(extended.limit80_policy.as_deref(), Some("off"));
        assert_eq!(extended.limit80_default, Some(true));
        assert_eq!(extended.limit80_pending, Some(true));
        assert_eq!(extended.limit80_save_error, Some(true));
        assert_eq!(extended.limit80_capped, Some(false));
    }

    #[test]
    fn ble_and_usb_split_decoders() {
        let rdesc = b"\x05\x0c\x09\x01\xa1\x01\x85\x01\x05\x06\x09\x20\x15\x01\x25\x65\x05\x85\x09\x44\x15\x00\x25\x01\x06\x00\xff\x09\x01\x85\x02\xc0";
        assert!(is_zmk_usb_battery_descriptor(rdesc));
        assert!(!is_zmk_usb_battery_descriptor(b"\x05\x01\x09\x06"));

        let u = decode_usb_feature2(&[2, 1, 74, 1]).unwrap();
        assert!(u.available);
        assert_eq!(u.level, Some(74));
        assert_eq!(u.charging, Some(true));

        let b = decode_ble_split_battery(&[1, 1, 87, 0]).unwrap();
        assert!(b.available);
        assert_eq!(b.level, Some(87));
        assert_eq!(b.charging, Some(false));
        assert_eq!(b.source.as_deref(), Some("ble"));

        let stale = decode_ble_split_battery(&[1, 0, 0, 0]).unwrap();
        assert!(!stale.available);
        assert_eq!(stale.level, None);
        assert_eq!(stale.charging, None);

        assert_eq!(decode_ble_split_battery(&[2, 1, 50, 0]), None);
        assert_eq!(decode_ble_split_battery(&[1, 1, 101, 0]), None);
        assert_eq!(decode_ble_split_battery(&[1, 1, 0]), None);
        assert_eq!(decode_usb_feature2(&[2, 1, 0]), None);
        assert_eq!(decode_usb_feature2(&[2, 1, 101, 0]), None);
        // USB Input 1 offsets percentage by one. Only Feature 2 is plain percent.
        assert_eq!(decode_usb_feature2(&[1, 101, 1, 0]), None);
        assert_eq!(
            decode_usb_feature2(&[2, 1, 100, 0]).unwrap().level,
            Some(100)
        );
    }

    #[test]
    fn malformed_availability_is_not_an_empty_battery() {
        assert_eq!(decode_ble_split_battery(&[1, 255, 0, 0]), None);
        assert_eq!(decode_usb_feature2(&[2, 255, 0, 0]), None);
    }

    #[test]
    fn usb_charging_is_a_boolean_not_ble_charge_flags() {
        assert_eq!(decode_usb_feature2(&[2, 1, 10, 3]), None);
        let qi = decode_ble_split_battery(&[1, 1, 10, 3]).unwrap();
        assert_eq!(qi.power_source.as_deref(), Some("Qi"));
    }

    #[test]
    fn right_charge_source_survives_usb_merge() {
        let usb = decode_usb_feature2(&[2, 1, 80, 1]).unwrap();
        for (flags, source) in [(1, "USB"), (3, "Qi")] {
            let ble = decode_ble_split_battery(&[1, 1, 79, flags]).unwrap();
            assert_eq!(ble.charging, Some(true));
            assert_eq!(ble.power_source.as_deref(), Some(source));
            let right = merge_half(&usb, &ble);
            assert_eq!(right.level, Some(80));
            assert_eq!(right.power_source.as_deref(), Some(source));
        }
        let idle = decode_ble_split_battery(&[1, 1, 79, 2]).unwrap();
        assert_eq!(idle.charging, Some(false));
        assert_eq!(idle.power_source, None);
        let stale = decode_ble_split_battery(&[1, 0, 0, 3]).unwrap();
        assert_eq!(stale.power_source, None);
    }

    #[test]
    fn merge_and_waybar_have_no_voltage() {
        let ble = KeyboardState {
            connected: true,
            name: Some("Hatsu Left".to_string()),
            model: Some("Hatsu".to_string()),
            transport: "ble".to_string(),
            ble_address: Some("AA:BB:CC:DD:EE:FF".into()),
            ble_path: Some("/private/bluez/path".into()),
            left: HalfBattery {
                available: true,
                level: Some(79),
                charging: Some(false),
                power_source: None,
                source: Some("ble".to_string()),
            },
            right: HalfBattery {
                available: true,
                level: Some(58),
                charging: Some(true),
                power_source: None,
                source: Some("ble".to_string()),
            },
            charger: HatsuChargerState {
                supported: true,
                mode: Some("armed".to_string()),
                limit80_policy: Some("on".to_string()),
                limit80_effective: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let usb = KeyboardState {
            connected: true,
            name: Some("Hatsu Left".to_string()),
            model: Some("Hatsu".to_string()),
            transport: "usb".to_string(),
            left: HalfBattery {
                available: true,
                level: Some(80),
                charging: Some(true),
                power_source: None,
                source: Some("usb-hidraw".to_string()),
            },
            right: HalfBattery {
                available: false,
                level: None,
                charging: None,
                power_source: None,
                source: Some("usb-hidraw".to_string()),
            },
            ..Default::default()
        };
        let merged = merge_keyboard_states(Some(ble), Some(usb), false, 25, Some(123.5));
        assert_eq!(merged.transport, "usb+ble");
        assert_eq!(merged.left.level, Some(80));
        assert_eq!(merged.left.source.as_deref(), Some("usb+ble"));
        assert_eq!(merged.right.level, Some(58));
        assert_eq!(merged.right.source.as_deref(), Some("ble"));
        assert_eq!(merged.lowest_level, Some(58));

        // GetState, StateChanged and splits status share this serialized state.
        assert_eq!(
            serde_json::to_value(&merged).unwrap(),
            json!({
                "connected": true, "name": "Hatsu Left", "model": "Hatsu",
                "transport": "usb+ble", "ble_address": "AA:BB:CC:DD:EE:FF",
                "left": {
                    "available": true, "level": 80, "charging": true,
                    "power_source": "USB", "source": "usb+ble"
                },
                "right": {
                    "available": true, "level": 58, "charging": true,
                    "power_source": null, "source": "ble"
                },
                "charger": {
                    "supported": true, "mode": "armed", "reason": null, "seconds": null,
                    "valid": false, "vbus": null, "p0_05": null, "qi_source": null,
                    "qi_auto": null, "qi_awake": null, "idle": null, "green80": null,
                    "limit80_effective": true, "limit80_policy": "on", "limit80_default": null,
                    "limit80_pending": null, "limit80_save_error": null, "limit80_capped": null,
                    "can_stop": false, "is_locked": false, "power_source": null
                },
                "lowest_level": 58, "any_charging": true, "any_low": false,
                "notifications_enabled": false, "low_battery_threshold": 25, "updated_at": 123.5
            })
        );
        assert_eq!(
            format_waybar_payload(&merged, false),
            json!({
                "text": "󰌌 L 80%⚡ R 58%⚡",
                "tooltip": "Hatsu (USB+BLE)\nLeft: 80%⚡\nRight: 58%⚡\nCharger: armed · 80% limit: on (on)",
                "class": ["connected", "usb-ble", "charging"],
                "percentage": 58
            })
        );
    }

    #[test]
    fn charging_suppresses_low_only_for_that_half_and_faults_are_visible() {
        let mut state = keyboard("Hatsu", "ble", 0);
        state.left.charging = Some(true);
        let mut frame = [0; 22];
        frame[0] = 5;
        frame[19] = 1;
        frame[20] = 0x9c;
        frame[21] = 3;
        state.charger = decode_hatsu_control(&frame).unwrap();
        state.refresh_derived();
        assert_eq!(state.left.power_source.as_deref(), Some("Qi"));
        assert!(!state.any_low);
        assert_eq!(
            format_waybar_payload(&state, false),
            json!({
                "text": "󰌌 0%⚡",
                "tooltip": "Hatsu (BLE)\nLeft: 0%⚡ · Qi\nCharger: charging · 80% limit: on (on)",
                "class": ["connected", "ble", "charging"],
                "percentage": 0
            })
        );

        state.right = decode_ble_split_battery(&[1, 1, 20, 0]).unwrap();
        state.refresh_derived();
        assert!(state.any_low && state.any_charging);
        assert_eq!(state.lowest_level, Some(0));
        state.left.charging = Some(false);
        state.charger.mode = Some("locked".into());
        state.refresh_derived();
        assert_eq!(state.left.power_source, None);
        assert!(!state.any_charging && !state.charger.can_stop);
        assert_eq!(
            format_waybar_payload(&state, false)["class"],
            json!(["connected", "ble", "low", "fault"])
        );
    }

    #[test]
    fn waybar_omits_percentage_without_a_reading() {
        let mut state = KeyboardState::default();
        for (show, text) in [(false, ""), (true, "󰌌")] {
            assert_eq!(
                format_waybar_payload(&state, show),
                json!({
                    "text": text, "tooltip": "ZMK keyboard: not connected",
                    "class": ["disconnected"]
                })
            );
        }
        state.connected = true;
        state.transport = "usb".into();
        assert_eq!(
            format_waybar_payload(&state, false),
            json!({
                "text": "󰌌", "tooltip": "ZMK Keyboard (USB)",
                "class": ["connected", "usb"]
            })
        );
    }
}
