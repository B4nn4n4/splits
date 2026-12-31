//! Popover presentation and actions independent of GTK.

use futures_util::{FutureExt, StreamExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use zbus::fdo::DBusProxy;
use zbus::names::OwnedUniqueName;
use zbus::{Connection, Proxy};

use crate::client;
use crate::protocol::{HalfBattery, KeyboardState};
use crate::{BUS_NAME, IFACE_NAME, OBJ_PATH};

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
    async fn send(self, proxy: &Proxy<'_>, charger: Option<u64>) -> zbus::Result<()> {
        // Never fall back to an untargeted command against an older daemon.
        let target = || {
            charger.ok_or_else(|| {
                zbus::Error::Failure("Restart splitsd to use charger controls.".into())
            })
        };
        let reply = match self {
            Self::SetLimit(active) => {
                let policy = if active { "on" } else { "off" };
                proxy
                    .call_method("SetChargeLimitFor", &(target()?, policy))
                    .await
            }
            Self::StopCharging => proxy.call_method("StopChargingFor", &(target()?,)).await,
            Self::SetNotifications(enabled) => {
                proxy.call_method("SetNotifications", &(enabled,)).await
            }
        };
        reply.map(|_| ())
    }
}

/// The bus name of one running daemon process, which no later process gets.
pub type Daemon = Option<OwnedUniqueName>;

/// Bound to the update GTK rendered, even if the worker has already received a newer one.
#[derive(Clone, Default, PartialEq)]
pub struct Target {
    daemon: Daemon,
    charger: Option<u64>,
}

#[derive(Clone, Default)]
pub struct Update {
    /// Where `state` comes from. Actions go back to this daemon only.
    pub daemon: Daemon,
    pub state: Option<KeyboardState>,
    pub warning: Option<String>,
}

impl Update {
    pub fn target(&self) -> Target {
        Target {
            daemon: self.daemon.clone(),
            charger: self.state.as_ref().and_then(|state| state.charger_target),
        }
    }
}

fn charger_warning(error: zbus::Error) -> String {
    if client::timed_out(&error) {
        return client::TIMEOUT_WARNING.into();
    }
    match error {
        zbus::Error::MethodError(_, Some(message), _) if !message.trim().is_empty() => message,
        other => other.to_string(),
    }
}

pub async fn run_worker(
    bus: &Connection,
    states: UnboundedSender<Update>,
    mut actions: UnboundedReceiver<(Target, Action)>,
) -> zbus::Result<()> {
    let dbus = DBusProxy::new(bus).await?;
    let mut owners = dbus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?;
    let mut daemon = dbus.get_name_owner(BUS_NAME.try_into()?).await.ok();
    // Drop outstanding calls and buffered signals with their owner. A newly
    // started daemon may have published its first state before we noticed it.
    loop {
        tokio::select! {
            biased;
            _ = states.closed() => return Ok(()),
            change = owners.next() => {
                let Some(change) = change else { return Ok(()) };
                let owner = change.args()?.new_owner().as_ref().map(|name| name.to_owned());
                daemon = owner.map(Into::into);
            }
            result = follow_daemon(bus, &daemon, &states, &mut actions) => return result,
        }
    }
}

async fn follow_daemon(
    bus: &Connection,
    daemon: &Daemon,
    states: &UnboundedSender<Update>,
    actions: &mut UnboundedReceiver<(Target, Action)>,
) -> zbus::Result<()> {
    let Some(name) = daemon else {
        let _ = states.send(Update::default());
        return std::future::pending().await;
    };
    let proxy = &Proxy::new(bus, name.as_ref(), OBJ_PATH, IFACE_NAME).await?;
    // Subscribe to StateChanged signals before requesting the initial snapshot.
    let mut changes = proxy.receive_signal("StateChanged").await?;
    let mut current = Update {
        daemon: daemon.clone(),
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
        let (charger, action) = loop {
            let (shown, action) = rx.recv().await?;
            // The previous daemon may have shown another keyboard.
            if shown.daemon == *daemon {
                break (shown.charger, action);
            }
        };
        let hardware = !matches!(action, Action::SetNotifications(_));
        Some(((hardware, action.send(proxy, charger).await), rx))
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
                        current.warning = hardware.then(|| charger_warning(err));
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
