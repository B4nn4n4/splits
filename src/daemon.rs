use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use tokio::sync::{Mutex, mpsc};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::Value;
use zbus::{Connection, MatchRule, MessageStream, interface};

use crate::ble::{BLUEZ_BUS, BluezBackend};
use crate::icon::IconPalette;
use crate::notify::NotificationTracker;
use crate::protocol::{KeyboardState, merge_keyboard_states};
use crate::tray::{
    DBusMenu, MENU_ID_LIMIT_TOGGLE, MENU_ID_NOTIFICATIONS, MENU_ID_OPEN, MENU_ID_REFRESH,
    MENU_ID_ROOT, MENU_ID_STOP_CHARGING, MENU_PATH, SNI_PATH, SNW_BUS, StatusNotifierItem,
    TrayCommand, register_tray_item,
};
use crate::usb::{UsbRoots, scan_usb_keyboards_in};
use crate::{BUS_NAME, IFACE_NAME, OBJ_PATH};

const NOTIFY_BUS: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

/// Everything the daemon needs besides its two bus connections.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub poll_interval: Duration,
    pub low_threshold: u8,
    pub name_filter: String,
    pub enable_tray: bool,
    pub show_disconnected: bool,
    pub notifications_enabled: bool,
    pub icon_palette: IconPalette,
    pub usb_roots: UsbRoots,
    pub debug: bool,
}

struct DaemonCore {
    low_threshold: u8,
    name_filter: String,
    enable_tray: bool,
    show_disconnected: bool,
    state: Arc<RwLock<KeyboardState>>,
    notifications_enabled: Mutex<bool>,
    last_state: Mutex<Option<KeyboardState>>,
    poll_lock: Mutex<()>,
    notifier: Mutex<NotificationTracker>,
    ble: Option<BluezBackend>,
    usb_roots: UsbRoots,
    session_bus: Connection,
}

impl DaemonCore {
    fn state_json(&self) -> String {
        let st = self.state.read().unwrap();
        serde_json::to_string(&*st).unwrap_or_else(|_| "{}".to_string())
    }

    async fn emit_updates(&self, json: &str, st: &KeyboardState) {
        if let Ok(iface_ref) = self
            .session_bus
            .object_server()
            .interface::<_, SplitsApi>(OBJ_PATH)
            .await
        {
            let _ = SplitsApi::state_changed(iface_ref.signal_emitter(), json).await;
        }
        if self.enable_tray {
            if let Ok(sni_ref) = self
                .session_bus
                .object_server()
                .interface::<_, StatusNotifierItem>(SNI_PATH)
                .await
            {
                let emitter = sni_ref.signal_emitter();
                let _ = StatusNotifierItem::new_icon(emitter).await;
                let _ = StatusNotifierItem::new_tool_tip(emitter).await;
                let status = if st.connected || self.show_disconnected {
                    "Active"
                } else {
                    "Passive"
                };
                let _ = StatusNotifierItem::new_status(emitter, status).await;
            }
            if let Ok(menu_ref) = self
                .session_bus
                .object_server()
                .interface::<_, DBusMenu>(MENU_PATH)
                .await
            {
                let rev = menu_ref.get().await.next_revision();
                let _ = DBusMenu::layout_updated(menu_ref.signal_emitter(), rev, MENU_ID_ROOT).await;
            }
        }
    }

    async fn send_notification(&self, urgency: &str, summary: &str, body: &str) {
        let urgency_byte: u8 = match urgency {
            "low" => 0,
            "critical" => 2,
            _ => 1,
        };
        let Ok(proxy) =
            zbus::Proxy::new(&self.session_bus, NOTIFY_BUS, NOTIFY_PATH, NOTIFY_IFACE).await
        else {
            return;
        };
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("urgency", Value::from(urgency_byte));
        let actions: Vec<&str> = Vec::new();
        let _ = proxy
            .call::<_, _, u32>(
                "Notify",
                &(
                    "splits",
                    0u32,
                    "input-keyboard",
                    summary,
                    body,
                    actions,
                    hints,
                    -1i32,
                ),
            )
            .await;
    }

    async fn poll_once(&self, force_emit: bool) -> KeyboardState {
        let _guard = self.poll_lock.lock().await;
        let ble_state = match &self.ble {
            Some(ble) => ble.poll().await,
            None => None,
        };
        let filter = self.name_filter.clone();
        let roots = self.usb_roots.clone();
        let usb_list = tokio::task::spawn_blocking(move || {
            scan_usb_keyboards_in(&roots.sys_hidraw, &roots.dev, &filter)
        })
        .await
        .unwrap_or_default();
        let usb_state = usb_list.into_iter().next();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .ok();
        let notif_enabled = *self.notifications_enabled.lock().await;
        let new_state = merge_keyboard_states(
            ble_state,
            usb_state,
            notif_enabled,
            self.low_threshold,
            now,
        );

        let mut last = self.last_state.lock().await;
        let changed = force_emit
            || last
                .as_ref()
                .is_none_or(|prev| !prev.comparable_eq(&new_state));

        *self.state.write().unwrap() = new_state.clone();

        if changed {
            *last = Some(new_state.clone());
            drop(last);
            let json = serde_json::to_string(&new_state).unwrap_or_else(|_| "{}".to_string());
            self.emit_updates(&json, &new_state).await;
        } else {
            drop(last);
        }

        // Alerts can become eligible even when the readings haven't changed.
        let alerts = self.notifier.lock().await.evaluate(&new_state);
        for alert in alerts {
            self.send_notification(alert.urgency, &alert.summary, &alert.body)
                .await;
        }

        new_state
    }

    async fn set_charge_limit(&self, policy: &str) -> Result<String, String> {
        let ble = self
            .ble
            .as_ref()
            .ok_or_else(|| "System BlueZ bus unavailable".to_string())?;
        ble.set_charge_limit(policy).await?;
        self.poll_once(true).await;
        Ok(self.state_json())
    }

    async fn stop_charging(&self) -> Result<String, String> {
        let ble = self
            .ble
            .as_ref()
            .ok_or_else(|| "System BlueZ bus unavailable".to_string())?;
        ble.stop_charging().await?;
        self.poll_once(true).await;
        Ok(self.state_json())
    }

    async fn set_notifications(&self, enabled: bool) -> bool {
        *self.notifications_enabled.lock().await = enabled;
        let st = {
            let mut st = self.state.write().unwrap();
            st.notifications_enabled = enabled;
            st.clone()
        };
        *self.last_state.lock().await = Some(st.clone());
        let json = serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string());
        self.emit_updates(&json, &st).await;
        enabled
    }

    fn toggle_popover(&self) {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("splits-ui")))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| std::path::PathBuf::from("splits-ui"));
        let _ = tokio::process::Command::new(exe).spawn();
    }

    async fn handle_tray_cmd(&self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::TogglePopover => self.toggle_popover(),
            TrayCommand::Refresh => {
                self.poll_once(true).await;
            }
            TrayCommand::MenuAction(id) => {
                let res: Result<(), String> = match id {
                    MENU_ID_OPEN => {
                        self.toggle_popover();
                        Ok(())
                    }
                    MENU_ID_REFRESH => {
                        self.poll_once(true).await;
                        Ok(())
                    }
                    MENU_ID_NOTIFICATIONS => {
                        let cur = *self.notifications_enabled.lock().await;
                        self.set_notifications(!cur).await;
                        Ok(())
                    }
                    MENU_ID_LIMIT_TOGGLE => {
                        let cur_on = self
                            .state
                            .read()
                            .unwrap()
                            .charger
                            .limit80_effective
                            == Some(true);
                        let next = if cur_on { "off" } else { "on" };
                        self.set_charge_limit(next).await.map(|_| ())
                    }
                    MENU_ID_STOP_CHARGING => self.stop_charging().await.map(|_| ()),
                    _ => Ok(()),
                };
                if let Err(err) = res {
                    eprintln!("splitsd: menu action {id} failed: {err}");
                    self.send_notification("normal", "ZMK Keyboard action failed", &err)
                        .await;
                }
            }
        }
    }
}

struct SplitsApi {
    core: Arc<DaemonCore>,
}

#[interface(name = "dev.b4nn4n4.Splits1")]
impl SplitsApi {
    fn get_state(&self) -> String {
        self.core.state_json()
    }

    async fn refresh(&self) -> String {
        self.core.poll_once(false).await;
        self.core.state_json()
    }

    async fn set_charge_limit(&self, policy: String) -> zbus::fdo::Result<String> {
        self.core
            .set_charge_limit(&policy)
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn stop_charging(&self) -> zbus::fdo::Result<String> {
        self.core
            .stop_charging()
            .await
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn set_notifications(&self, enabled: bool) -> bool {
        self.core.set_notifications(enabled).await
    }

    #[zbus(signal)]
    async fn state_changed(ctx: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;
}

fn bluez_changed(msg: &zbus::Message) -> bool {
    let header = msg.header();
    match header.member().map(|m| m.as_str()) {
        Some("InterfacesAdded" | "InterfacesRemoved") => true,
        Some("PropertiesChanged") => {
            // BlueZ also reports Value after every GATT read, including our own.
            let body = msg.body();
            let Ok((iface, changed, invalidated)) =
                body.deserialize::<(&str, HashMap<&str, Value<'_>>, Vec<&str>)>()
            else {
                return false;
            };
            changed.keys().copied().chain(invalidated).any(|key| {
                matches!(
                    (iface, key),
                    ("org.bluez.Device1", "Connected" | "ServicesResolved")
                        | ("org.bluez.Battery1", "Percentage")
                        | ("org.bluez.Adapter1", "Powered")
                )
            })
        }
        _ => false,
    }
}

async fn watch_bluez(bus: Connection, wakeup: mpsc::Sender<()>) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BLUEZ_BUS)?
        .build();
    let mut signals = MessageStream::for_match_rule(rule, &bus, None).await?;
    // A daemon restart need not emit InterfacesRemoved or InterfacesAdded.
    let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
    let mut owners = dbus
        .receive_name_owner_changed_with_args(&[(0, BLUEZ_BUS)])
        .await?;
    loop {
        tokio::select! {
            Some(Ok(msg)) = signals.next() => {
                if !bluez_changed(&msg) {
                    continue;
                }
            }
            Some(_) = owners.next() => {}
            _ = wakeup.closed() => break,
        }
        let _ = wakeup.try_send(());
    }
    Ok(())
}

/// Serve the D-Bus API and tray on `session_bus` and poll until Ctrl-C.
///
/// `system_bus` is where BlueZ lives. Without it only USB keyboards are seen.
pub async fn run(
    session_bus: Connection,
    system_bus: Option<Connection>,
    config: DaemonConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let enable_tray = config.enable_tray;
    let show_disconnected = config.show_disconnected;
    let notifications_enabled = config.notifications_enabled;

    let ble = system_bus
        .as_ref()
        .map(|bus| BluezBackend::new(bus.clone(), config.name_filter.clone()));

    let mut initial_state = KeyboardState::default();
    initial_state.notifications_enabled = notifications_enabled;
    initial_state.low_battery_threshold = config.low_threshold;
    let state = Arc::new(RwLock::new(initial_state));

    let core = Arc::new(DaemonCore {
        low_threshold: config.low_threshold,
        name_filter: config.name_filter.clone(),
        enable_tray,
        show_disconnected,
        state: state.clone(),
        notifications_enabled: Mutex::new(notifications_enabled),
        last_state: Mutex::new(None),
        poll_lock: Mutex::new(()),
        notifier: Mutex::new(NotificationTracker::new(config.low_threshold, 5)),
        ble,
        usb_roots: config.usb_roots.clone(),
        session_bus: session_bus.clone(),
    });

    session_bus
        .object_server()
        .at(OBJ_PATH, SplitsApi { core: core.clone() })
        .await?;

    let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();
    let pulse_on = Arc::new(std::sync::atomic::AtomicBool::new(true));
    if enable_tray {
        session_bus
            .object_server()
            .at(
                SNI_PATH,
                StatusNotifierItem::new(
                    state.clone(),
                    tray_tx.clone(),
                    show_disconnected,
                    pulse_on.clone(),
                    config.icon_palette,
                ),
            )
            .await?;
        session_bus
            .object_server()
            .at(MENU_PATH, DBusMenu::new(state.clone(), tray_tx.clone()))
            .await?;
    }

    session_bus.request_name(BUS_NAME).await?;
    if config.debug {
        eprintln!("splitsd: listening on {BUS_NAME} ({IFACE_NAME})");
    }

    // Watch BlueZ signals for immediate wakeup
    let (wake_tx, mut wake_rx) = mpsc::channel(1);
    if let Some(bus) = system_bus {
        tokio::spawn(watch_bluez(bus, wake_tx));
    }

    core.poll_once(true).await;

    if enable_tray {
        if let Some(unique) = session_bus.unique_name() {
            let unique_str = unique.as_str().to_string();
            let _ = register_tray_item(&session_bus, &unique_str).await;

            // Re-register if StatusNotifierWatcher restarts (e.g. Waybar reload)
            let bus_watch = session_bus.clone();
            tokio::spawn(async move {
                if let Ok(rule) = MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface("org.freedesktop.DBus")
                    .and_then(|b| b.member("NameOwnerChanged"))
                    .map(|b| b.build())
                {
                    if let Ok(mut stream) = MessageStream::for_match_rule(rule, &bus_watch, None).await {
                        while let Some(Ok(msg)) = stream.next().await {
                            if let Ok((name, _old, new)) = msg.body().deserialize::<(String, String, String)>() {
                                if name == SNW_BUS && !new.is_empty() {
                                    let _ = register_tray_item(&bus_watch, &unique_str).await;
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    // Handle tray commands
    let core_tray = core.clone();
    tokio::spawn(async move {
        while let Some(cmd) = tray_rx.recv().await {
            let c = core_tray.clone();
            tokio::spawn(async move {
                c.handle_tray_cmd(cmd).await;
            });
        }
    });

    // Pulse charging half icon every 800ms while any half is charging (green=USB, turquoise=Qi).
    if enable_tray {
        let bus_pulse = session_bus.clone();
        let state_pulse = state.clone();
        let pulse_flag = pulse_on.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(800));
            loop {
                interval.tick().await;
                let charging = state_pulse.read().unwrap().any_charging;
                if charging {
                    let prev = pulse_flag.load(std::sync::atomic::Ordering::Relaxed);
                    pulse_flag.store(!prev, std::sync::atomic::Ordering::Relaxed);
                    if let Ok(sni_ref) = bus_pulse
                        .object_server()
                        .interface::<_, StatusNotifierItem>(SNI_PATH)
                        .await
                    {
                        let _ = StatusNotifierItem::new_icon(sni_ref.signal_emitter()).await;
                    }
                } else if !pulse_flag.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    if let Ok(sni_ref) = bus_pulse
                        .object_server()
                        .interface::<_, StatusNotifierItem>(SNI_PATH)
                        .await
                    {
                        let _ = StatusNotifierItem::new_icon(sni_ref.signal_emitter()).await;
                    }
                }
            }
        });
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(config.poll_interval) => {
                core.poll_once(false).await;
            }
            Some(()) = wake_rx.recv() => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                // Fold a burst of service discovery signals into this poll.
                let _ = wake_rx.try_recv();
                core.poll_once(false).await;
            }
        }
    }

    Ok(())
}
