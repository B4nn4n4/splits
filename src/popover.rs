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
    pub notifications_sensitive: bool,
    pub notification_subtitle: String,
}

pub fn view(snapshot: Option<&KeyboardState>) -> View<'_> {
    let title = snapshot
        .filter(|s| s.connected)
        .and_then(|s| s.model.as_deref().or(s.name.as_deref()))
        .unwrap_or("ZMK Keyboard");
    let offline = KeyboardState::default();
    let state = snapshot.unwrap_or(&offline);
    let charger = &state.charger;
    let subtitle = if state.connected {
        let mut parts = vec![state.transport.to_uppercase()];
        if charger.supported {
            if let Some(mode) = &charger.mode {
                parts.push(mode.to_uppercase());
            }
            if charger.limit80_capped == Some(true) {
                parts.push("80% CAP".into());
            }
        }
        parts.join(" · ")
    } else if snapshot.is_none() {
        "DAEMON UNAVAILABLE".into()
    } else {
        "DISCONNECTED".into()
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
        notifications: snapshot.is_some() && state.notifications_enabled,
        notifications_sensitive: snapshot.is_some(),
        notification_subtitle: snapshot
            .map(|s| format!("Alert at or below {}%", s.low_battery_threshold))
            .unwrap_or_default(),
    }
}

pub enum Action {
    SetLimit(bool),
    StopCharging,
    SetNotifications(bool),
}

impl Action {
    async fn send(self, proxy: &Proxy<'_>) -> zbus::Result<()> {
        let reply = match self {
            Self::SetLimit(active) => {
                let policy = if active { "on" } else { "off" };
                proxy.call_method("SetChargeLimit", &(policy,)).await
            }
            Self::StopCharging => proxy.call_method("StopCharging", &()).await,
            Self::SetNotifications(enabled) => {
                proxy.call_method("SetNotifications", &(enabled,)).await
            }
        };
        reply.map(|_| ())
    }
}

#[derive(Clone, Default)]
pub struct Update {
    /// Counts the daemons seen so far. Send it back with each action.
    pub daemon: u64,
    pub state: Option<KeyboardState>,
    pub warning: Option<&'static str>,
}

pub async fn run_worker(
    bus: &Connection,
    states: UnboundedSender<Update>,
    mut actions: UnboundedReceiver<(u64, Action)>,
) -> zbus::Result<()> {
    let proxy = client::proxy(bus).await?;
    let mut owners = proxy.receive_owner_changed().await?;
    let mut daemon = 0;
    // Drop outstanding calls and buffered signals with their owner. A newly
    // started daemon may have published its first state before we noticed it.
    loop {
        tokio::select! {
            biased;
            _ = states.closed() => return Ok(()),
            owner = owners.next() => {
                if owner.is_none() {
                    return Ok(());
                }
                daemon += 1;
            }
            result = follow_daemon(&proxy, daemon, &states, &mut actions) => return result,
        }
    }
}

async fn follow_daemon(
    proxy: &Proxy<'_>,
    daemon: u64,
    states: &UnboundedSender<Update>,
    actions: &mut UnboundedReceiver<(u64, Action)>,
) -> zbus::Result<()> {
    // Subscribe to StateChanged signals before requesting the initial snapshot.
    let mut changes = proxy.receive_signal("StateChanged").await?;
    let mut current = Update {
        daemon,
        state: snapshot(proxy).await,
        warning: None,
    };
    let _ = states.send(current.clone());
    // Trigger an automatic background refresh on open so state is always fresh.
    let refresh = client::refresh(proxy).fuse();
    tokio::pin!(refresh);
    // Handle UI actions serially, but keep listening to the daemon during a
    // slow write. Dropping this stream on an owner change also cancels the wait.
    let replies = futures_util::stream::unfold(actions, |rx| async move {
        let action = loop {
            let (shown, action) = rx.recv().await?;
            // The previous daemon may have shown another keyboard.
            if shown == daemon {
                break action;
            }
        };
        let hardware = !matches!(action, Action::SetNotifications(_));
        Some(((hardware, action.send(proxy).await), rx))
    });
    tokio::pin!(replies);
    loop {
        // The daemon signals each change before it replies, so replies carry nothing
        // new. Showing them could bring back a state from before a later signal.
        tokio::select! {
            biased;
            message = changes.next() => {
                let Some(message) = message else { return Ok(()) };
                let raw = message.body().deserialize::<String>().ok();
                let Some(state) = raw.and_then(|s| serde_json::from_str(&s).ok()) else {
                    continue;
                };
                current.state = Some(state);
            }
            reply = replies.next() => {
                let Some((hardware, result)) = reply else { return Ok(()) };
                let warned = current.warning.take().is_some();
                match result {
                    Ok(()) if !warned => continue,
                    Ok(()) => {}
                    Err(err) => {
                        // GTK moved the switch already. Reapply the daemon's state,
                        // or the last confirmed state if the read also failed.
                        if hardware && client::timed_out(&err) {
                            current.warning = Some(client::TIMEOUT_WARNING);
                        }
                        current.state = snapshot(proxy).await.or(current.state);
                    }
                }
            }
            Ok(_) = &mut refresh => {
                if current.state.is_some() {
                    continue;
                }
                // The first read got no answer, but now the daemon responds.
                current.state = snapshot(proxy).await;
            }
        }
        let _ = states.send(current.clone());
    }
}

async fn snapshot(proxy: &Proxy<'_>) -> Option<KeyboardState> {
    let raw = client::get_state(proxy).await.ok()?;
    serde_json::from_str(&raw).ok()
}
