//! Popover presentation and actions independent of GTK.

use futures_util::{FutureExt, StreamExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use zbus::{Connection, Proxy};

use crate::client;
use crate::protocol::{HalfBattery, KeyboardState};

pub struct HalfView {
    pub fraction: f64,
    pub percentage: String,
    pub status: String,
    pub bar_class: Option<&'static str>,
    pub percentage_class: Option<&'static str>,
    pub status_class: Option<&'static str>,
}

impl HalfView {
    fn new(state: &KeyboardState, half: &HalfBattery, source: Option<&str>) -> Self {
        let Some(level) = half.level.filter(|_| state.connected && half.available) else {
            return Self {
                fraction: 0.0,
                percentage: "—".into(),
                status: "Offline".into(),
                bar_class: Some("unavailable"),
                percentage_class: None,
                status_class: None,
            };
        };

        let mut row = Self {
            fraction: f64::from(level.min(100)) / 100.0,
            percentage: format!("{level}%"),
            status: String::new(),
            bar_class: None,
            percentage_class: None,
            status_class: None,
        };
        if half.charging == Some(true) {
            let (class, text) = match source {
                Some("Qi") => ("charging-qi", "Qi".into()),
                Some(src) => ("charging", format!("Charging · {src}")),
                None => ("charging", "Charging".into()),
            };
            row.status = text;
            row.bar_class = Some(class);
            row.status_class = Some(class);
        } else if level <= state.low_battery_threshold {
            row.status = "Low".into();
            row.bar_class = Some("low");
            row.percentage_class = Some("low");
        }
        row
    }
}

pub struct ChargerView {
    pub limit_active: bool,
    pub limit_subtitle: &'static str,
    pub can_stop: bool,
}

pub struct View<'a> {
    pub title: &'a str,
    pub subtitle: String,
    pub left: HalfView,
    pub right: HalfView,
    pub charger: Option<ChargerView>,
    pub notifications: bool,
    pub notification_subtitle: String,
}

pub fn view(state: &KeyboardState) -> View<'_> {
    let charger = &state.charger;
    let (title, subtitle) = if state.connected {
        let title = state
            .model
            .as_deref()
            .or(state.name.as_deref())
            .unwrap_or("ZMK Keyboard");
        let mut parts = vec![state.transport.to_uppercase()];
        if charger.supported {
            if let Some(mode) = &charger.mode {
                parts.push(mode.to_uppercase());
            }
            if charger.limit80_capped == Some(true) {
                parts.push("80% CAP".into());
            }
        }
        (title, parts.join(" · "))
    } else {
        ("ZMK Keyboard", "DISCONNECTED".into())
    };
    View {
        title,
        subtitle,
        left: HalfView::new(
            state,
            &state.left,
            state
                .left
                .power_source
                .as_deref()
                .or(charger.power_source.as_deref()),
        ),
        right: HalfView::new(state, &state.right, state.right.power_source.as_deref()),
        charger: (state.connected && charger.supported).then_some(ChargerView {
            limit_active: charger.limit80_effective == Some(true),
            limit_subtitle: if charger.limit80_capped == Some(true) {
                "Capped at 80% — replug to recharge"
            } else if charger.limit80_pending == Some(true) {
                "Saving to keyboard flash…"
            } else {
                "Stop USB & Qi charging at 80%"
            },
            can_stop: charger.can_stop,
        }),
        notifications: state.notifications_enabled,
        notification_subtitle: format!("Alert at or below {}%", state.low_battery_threshold),
    }
}

pub enum Action {
    SetLimit(bool),
    StopCharging,
    SetNotifications(bool),
}

impl Action {
    async fn send(self, proxy: &Proxy<'_>) -> zbus::Result<Option<String>> {
        match self {
            Self::SetLimit(active) => {
                let policy = if active { "on" } else { "off" };
                proxy.call("SetChargeLimit", &(policy,)).await.map(Some)
            }
            Self::StopCharging => proxy.call("StopCharging", &()).await.map(Some),
            Self::SetNotifications(enabled) => {
                proxy
                    .call::<_, _, bool>("SetNotifications", &(enabled,))
                    .await?;
                Ok(None)
            }
        }
    }
}

pub async fn run_worker(
    bus: &Connection,
    states: UnboundedSender<KeyboardState>,
    mut actions: UnboundedReceiver<Action>,
) -> zbus::Result<()> {
    let proxy = client::proxy(bus).await?;
    // Subscribe to StateChanged signals before requesting the initial snapshot.
    let mut changes = proxy.receive_signal("StateChanged").await?;
    let mut current = snapshot(&proxy).await;
    if let Some(state) = &current {
        let _ = states.send(state.clone());
    }
    // Trigger an automatic background refresh on open so state is always fresh.
    let refresh = proxy.call::<_, _, String>("Refresh", &()).fuse();
    tokio::pin!(refresh);
    // Handle UI actions
    loop {
        let raw = tokio::select! {
            result = &mut refresh => {
                result.ok()
            }
            message = changes.next() => {
                let Some(message) = message else { return Ok(()) };
                message.body().deserialize::<String>().ok()
            }
            action = actions.recv() => {
                let Some(action) = action else { return Ok(()) };
                match action.send(&proxy).await {
                    Ok(raw) => raw,
                    Err(_) => {
                        // GTK moved the switch already. Reapply the daemon's state,
                        // or the last confirmed state if the read also failed.
                        current = snapshot(&proxy).await.or(current);
                        if let Some(state) = &current {
                            let _ = states.send(state.clone());
                        }
                        continue;
                    }
                }
            }
        };
        if let Some(state) = raw.and_then(|s| serde_json::from_str::<KeyboardState>(&s).ok()) {
            let _ = states.send(state.clone());
            current = Some(state);
        }
    }
}

async fn snapshot(proxy: &Proxy<'_>) -> Option<KeyboardState> {
    let raw = client::get_state(proxy).await.ok()?;
    serde_json::from_str(&raw).ok()
}
