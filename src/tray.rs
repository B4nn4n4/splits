use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::timeout;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, fdo, interface};

use crate::icon::{ICON_SIZE, IconPalette, render_tray_icon};
use crate::protocol::KeyboardState;

pub const SNI_PATH: &str = "/StatusNotifierItem";
pub const MENU_PATH: &str = "/MenuBar";
pub const SNW_BUS: &str = "org.kde.StatusNotifierWatcher";
pub const SNW_PATH: &str = "/StatusNotifierWatcher";
pub const SNW_IFACE: &str = "org.kde.StatusNotifierWatcher";

pub const MENU_ID_ROOT: i32 = 0;
pub const MENU_ID_OPEN: i32 = 1;
pub const MENU_ID_SEP1: i32 = 4;
pub const MENU_ID_LIMIT_TOGGLE: i32 = 12;
pub const MENU_ID_STOP_CHARGING: i32 = 15;
pub const MENU_ID_SEP2: i32 = 20;
pub const MENU_ID_NOTIFICATIONS: i32 = 21;
pub const MENU_ID_REFRESH: i32 = 22;

#[derive(Debug, Clone)]
pub enum TrayCommand {
    TogglePopover,
    MenuAction(i32),
    Refresh,
}

type MenuItem = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn ov_str(s: &str) -> OwnedValue {
    Value::from(s).try_to_owned().unwrap()
}

fn ov_bool(b: bool) -> OwnedValue {
    OwnedValue::from(b)
}

fn ov_i32(v: i32) -> OwnedValue {
    OwnedValue::from(v)
}

// DBusMenu clicks carry only an item ID, not the layout revision. Keep both
// IDs stable for a selection and never reuse them for another keyboard.
pub(crate) fn charger_menu_ids(state: &KeyboardState) -> Option<(i32, i32)> {
    let target = i32::try_from(state.charger_target?).ok()?;
    // The first pair is 12 and 15. Later pairs start at 28, past all fixed IDs.
    let offset = target.checked_mul(16)?;
    Some((
        offset + MENU_ID_LIMIT_TOGGLE,
        offset + MENU_ID_STOP_CHARGING,
    ))
}

pub fn build_menu_items(state: &KeyboardState) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = Vec::new();

    let push_sep = |items: &mut Vec<MenuItem>, id: i32| {
        let mut props = HashMap::new();
        props.insert("type".to_string(), ov_str("separator"));
        items.push((id, props, Vec::new()));
    };

    let push_action = |items: &mut Vec<MenuItem>, id: i32, label: &str| {
        let mut props = HashMap::new();
        props.insert("label".to_string(), ov_str(label));
        props.insert("enabled".to_string(), ov_bool(true));
        props.insert("visible".to_string(), ov_bool(true));
        items.push((id, props, Vec::new()));
    };

    let push_toggle = |items: &mut Vec<MenuItem>, id: i32, label: &str, kind: &str, checked: bool| {
        let mut props = HashMap::new();
        props.insert("label".to_string(), ov_str(label));
        props.insert("toggle-type".to_string(), ov_str(kind));
        props.insert("toggle-state".to_string(), ov_i32(if checked { 1 } else { 0 }));
        props.insert("enabled".to_string(), ov_bool(true));
        props.insert("visible".to_string(), ov_bool(true));
        items.push((id, props, Vec::new()));
    };

    push_action(&mut items, MENU_ID_OPEN, "Open Splits");

    if state.connected
        && state.charger.supported
        && let Some((limit, stop)) = charger_menu_ids(state)
    {
        push_sep(&mut items, MENU_ID_SEP1);
        push_toggle(
            &mut items,
            limit,
            "80% Charge Limit",
            "checkmark",
            state.charger.limit80_effective == Some(true),
        );
        if state.charger.can_stop {
            push_action(&mut items, stop, "Stop Charging");
        }
    }

    push_sep(&mut items, MENU_ID_SEP2);
    push_toggle(
        &mut items,
        MENU_ID_NOTIFICATIONS,
        "Low Battery Alerts",
        "checkmark",
        state.notifications_enabled,
    );
    push_action(&mut items, MENU_ID_REFRESH, "Refresh Now");
    items
}

pub struct DBusMenu {
    state: Arc<RwLock<KeyboardState>>,
    tx: mpsc::UnboundedSender<TrayCommand>,
    revision: std::sync::atomic::AtomicU32,
}

impl DBusMenu {
    pub fn new(state: Arc<RwLock<KeyboardState>>, tx: mpsc::UnboundedSender<TrayCommand>) -> Self {
        Self {
            state,
            tx,
            revision: std::sync::atomic::AtomicU32::new(1),
        }
    }

    pub fn next_revision(&self) -> u32 {
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    }

    // The menu is flat. Keep the root first, followed by its children in display order.
    fn items(&self, property_names: &[String]) -> Vec<MenuItem> {
        let mut items = build_menu_items(&self.state.read().unwrap());
        let root = HashMap::from([("children-display".to_string(), ov_str("submenu"))]);
        items.insert(0, (MENU_ID_ROOT, root, Vec::new()));
        if !property_names.is_empty() {
            for (_, props, _) in &mut items {
                props.retain(|name, _| property_names.contains(name));
            }
        }
        items
    }

    // Return whether the ID exists, even for non-actionable items and non-click events.
    fn handle_event(&self, items: &[MenuItem], id: i32, event: &str) -> bool {
        let Some((_, props, _)) = items.iter().find(|item| item.0 == id) else {
            return false;
        };
        if event == "clicked"
            && props.get("enabled") == Some(&ov_bool(true))
            && props.get("visible") == Some(&ov_bool(true))
        {
            let _ = self.tx.send(TrayCommand::MenuAction(id));
        }
        true
    }
}

fn group_errors(count: usize, missing: Vec<i32>) -> fdo::Result<Vec<i32>> {
    if count > 0 && missing.len() == count {
        return Err(fdo::Error::InvalidArgs("No matching menu items".into()));
    }
    Ok(missing)
}

#[interface(name = "com.canonical.dbusmenu")]
impl DBusMenu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> fdo::Result<(u32, MenuItem)> {
        let rev = self.revision.load(std::sync::atomic::Ordering::Relaxed);
        let mut items = self.items(&property_names).into_iter();
        let mut parent = items
            .find(|(id, _, _)| *id == parent_id)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("Unknown menu item {parent_id}")))?;
        if parent_id == MENU_ID_ROOT && recursion_depth != 0 {
            parent.2 = items
                .map(|item| OwnedValue::try_from(Value::from(item)).unwrap())
                .collect();
        }
        Ok((rev, parent))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let items = self.items(&property_names);
        if ids.is_empty() {
            return items.into_iter().map(|(id, props, _)| (id, props)).collect();
        }
        ids.into_iter()
            .filter_map(|id| {
                let (_, props, _) = items.iter().find(|item| item.0 == id)?;
                Some((id, props.clone()))
            })
            .collect()
    }

    fn get_property(&self, item_id: i32, name: String) -> OwnedValue {
        self.items(&[])
            .into_iter()
            .find(|item| item.0 == item_id)
            .and_then(|(_, mut props, _)| props.remove(&name))
            .unwrap_or_else(|| ov_str(""))
    }

    fn event(&self, item_id: i32, event_id: String, _data: Value<'_>, _timestamp: u32) {
        self.handle_event(&self.items(&[]), item_id, &event_id);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> fdo::Result<Vec<i32>> {
        let items = self.items(&[]);
        let count = events.len();
        let mut missing = Vec::new();
        for (item_id, event_id, _, _) in events {
            if !self.handle_event(&items, item_id, &event_id) {
                missing.push(item_id);
            }
        }
        group_errors(count, missing)
    }

    fn about_to_show(&self, _item_id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, ids: Vec<i32>) -> fdo::Result<(Vec<i32>, Vec<i32>)> {
        let items = self.items(&[]);
        let count = ids.len();
        let missing = ids
            .into_iter()
            .filter(|id| !items.iter().any(|item| item.0 == *id))
            .collect();
        Ok((Vec::new(), group_errors(count, missing)?))
    }

    #[zbus(signal)]
    pub async fn layout_updated(
        ctx: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

pub struct StatusNotifierItem {
    state: Arc<RwLock<KeyboardState>>,
    tx: mpsc::UnboundedSender<TrayCommand>,
    show_disconnected: bool,
    pulse_on: Arc<std::sync::atomic::AtomicBool>,
    palette: IconPalette,
}

impl StatusNotifierItem {
    pub fn new(
        state: Arc<RwLock<KeyboardState>>,
        tx: mpsc::UnboundedSender<TrayCommand>,
        show_disconnected: bool,
        pulse_on: Arc<std::sync::atomic::AtomicBool>,
        palette: IconPalette,
    ) -> Self {
        Self {
            state,
            tx,
            show_disconnected,
            pulse_on,
            palette,
        }
    }
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusNotifierItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "Hardware"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "splits"
    }

    #[zbus(property)]
    fn title(&self) -> String {
        let st = self.state.read().unwrap();
        st.model
            .clone()
            .or_else(|| st.name.clone())
            .unwrap_or_else(|| "ZMK Keyboard".to_string())
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        let st = self.state.read().unwrap();
        if st.connected || self.show_disconnected {
            "Active"
        } else {
            "Passive"
        }
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let st = self.state.read().unwrap().clone();
        let pulse = self.pulse_on.load(std::sync::atomic::Ordering::Relaxed);
        let (w, h, data) = render_tray_icon(&st, ICON_SIZE, pulse, &self.palette);
        vec![(w, h, data)]
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        let st = self.state.read().unwrap().clone();
        let title = st
            .model
            .clone()
            .or_else(|| st.name.clone())
            .unwrap_or_else(|| "ZMK Keyboard".to_string());
        // Keep hover tooltip minimal; left-click popover shows full details.
        let desc = if !st.connected {
            "Disconnected".to_string()
        } else {
            let mut parts = Vec::new();
            if st.left.available {
                if let Some(l) = st.left.level {
                    parts.push(format!("L {l}%"));
                }
            }
            if st.right.available {
                if let Some(r) = st.right.level {
                    parts.push(format!("R {r}%"));
                }
            }
            parts.join(" · ")
        };
        (String::new(), Vec::new(), title, desc)
    }

    /// False so left-click calls Activate() -> opens GTK4 popover, while right-click opens DBusMenu.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::TogglePopover);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::Refresh);
    }

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: String) {}

    #[zbus(signal)]
    pub async fn new_title(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn new_icon(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn new_tool_tip(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn new_status(ctx: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

pub async fn register_tray_item(session_bus: &Connection, service_name: &str) -> bool {
    let register = async {
        let proxy = zbus::Proxy::new(session_bus, SNW_BUS, SNW_PATH, SNW_IFACE).await?;
        proxy
            .call::<_, _, ()>("RegisterStatusNotifierItem", &(service_name,))
            .await
    };
    matches!(timeout(Duration::from_secs(1), register).await, Ok(Ok(())))
}
