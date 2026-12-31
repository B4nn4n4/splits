use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use tokio::sync::{Mutex, mpsc};
use tokio::time::timeout;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, Value};
use zbus::{Connection, MatchRule, MessageStream, interface};

use crate::ble::{BATTERY_IFACE, BLUEZ_BUS, BluezBackend, CommandError, KEYBOARD_CHANGED};
use crate::client;
use crate::icon::IconPalette;
use crate::notify::{Alert, NotificationTracker, Urgency};
use crate::protocol::{KeyboardState, merge_keyboard_states};
use crate::tray::{
    DBusMenu, MENU_ID_NOTIFICATIONS, MENU_ID_OPEN, MENU_ID_REFRESH, MENU_ID_ROOT, MENU_PATH,
    SNI_PATH, SNW_BUS, StatusNotifierItem, TrayCommand, charger_menu_ids, register_tray_item,
};
use crate::usb::{UsbRoots, UsbScanner};
use crate::{BUS_NAME, IFACE_NAME, OBJ_PATH};

const SESSION_TIMEOUT: Duration = Duration::from_secs(1);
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
    last_state: Mutex<Option<KeyboardState>>,
    /// Held during a poll. Keeps a USB scan that outlived its poll.
    poll_lock: Mutex<UsbScanner>,
    polls: AtomicU64,
    notifier: std::sync::Mutex<NotificationTracker>,
    ble: Option<BluezBackend>,
    usb_roots: UsbRoots,
    session_bus: Connection,
}

fn tray_title(state: &KeyboardState) -> &str {
    state
        .model
        .as_deref()
        .or(state.name.as_deref())
        .unwrap_or("ZMK Keyboard")
}

impl DaemonCore {
    fn state_json(&self) -> String {
        let st = self.state.read().unwrap();
        serde_json::to_string(&*st).unwrap_or_else(|_| "{}".to_string())
    }

    async fn publish(&self, force_emit: bool) {
        // Serialize signals, but let other polls and settings update GetState meanwhile.
        let mut last = self.last_state.lock().await;
        let st = self.state.read().unwrap().clone();
        if !force_emit && last.as_ref().is_some_and(|prev| prev.comparable_eq(&st)) {
            return;
        }
        let json = serde_json::to_string(&st).unwrap_or_else(|_| "{}".to_string());
        let updates = self.emit_updates(&json, &st, last.as_ref());
        if timeout(SESSION_TIMEOUT, updates).await.is_ok() {
            *last = Some(st);
        }
    }

    async fn emit_updates(&self, json: &str, st: &KeyboardState, previous: Option<&KeyboardState>) {
        if let Ok(iface_ref) = self
            .session_bus
            .object_server()
            .interface::<_, SplitsApi>(OBJ_PATH)
            .await
        {
            let _ = SplitsApi::state_changed(iface_ref.signal_emitter(), json).await;
        }
        if self.enable_tray {
            // Elapsed charge time belongs in StateChanged, but no tray property
            // or menu item displays it.
            if let Some(prev) = previous
                && prev.charger.seconds != st.charger.seconds
            {
                let mut prev = prev.clone();
                prev.charger.seconds = st.charger.seconds;
                if prev.comparable_eq(st) {
                    return;
                }
            }
            if let Ok(sni_ref) = self
                .session_bus
                .object_server()
                .interface::<_, StatusNotifierItem>(SNI_PATH)
                .await
            {
                let emitter = sni_ref.signal_emitter();
                if previous.is_none_or(|prev| tray_title(prev) != tray_title(st)) {
                    let _ = StatusNotifierItem::new_title(emitter).await;
                }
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
                let _ =
                    DBusMenu::layout_updated(menu_ref.signal_emitter(), rev, MENU_ID_ROOT).await;
            }
        }
    }

    /// Returns false if no notification service took the message.
    async fn send_notification(&self, urgency: Urgency, summary: &str, body: &str) -> bool {
        let urgency_byte: u8 = match urgency {
            Urgency::Normal => 1,
            Urgency::Critical => 2,
        };
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("urgency", Value::from(urgency_byte));
        let actions: Vec<&str> = Vec::new();
        let sent = timeout(
            SESSION_TIMEOUT,
            self.session_bus.call_method(
                Some(NOTIFY_BUS),
                NOTIFY_PATH,
                Some(NOTIFY_IFACE),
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
            ),
        )
        .await;
        // Without an answer the message may still appear, so that counts as sent.
        !matches!(sent, Ok(Err(e)) if !client::timed_out(&e))
    }

    async fn read_keyboards(&self) -> Vec<Alert> {
        let polls = self.polls.load(Ordering::SeqCst);
        let mut usb = self.poll_lock.lock().await;
        if self.polls.load(Ordering::SeqCst) != polls {
            // Another caller's poll started after this request, so its result is fresh.
            return Vec::new();
        }
        self.polls.fetch_add(1, Ordering::SeqCst);
        let ble = async {
            match &self.ble {
                Some(ble) => ble.poll().await,
                None => None,
            }
        };
        let usb = usb.scan(&self.usb_roots, &self.name_filter);
        let (ble_state, usb_list) = tokio::join!(ble, usb);

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .ok();
        // Merge with the current setting in the same critical section as the
        // write so a concurrent SetNotifications cannot be overwritten.
        let mut state = self.state.write().unwrap();
        let mut next = merge_keyboard_states(
            ble_state,
            usb_list,
            state.notifications_enabled,
            self.low_threshold,
            now,
        );
        // Use the first poll of each selection as its ID. Ordinary refreshes
        // keep existing controls valid, even if the battery reading changed.
        if next.charger.supported && next.ble_path.is_some() {
            let same = next.ble_path == state.ble_path && next.ble_address == state.ble_address;
            next.charger_target = state.charger_target.filter(|_| same).or(Some(polls));
        }
        *state = next;
        // Alerts can become eligible even when the readings haven't changed.
        self.notifier.lock().unwrap().evaluate(&state)
    }

    async fn poll_once(&self, force_emit: bool) {
        let alerts = self.read_keyboards().await;
        self.publish(force_emit).await;
        for alert in alerts {
            if !self
                .send_notification(alert.urgency, &alert.summary, &alert.body)
                .await
            {
                self.notifier.lock().unwrap().undelivered(&alert);
            }
        }
    }

    async fn set_charge_limit(
        &self,
        policy: &str,
        shown: &KeyboardState,
    ) -> Result<String, CommandError> {
        let ble = self
            .ble
            .as_ref()
            .ok_or_else(|| "System BlueZ bus unavailable".to_string())?;
        let result = ble.set_charge_limit_for(policy, Some(shown)).await;
        self.poll_once(result.is_ok()).await;
        result.map(|_| self.state_json())
    }

    async fn stop_charging(&self, shown: &KeyboardState) -> Result<String, CommandError> {
        let ble = self
            .ble
            .as_ref()
            .ok_or_else(|| "System BlueZ bus unavailable".to_string())?;
        let result = ble.stop_charging_for(Some(shown)).await;
        self.poll_once(result.is_ok()).await;
        result.map(|_| self.state_json())
    }

    async fn tray_charger_action(&self, id: i32) -> Result<(), CommandError> {
        // The tray toggle and its target must come from the same snapshot.
        // The keyboard may have changed since DBusMenu queued this item.
        let shown = self.state.read().unwrap().clone();
        let (limit, stop) = charger_menu_ids(&shown).ok_or(KEYBOARD_CHANGED)?;
        if id == limit {
            let policy = match shown.charger.limit80_effective {
                Some(true) => "off",
                _ => "on",
            };
            self.set_charge_limit(policy, &shown).await?;
        } else if id == stop {
            self.stop_charging(&shown).await?;
        } else {
            return Err(KEYBOARD_CHANGED.into());
        }
        Ok(())
    }

    async fn set_notifications(&self, enabled: bool) -> bool {
        self.state.write().unwrap().notifications_enabled = enabled;
        self.publish(true).await;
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
                let res: Result<(), CommandError> = match id {
                    MENU_ID_OPEN => {
                        self.toggle_popover();
                        Ok(())
                    }
                    MENU_ID_REFRESH => {
                        self.poll_once(true).await;
                        Ok(())
                    }
                    MENU_ID_NOTIFICATIONS => {
                        let cur = self.state.read().unwrap().notifications_enabled;
                        self.set_notifications(!cur).await;
                        Ok(())
                    }
                    _ => self.tray_charger_action(id).await,
                };
                if let Err(err) = res {
                    eprintln!("splitsd: menu action {id} failed: {err}");
                    self.send_notification(
                        Urgency::Normal,
                        "ZMK Keyboard action failed",
                        &err.to_string(),
                    )
                    .await;
                }
            }
        }
    }
}

fn command_error(error: CommandError) -> zbus::fdo::Error {
    match error {
        CommandError::Failed(message) => zbus::fdo::Error::Failed(message),
        CommandError::Unconfirmed(_) => zbus::fdo::Error::TimedOut(error.to_string()),
    }
}

struct SplitsApi {
    core: Arc<DaemonCore>,
}

impl SplitsApi {
    // CLI calls act on the current keyboard. Popover calls must still match
    // the selection that GTK rendered. Both pass this snapshot to discovery.
    fn charger_snapshot(&self, target: Option<u64>) -> zbus::fdo::Result<KeyboardState> {
        let state = self.core.state.read().unwrap();
        if target.is_some() && state.charger_target != target {
            return Err(zbus::fdo::Error::Failed(KEYBOARD_CHANGED.into()));
        }
        Ok(state.clone())
    }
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
        let shown = self.charger_snapshot(None)?;
        self.core
            .set_charge_limit(&policy, &shown)
            .await
            .map_err(command_error)
    }

    async fn stop_charging(&self) -> zbus::fdo::Result<String> {
        let shown = self.charger_snapshot(None)?;
        self.core.stop_charging(&shown).await.map_err(command_error)
    }

    async fn set_charge_limit_for(&self, target: u64, policy: String) -> zbus::fdo::Result<String> {
        let shown = self.charger_snapshot(Some(target))?;
        self.core
            .set_charge_limit(&policy, &shown)
            .await
            .map_err(command_error)
    }

    async fn stop_charging_for(&self, target: u64) -> zbus::fdo::Result<String> {
        let shown = self.charger_snapshot(Some(target))?;
        self.core.stop_charging(&shown).await.map_err(command_error)
    }

    async fn set_notifications(&self, enabled: bool) -> bool {
        self.core.set_notifications(enabled).await
    }

    #[zbus(signal)]
    async fn state_changed(ctx: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;
}

/// Whether a BlueZ signal can change what the daemon shows. `shown` is the path of
/// the keyboard it shows now.
fn bluez_changed(msg: &zbus::Message, shown: Option<&str>) -> bool {
    // A scan adds and removes a bare Device1 for every advertiser in range. Only a
    // connected device, its GATT objects or an adapter can matter here. Battery1
    // never decides which keyboard is chosen, and phones and headphones have it too.
    let relevant = |iface: &str| {
        matches!(
            iface,
            "org.bluez.Adapter1"
                | "org.bluez.GattService1"
                | "org.bluez.GattCharacteristic1"
                | "org.bluez.GattDescriptor1"
        )
    };
    let header = msg.header();
    let body = msg.body();
    match header.member().map(|m| m.as_str()) {
        Some("InterfacesAdded") => {
            type Interfaces<'a> = HashMap<&'a str, HashMap<&'a str, Value<'a>>>;
            let Ok((path, added)) = body.deserialize::<(ObjectPath<'_>, Interfaces<'_>)>() else {
                return false;
            };
            added.iter().any(|(iface, props)| {
                let connected = props.get("Connected") == Some(&Value::from(true));
                relevant(iface)
                    || (*iface == "org.bluez.Device1" && connected)
                    || (*iface == BATTERY_IFACE && shown == Some(path.as_str()))
            })
        }
        Some("InterfacesRemoved") => {
            body.deserialize::<(ObjectPath<'_>, Vec<&str>)>()
                .is_ok_and(|(path, removed)| {
                    removed.into_iter().any(|iface| {
                        relevant(iface) || (iface == BATTERY_IFACE && shown == Some(path.as_str()))
                    })
                })
        }
        Some("PropertiesChanged") => {
            // BlueZ also reports Value after every GATT read, including our own.
            let Ok((iface, changed, invalidated)) =
                body.deserialize::<(&str, HashMap<&str, Value<'_>>, Vec<&str>)>()
            else {
                return false;
            };
            let path = header.path().map(|p| p.as_str());
            changed
                .keys()
                .copied()
                .chain(invalidated)
                .any(|key| match (iface, key) {
                    ("org.bluez.Device1", "Connected" | "ServicesResolved")
                    | ("org.bluez.Adapter1", "Powered") => true,
                    (BATTERY_IFACE, "Percentage") => path == shown,
                    _ => false,
                })
        }
        _ => false,
    }
}

async fn watch_bluez(
    bus: Connection,
    state: Arc<RwLock<KeyboardState>>,
    wakeup: mpsc::Sender<()>,
) -> zbus::Result<()> {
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
                let shown = state.read().unwrap().ble_path.clone();
                if !bluez_changed(&msg, shown.as_deref()) {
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

async fn watch_tray(bus: Connection) -> zbus::Result<()> {
    let Some(unique) = bus.unique_name() else {
        return Ok(());
    };
    // Subscribe before registering so we also catch restarts during registration.
    let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
    let mut owners = dbus
        .receive_name_owner_changed_with_args(&[(0, SNW_BUS)])
        .await?;
    register_tray_item(&bus, unique.as_str()).await;

    // Re-register if StatusNotifierWatcher restarts (e.g. Waybar reload)
    while let Some(signal) = owners.next().await {
        if signal.args().is_ok_and(|args| args.new_owner().is_some()) {
            register_tray_item(&bus, unique.as_str()).await;
        }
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
        last_state: Mutex::new(None),
        poll_lock: Mutex::new(UsbScanner::default()),
        polls: AtomicU64::new(0),
        notifier: std::sync::Mutex::new(NotificationTracker::new(config.low_threshold, 5)),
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
        tokio::spawn(watch_bluez(bus, state.clone(), wake_tx));
    }

    if enable_tray {
        tokio::spawn(watch_tray(session_bus.clone()));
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
                        let icon = StatusNotifierItem::new_icon(sni_ref.signal_emitter());
                        let _ = timeout(SESSION_TIMEOUT, icon).await;
                    }
                } else if !pulse_flag.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    if let Ok(sni_ref) = bus_pulse
                        .object_server()
                        .interface::<_, StatusNotifierItem>(SNI_PATH)
                        .await
                    {
                        let icon = StatusNotifierItem::new_icon(sni_ref.signal_emitter());
                        let _ = timeout(SESSION_TIMEOUT, icon).await;
                    }
                }
            }
        });
    }

    let poll = async {
        core.poll_once(true).await;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(config.poll_interval) => {}
                Some(()) = wake_rx.recv() => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    // Fold a burst of service discovery signals into this poll.
                    let _ = wake_rx.try_recv();
                }
            }
            core.poll_once(false).await;
        }
    };
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = poll => {}
    }
    Ok(())
}
