mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use common::PrivateBus;
use futures_util::StreamExt;
use splits::icon::render_tray_icon;
use splits::protocol::{HalfBattery, HatsuChargerState, KeyboardState};
use splits::tray::*;
use tokio::sync::mpsc;
use tokio::time::timeout;
use zbus::proxy::{Builder, CacheProperties};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{Connection, Proxy};

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type ToolTip = (String, Pixmaps, String, String);
type Properties = HashMap<String, OwnedValue>;
type Item = (i32, Properties, Vec<OwnedValue>);

async fn host_connection(bus: &PrivateBus) -> Connection {
    zbus::connection::Builder::address(bus.address())
        .unwrap()
        .method_timeout(Duration::from_secs(3))
        .build()
        .await
        .unwrap()
}

struct Tray {
    server: Connection,
    sni: Proxy<'static>,
    menu: Proxy<'static>,
    state: Arc<RwLock<KeyboardState>>,
    pulse: Arc<AtomicBool>,
    commands: mpsc::UnboundedReceiver<TrayCommand>,
    _bus: PrivateBus,
}

impl Tray {
    async fn new(state: KeyboardState, show_disconnected: bool) -> Self {
        let bus = PrivateBus::start();
        let state = Arc::new(RwLock::new(state));
        let pulse = Arc::new(AtomicBool::new(true));
        let (tx, commands) = mpsc::unbounded_channel();
        let item = StatusNotifierItem::new(
            state.clone(),
            tx.clone(),
            show_disconnected,
            pulse.clone(),
            "#abcdef".parse().unwrap(),
        );
        let menu = DBusMenu::new(state.clone(), tx);
        // serve_at waits for dispatch to start before the host's first method call.
        let server = zbus::connection::Builder::address(bus.address())
            .unwrap()
            .serve_at(SNI_PATH, item)
            .unwrap()
            .serve_at(MENU_PATH, menu)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = host_connection(&bus).await;

        // A host reads the properties again after NewIcon, NewStatus, etc.
        let proxy = |path: &'static str, interface: &'static str| {
            Builder::<Proxy>::new(&client)
                .destination(server.unique_name().unwrap().to_owned())
                .unwrap()
                .path(path)
                .unwrap()
                .interface(interface)
                .unwrap()
                .cache_properties(CacheProperties::No)
                .build()
        };
        let sni = proxy("/StatusNotifierItem", "org.kde.StatusNotifierItem")
            .await
            .unwrap();
        let menu = proxy("/MenuBar", "com.canonical.dbusmenu").await.unwrap();
        Self {
            server,
            sni,
            menu,
            state,
            pulse,
            commands,
            _bus: bus,
        }
    }

    async fn layout(&self, parent: i32, depth: i32, names: &[&str]) -> (u32, Item) {
        self.menu
            .call("GetLayout", &(parent, depth, names))
            .await
            .unwrap()
    }
}

fn charging() -> KeyboardState {
    let mut state = KeyboardState {
        connected: true,
        name: Some("Hatsu Left".into()),
        model: Some("Hatsu".into()),
        left: HalfBattery {
            available: true,
            level: Some(12),
            charging: Some(true),
            ..Default::default()
        },
        right: HalfBattery {
            available: true,
            level: Some(63),
            ..Default::default()
        },
        charger: HatsuChargerState {
            supported: true,
            mode: Some("charging".into()),
            limit80_effective: Some(true),
            ..Default::default()
        },
        ..Default::default()
    };
    state.refresh_derived();
    state
}

#[tokio::test]
async fn host_reads_live_status_tooltip_and_argb_pixmaps() {
    let tray = Tray::new(KeyboardState::default(), false).await;
    let sni = &tray.sni;
    assert_eq!(
        sni.get_property::<String>("Category").await.unwrap(),
        "Hardware"
    );
    assert_eq!(sni.get_property::<String>("Id").await.unwrap(), "splits");
    assert_eq!(
        sni.get_property::<String>("Status").await.unwrap(),
        "Passive"
    );
    let tooltip: ToolTip = sni.get_property("ToolTip").await.unwrap();
    assert_eq!(tooltip.2, "ZMK Keyboard");
    assert_eq!(tooltip.3, "Disconnected");
    assert!(!sni.get_property::<bool>("ItemIsMenu").await.unwrap());
    let path: OwnedObjectPath = sni.get_property("Menu").await.unwrap();
    assert_eq!(path.as_str(), tray.menu.path().as_str());
    assert_eq!(tray.menu.get_property::<u32>("Version").await.unwrap(), 3);

    *tray.state.write().unwrap() = charging();
    assert_eq!(
        sni.get_property::<String>("Status").await.unwrap(),
        "Active"
    );
    assert_eq!(sni.get_property::<String>("Title").await.unwrap(), "Hatsu");
    let tooltip: ToolTip = sni.get_property("ToolTip").await.unwrap();
    assert_eq!(tooltip.2, "Hatsu");
    assert_eq!(tooltip.3, "L 12% · R 63%");
    let palette = "#abcdef".parse().unwrap();
    for pulse in [true, false] {
        tray.pulse.store(pulse, Ordering::Relaxed);
        let pixmaps: Pixmaps = sni.get_property("IconPixmap").await.unwrap();
        assert_eq!(
            pixmaps,
            [render_tray_icon(&charging(), 32, pulse, &palette)]
        );
    }
}

#[tokio::test]
async fn activation_and_secondary_activation_send_one_distinct_command_each() {
    let mut tray = Tray::new(KeyboardState::default(), true).await;
    let sni = &tray.sni;
    assert_eq!(
        sni.get_property::<String>("Status").await.unwrap(),
        "Active"
    );
    sni.call::<_, _, ()>("Activate", &(10, 20)).await.unwrap();
    sni.call::<_, _, ()>("SecondaryActivate", &(10, 20))
        .await
        .unwrap();
    sni.call::<_, _, ()>("ContextMenu", &(10, 20))
        .await
        .unwrap();
    sni.call::<_, _, ()>("Scroll", &(-1, "vertical"))
        .await
        .unwrap();
    assert!(matches!(
        tray.commands.try_recv(),
        Ok(TrayCommand::TogglePopover)
    ));
    assert!(matches!(tray.commands.try_recv(), Ok(TrayCommand::Refresh)));
    assert!(tray.commands.is_empty());
}

#[tokio::test]
async fn menu_shows_only_current_charger_actions() {
    let tray = Tray::new(KeyboardState::default(), false).await;
    let ids = async || {
        let (_, (_, _, children)) = tray.layout(0, -1, &[]).await;
        children
            .into_iter()
            .map(|item| Item::try_from(item).unwrap().0)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids().await, [1, 20, 21, 22]);
    *tray.state.write().unwrap() = charging();
    assert_eq!(ids().await, [1, 4, 12, 15, 20, 21, 22]);
    tray.state.write().unwrap().charger.can_stop = false;
    assert_eq!(ids().await, [1, 4, 12, 20, 21, 22]);
    tray.state.write().unwrap().charger.supported = false;
    assert_eq!(ids().await, [1, 20, 21, 22]);
}

#[tokio::test]
async fn depth_zero_returns_only_the_parent() {
    let tray = Tray::new(charging(), false).await;
    let (_, (id, props, children)) = tray.layout(0, 0, &[]).await;
    assert_eq!(id, 0);
    assert_eq!(
        <&str>::try_from(&props["children-display"]).unwrap(),
        "submenu"
    );
    assert!(children.is_empty());
}

#[tokio::test]
async fn child_layout_describes_that_item() {
    let tray = Tray::new(charging(), false).await;
    let (_, (id, props, children)) = tray.layout(MENU_ID_STOP_CHARGING, -1, &[]).await;
    assert_eq!(id, MENU_ID_STOP_CHARGING);
    assert_eq!(<&str>::try_from(&props["label"]).unwrap(), "Stop Charging");
    assert!(!props.contains_key("children-display"));
    assert!(children.is_empty());
}

#[tokio::test]
async fn stale_items_cannot_serve_as_layout_parents() {
    let tray = Tray::new(charging(), false).await;
    tray.state.write().unwrap().charger.can_stop = false;
    let result = tray
        .menu
        .call::<_, _, (u32, Item)>(
            "GetLayout",
            &(MENU_ID_STOP_CHARGING, -1, Vec::<String>::new()),
        )
        .await;
    assert!(matches!(result, Err(zbus::Error::MethodError(..))));
}

#[tokio::test]
async fn layout_filters_the_parent_and_each_child() {
    let tray = Tray::new(charging(), false).await;
    let (_, (_, props, children)) = tray.layout(0, 1, &["label", "unknown"]).await;
    assert!(props.is_empty());
    let labels: Vec<_> = children
        .into_iter()
        .map(|child| {
            let (_, mut props, _) = Item::try_from(child).unwrap();
            let label = props.remove("label").map(|v| String::try_from(v).unwrap());
            assert!(props.is_empty());
            label
        })
        .collect();
    assert_eq!(
        labels.iter().map(Option::as_deref).collect::<Vec<_>>(),
        [
            Some("Open Splits"),
            None,
            Some("80% Charge Limit"),
            Some("Stop Charging"),
            None,
            Some("Low Battery Alerts"),
            Some("Refresh Now")
        ]
    );
}

#[tokio::test]
async fn empty_group_queries_return_the_whole_layout() {
    let tray = Tray::new(charging(), false).await;
    let (_, (id, root, children)) = tray.layout(0, -1, &[]).await;
    let mut expected = vec![(id, root)];
    for child in children {
        let (id, props, _) = Item::try_from(child).unwrap();
        expected.push((id, props));
    }
    let all: Vec<(i32, Properties)> = tray
        .menu
        .call(
            "GetGroupProperties",
            &(Vec::<i32>::new(), Vec::<String>::new()),
        )
        .await
        .unwrap();
    assert_eq!(all.len(), expected.len());
    assert_eq!(all, expected);
}

#[tokio::test]
async fn group_properties_filter_names_and_skip_missing_items() {
    let tray = Tray::new(charging(), false).await;
    tray.state.write().unwrap().notifications_enabled = false;
    let props: Vec<(i32, Properties)> = tray
        .menu
        .call(
            "GetGroupProperties",
            &(vec![21, 999, 12], vec!["toggle-state", "unknown"]),
        )
        .await
        .unwrap();
    let toggle = |value: i32| HashMap::from([("toggle-state".into(), OwnedValue::from(value))]);
    assert_eq!(props, [(21, toggle(0)), (12, toggle(1))]);
}

#[tokio::test]
async fn single_property_queries_include_the_menu_root() {
    let tray = Tray::new(charging(), false).await;
    let display: OwnedValue = tray
        .menu
        .call("GetProperty", &(0, "children-display"))
        .await
        .unwrap();
    assert_eq!(String::try_from(display).unwrap(), "submenu");
    let checked: OwnedValue = tray
        .menu
        .call("GetProperty", &(12, "toggle-state"))
        .await
        .unwrap();
    assert_eq!(i32::try_from(checked).unwrap(), 1);
}

fn event(id: i32, name: &str) -> (i32, &str, OwnedValue, u32) {
    (id, name, OwnedValue::from(0), 123)
}

impl Tray {
    async fn click(&self, id: i32) {
        self.menu
            .call::<_, _, ()>("Event", &event(id, "clicked"))
            .await
            .unwrap();
    }

    fn expect_actions(&mut self, ids: &[i32]) {
        for expected in ids {
            let cmd = self.commands.try_recv().unwrap();
            assert!(
                matches!(cmd, TrayCommand::MenuAction(id) if id == *expected),
                "expected action {expected}, got {cmd:?}"
            );
        }
        assert!(
            self.commands.is_empty(),
            "unexpected command: {:?}",
            self.commands.try_recv()
        );
    }
}

#[tokio::test]
async fn clicks_send_one_command_per_visible_action_only() {
    let mut tray = Tray::new(charging(), false).await;
    for id in [0, 1, 4, 12, 15, 20, 21, 22, 999] {
        tray.click(id).await;
    }
    tray.menu
        .call::<_, _, ()>("Event", &event(15, "hovered"))
        .await
        .unwrap();
    tray.expect_actions(&[1, 12, 15, 21, 22]);
}

#[tokio::test]
async fn stale_charger_clicks_cannot_reach_the_daemon() {
    let mut tray = Tray::new(charging(), false).await;
    tray.state.write().unwrap().charger.can_stop = false;
    tray.click(15).await;
    tray.click(12).await;
    tray.expect_actions(&[12]);

    *tray.state.write().unwrap() = charging();
    tray.state.write().unwrap().connected = false;
    tray.click(12).await;
    tray.click(15).await;
    tray.expect_actions(&[]);

    *tray.state.write().unwrap() = charging();
    tray.state.write().unwrap().charger.supported = false;
    tray.click(12).await;
    tray.click(15).await;
    tray.expect_actions(&[]);
}

#[tokio::test]
async fn grouped_clicks_obey_the_same_visibility_and_action_rules() {
    let mut tray = Tray::new(charging(), false).await;
    tray.state.write().unwrap().charger.can_stop = false;
    let events = vec![
        event(12, "clicked"),
        event(0, "clicked"),
        event(4, "clicked"),
        event(15, "clicked"),
        event(22, "opened"),
        event(999, "clicked"),
        event(22, "clicked"),
    ];
    let errors: Vec<i32> = tray.menu.call("EventGroup", &(events,)).await.unwrap();
    tray.expect_actions(&[12, 22]);
    assert_eq!(errors, [15, 999]);
}

#[tokio::test]
async fn groups_report_unknown_ids_even_for_non_click_events() {
    let tray = Tray::new(KeyboardState::default(), false).await;
    let events = vec![
        event(0, "opened"),
        event(12, "hovered"),
        event(999, "closed"),
    ];
    let errors: Vec<i32> = tray.menu.call("EventGroup", &(events,)).await.unwrap();
    assert_eq!(errors, [12, 999]);
    assert!(tray.commands.is_empty());
}

#[tokio::test]
async fn about_to_show_group_reports_missing_items_without_requesting_updates() {
    let tray = Tray::new(KeyboardState::default(), false).await;
    let (updates, errors): (Vec<i32>, Vec<i32>) = tray
        .menu
        .call("AboutToShowGroup", &(vec![0, 15, 20, 999],))
        .await
        .unwrap();
    assert!(updates.is_empty());
    assert_eq!(errors, [15, 999]);
    assert!(
        !tray
            .menu
            .call::<_, _, bool>("AboutToShow", &(0,))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn event_group_rejects_an_entirely_stale_batch() {
    let tray = Tray::new(KeyboardState::default(), false).await;
    let events = vec![event(12, "clicked"), event(15, "clicked")];
    let result = tray
        .menu
        .call::<_, _, Vec<i32>>("EventGroup", &(events,))
        .await;
    assert!(matches!(result, Err(zbus::Error::MethodError(..))));
    assert!(tray.commands.is_empty());
}

#[tokio::test]
async fn about_to_show_group_rejects_an_entirely_stale_batch() {
    let tray = Tray::new(KeyboardState::default(), false).await;
    let result = tray
        .menu
        .call::<_, _, (Vec<i32>, Vec<i32>)>("AboutToShowGroup", &(vec![12, 15],))
        .await;
    assert!(matches!(result, Err(zbus::Error::MethodError(..))));
}

struct Watcher {
    requests: mpsc::UnboundedSender<String>,
    hang: bool,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(&self, service: String) {
        self.requests.send(service).unwrap();
        if self.hang {
            std::future::pending::<()>().await;
        }
    }
}

async fn watcher(host: &Connection, hang: bool) -> mpsc::UnboundedReceiver<String> {
    let (requests, rx) = mpsc::unbounded_channel();
    host.object_server()
        .at("/StatusNotifierWatcher", Watcher { requests, hang })
        .await
        .unwrap();
    host.request_name("org.kde.StatusNotifierWatcher")
        .await
        .unwrap();
    rx
}

#[tokio::test]
async fn registration_reports_whether_the_watcher_acknowledged_the_service_name() {
    let tray = Tray::new(charging(), false).await;
    let service = tray.server.unique_name().unwrap().as_str();
    assert!(!register_tray_item(&tray.server, service).await);
    let mut requests = watcher(tray.sni.connection(), false).await;
    assert!(register_tray_item(&tray.server, service).await);
    assert_eq!(requests.try_recv().unwrap(), service);
    assert!(requests.is_empty());
}

#[tokio::test]
async fn registration_returns_false_when_the_watcher_never_replies() {
    let tray = Tray::new(charging(), false).await;
    let service = tray.server.unique_name().unwrap().as_str();
    let mut requests = watcher(tray.sni.connection(), true).await;
    let result = timeout(
        Duration::from_secs(3),
        register_tray_item(&tray.server, service),
    )
    .await
    .expect("watcher registration never timed out");
    assert!(!result);
    assert_eq!(requests.try_recv().unwrap(), service);
}

#[tokio::test]
async fn a_hung_watcher_cannot_block_daemon_tray_commands() {
    use common::TempDir;
    use splits::daemon::{self, DaemonConfig};

    let bus = PrivateBus::start();
    let host = host_connection(&bus).await;
    let mut requests = watcher(&host, true).await;
    let session = bus.connect().await;
    let dir = TempDir::new();
    let config = DaemonConfig {
        poll_interval: Duration::from_secs(60),
        low_threshold: 20,
        name_filter: String::new(),
        enable_tray: true,
        show_disconnected: true,
        notifications_enabled: true,
        icon_palette: Default::default(),
        usb_roots: dir.empty_usb_roots(),
        debug: false,
    };
    let daemon = tokio::spawn(async move {
        daemon::run(session, None, config).await.unwrap();
    });

    let limit = Duration::from_secs(3);
    let service = timeout(limit, requests.recv()).await.unwrap().unwrap();
    let menu = Proxy::new(&host, service, "/MenuBar", "com.canonical.dbusmenu")
        .await
        .unwrap();
    let alerts = async || {
        let (revision, (_, props, _)): (u32, Item) = menu
            .call("GetLayout", &(21, 0, vec!["toggle-state"]))
            .await
            .unwrap();
        (revision, i32::try_from(&props["toggle-state"]).unwrap())
    };
    let (old, checked) = alerts().await;
    assert_eq!(checked, 1);
    let mut updates = menu.receive_signal("LayoutUpdated").await.unwrap();
    menu.call::<_, _, ()>("Event", &event(21, "clicked"))
        .await
        .unwrap();
    let update = timeout(limit, updates.next())
        .await
        .expect("daemon never handled the click")
        .unwrap();
    let (published, parent): (u32, i32) = update.body().deserialize().unwrap();
    assert_eq!(parent, 0);
    assert!(published > old);
    assert_eq!(alerts().await, (published, 0));
    daemon.abort();
}
