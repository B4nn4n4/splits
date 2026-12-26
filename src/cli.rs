//! One-shot CLI queries, with explicit hardware roots for direct polling.

use std::time::{SystemTime, UNIX_EPOCH};

use zbus::Connection;

use crate::ble::BluezBackend;
use crate::protocol::{KeyboardState, format_waybar_payload, merge_keyboard_states};
use crate::usb::{UsbRoots, scan_usb_keyboards_in};
use crate::{BUS_NAME, IFACE_NAME, OBJ_PATH};

pub enum Snapshot {
    Status { pretty: bool },
    Waybar { show_disconnected: bool },
}

impl Snapshot {
    /// Only connect to BlueZ and scan USB if the daemon could not supply a snapshot.
    pub async fn read(
        &self,
        session: Option<&Connection>,
        system: impl Future<Output = zbus::Result<Connection>>,
        roots: &UsbRoots,
        filter: &str,
    ) -> String {
        let raw = match session {
            Some(bus) => daemon_get_state(bus).await.ok(),
            None => None,
        };
        let raw = match raw {
            Some(raw) => raw,
            None => {
                let state = direct_poll(system.await.ok(), roots, filter).await;
                serde_json::to_string(&state).unwrap()
            }
        };
        match self {
            Self::Status { pretty: false } => raw,
            Self::Status { pretty: true } => serde_json::from_str::<serde_json::Value>(&raw)
                .and_then(|v| serde_json::to_string_pretty(&v))
                .unwrap_or(raw),
            Self::Waybar { show_disconnected } => {
                let state = serde_json::from_str(&raw).unwrap_or_default();
                format_waybar_payload(&state, *show_disconnected).to_string()
            }
        }
    }
}

async fn direct_poll(system: Option<Connection>, roots: &UsbRoots, filter: &str) -> KeyboardState {
    let ble_state = match system {
        Some(sys_bus) => BluezBackend::new(sys_bus, filter.to_string()).poll().await,
        None => None,
    };
    let usb_state = scan_usb_keyboards_in(&roots.sys_hidraw, &roots.dev, filter)
        .into_iter()
        .next();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .ok();
    merge_keyboard_states(ble_state, usb_state, true, 20, now)
}

pub async fn daemon_get_state(bus: &Connection) -> zbus::Result<String> {
    let proxy = zbus::Proxy::new(bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await?;
    proxy.call("GetState", &()).await
}
