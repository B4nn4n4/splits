use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use futures_util::StreamExt;
use gtk4::gdk::{Key, MemoryFormat, MemoryTexture};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, EventControllerKey,
    GestureClick, Image, Label, Orientation, ProgressBar, Separator, Switch,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use zbus::{Connection, MatchRule, MessageStream};

use splits::icon::render_rgba_icon;
use splits::protocol::KeyboardState;
use splits::{BUS_NAME, IFACE_NAME, OBJ_PATH};

enum UiAction {
    SetLimit(String),
    StopCharging,
    SetNotifications(bool),
}

const POPOVER_CSS: &str = r#"
window.splits-window {
    background-color: transparent;
}
.splits-backdrop {
    background-color: rgba(0, 0, 0, 0.004);
}
.splits-card {
    background-color: #1c1c21;
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 14px;
    padding: 16px;
    color: #e6eaf2;
    font-family: "Inter", "Cantarell", sans-serif;
}
.splits-glyph {
    font-size: 24px;
    color: #e6eaf2;
    margin-right: 10px;
}
.splits-title {
    font-size: 15px;
    font-weight: 700;
    color: #f4f6fa;
}
.splits-subtitle {
    font-size: 11px;
    color: #8f96a6;
}
.splits-section {
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 1px;
    color: #7d8596;
    margin-top: 10px;
    margin-bottom: 4px;
}
.splits-half-label {
    font-size: 13px;
    color: #cfd5e2;
    min-width: 44px;
}
.splits-half-pct {
    font-size: 13px;
    font-weight: 600;
    color: #f0f3f8;
    min-width: 38px;
}
.splits-half-pct.low {
    color: #f06060;
}
.splits-half-status {
    font-size: 11px;
    color: #8f96a6;
    min-width: 60px;
}
progressbar.splits-bar trough {
    min-height: 6px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.12);
}
progressbar.splits-bar progress {
    min-height: 6px;
    border-radius: 999px;
    background-color: #e2e8f0;
}
progressbar.splits-bar.charging progress {
    background-color: #6ee794;
}
progressbar.splits-bar.charging-qi progress {
    background-color: #2dd4bf;
}
.splits-half-status.charging {
    color: #6ee794;
}
.splits-half-status.charging-qi {
    color: #2dd4bf;
}
progressbar.splits-bar.low progress {
    background-color: #f06060;
}
progressbar.splits-bar.unavailable progress {
    background-color: rgba(255, 255, 255, 0.18);
}
separator.splits-sep {
    background-color: rgba(255, 255, 255, 0.08);
    min-height: 1px;
    margin-top: 10px;
    margin-bottom: 6px;
}
button.splits-mode-row {
    background: transparent;
    border: none;
    border-radius: 8px;
    padding: 7px 8px;
    color: #c8cfdc;
    font-size: 13px;
    box-shadow: none;
}
button.splits-mode-row:hover {
    background-color: rgba(255, 255, 255, 0.06);
}
button.splits-mode-row.active {
    color: #ffffff;
    font-weight: 600;
}
.splits-check {
    color: #60a5fa;
    font-weight: 700;
}
button.splits-danger {
    background-color: rgba(240, 96, 96, 0.16);
    color: #fca5a5;
    border: 1px solid rgba(240, 96, 96, 0.35);
    border-radius: 8px;
    padding: 6px 10px;
    font-size: 12px;
    font-weight: 600;
    margin-top: 6px;
}
button.splits-danger:hover {
    background-color: rgba(240, 96, 96, 0.28);
}
.splits-toggle-title {
    font-size: 13px;
    color: #e6eaf2;
}
.splits-toggle-sub {
    font-size: 11px;
    color: #828a9a;
}
"#;

struct HalfRowWidgets {
    bar: ProgressBar,
    pct: Label,
    status: Label,
}

struct UiWidgets {
    icon_img: Image,
    title: Label,
    subtitle: Label,
    left: HalfRowWidgets,
    right: HalfRowWidgets,
    charger_box: GtkBox,
    limit_switch: Switch,
    limit_sub: Label,
    stop_btn: Button,
    notif_switch: Switch,
    notif_sub: Label,
    syncing_switches: Rc<RefCell<bool>>,
}

fn make_half_row(name: &str) -> (GtkBox, HalfRowWidgets) {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.set_valign(Align::Center);

    let lbl = Label::new(Some(name));
    lbl.set_xalign(0.0);
    lbl.add_css_class("splits-half-label");

    let bar = ProgressBar::new();
    bar.set_hexpand(true);
    bar.set_valign(Align::Center);
    bar.add_css_class("splits-bar");

    let pct = Label::new(Some("—"));
    pct.set_xalign(1.0);
    pct.add_css_class("splits-half-pct");

    let status = Label::new(Some(""));
    status.set_xalign(1.0);
    status.add_css_class("splits-half-status");

    row.append(&lbl);
    row.append(&bar);
    row.append(&pct);
    row.append(&status);

    (row, HalfRowWidgets { bar, pct, status })
}

fn apply_half(
    widgets: &HalfRowWidgets,
    available: bool,
    level: Option<u8>,
    charging: Option<bool>,
    low_threshold: u8,
    power_source: Option<&str>,
) {
    widgets.bar.remove_css_class("charging");
    widgets.bar.remove_css_class("charging-qi");
    widgets.bar.remove_css_class("low");
    widgets.bar.remove_css_class("unavailable");
    widgets.pct.remove_css_class("low");
    widgets.status.remove_css_class("charging");
    widgets.status.remove_css_class("charging-qi");

    if !available || level.is_none() {
        widgets.bar.set_fraction(0.0);
        widgets.bar.add_css_class("unavailable");
        widgets.pct.set_text("—");
        widgets.status.set_text("Offline");
        return;
    }

    let lvl = level.unwrap();
    widgets.bar.set_fraction((lvl.min(100) as f64) / 100.0);
    widgets.pct.set_text(&format!("{lvl}%"));

    if charging == Some(true) {
        if power_source == Some("Qi") {
            widgets.bar.add_css_class("charging-qi");
            widgets.status.add_css_class("charging-qi");
            widgets.status.set_text("Qi");
        } else {
            widgets.bar.add_css_class("charging");
            widgets.status.add_css_class("charging");
            let text = match power_source {
                Some(src) => format!("Charging · {src}"),
                None => "Charging".to_string(),
            };
            widgets.status.set_text(&text);
        }
    } else if lvl <= low_threshold {
        widgets.bar.add_css_class("low");
        widgets.pct.add_css_class("low");
        widgets.status.set_text("Low");
    } else {
        widgets.status.set_text("");
    }
}

fn update_header_icon(img: &Image, st: &KeyboardState) {
    let (w, h, rgba) = render_rgba_icon(st, 36);
    let bytes = glib::Bytes::from_owned(rgba);
    let tex = MemoryTexture::new(w, h, MemoryFormat::R8g8b8a8, &bytes, (w * 4) as usize);
    img.set_paintable(Some(&tex));
}

fn apply_state(w: &UiWidgets, st: &KeyboardState) {
    update_header_icon(&w.icon_img, st);
    if !st.connected {
        w.title.set_text("ZMK Keyboard");
        w.subtitle.set_text("DISCONNECTED");
    } else {
        let title = st
            .model
            .as_deref()
            .or(st.name.as_deref())
            .unwrap_or("ZMK Keyboard");
        w.title.set_text(title);

        let mut sub_parts = vec![st.transport.to_uppercase()];
        if st.charger.supported {
            if let Some(mode) = &st.charger.mode {
                sub_parts.push(mode.to_uppercase());
            }
            if st.charger.limit80_capped == Some(true) {
                sub_parts.push("80% CAP".to_string());
            }
        }
        w.subtitle.set_text(&sub_parts.join(" · "));
    }

    apply_half(
        &w.left,
        st.connected && st.left.available,
        st.left.level,
        st.left.charging,
        st.low_battery_threshold,
        st.left
            .power_source
            .as_deref()
            .or(st.charger.power_source.as_deref()),
    );
    apply_half(
        &w.right,
        st.connected && st.right.available,
        st.right.level,
        st.right.charging,
        st.low_battery_threshold,
        st.right.power_source.as_deref(),
    );

    w.charger_box.set_visible(st.connected && st.charger.supported);
    *w.syncing_switches.borrow_mut() = true;
    if st.connected && st.charger.supported {
        w.limit_switch
            .set_active(st.charger.limit80_effective == Some(true));
        if st.charger.limit80_capped == Some(true) {
            w.limit_sub.set_text("Capped at 80% — replug to recharge");
        } else if st.charger.limit80_pending == Some(true) {
            w.limit_sub.set_text("Saving to keyboard flash…");
        } else {
            w.limit_sub.set_text("Stop USB & Qi charging at 80%");
        }
        w.stop_btn.set_visible(st.charger.can_stop);
    }

    w.notif_switch.set_active(st.notifications_enabled);
    *w.syncing_switches.borrow_mut() = false;
    w.notif_sub
        .set_text(&format!("Alert at or below {}%", st.low_battery_threshold));
}

fn spawn_dbus_worker(
    state_tx: mpsc::Sender<KeyboardState>,
    action_rx: mpsc::Receiver<UiAction>,
) {
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };

        rt.block_on(async move {
            let Ok(bus) = Connection::session().await else {
                return;
            };
            let Ok(proxy) = zbus::Proxy::new(&bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await else {
                return;
            };

            if let Ok(raw) = proxy.call::<_, _, String>("GetState", &()).await {
                if let Ok(st) = serde_json::from_str::<KeyboardState>(&raw) {
                    let _ = state_tx.send(st);
                }
            }
            // Trigger an automatic background refresh on open so state is always fresh.
            let proxy_refresh = proxy.clone();
            let tx_refresh = state_tx.clone();
            tokio::spawn(async move {
                if let Ok(raw) = proxy_refresh.call::<_, _, String>("Refresh", &()).await {
                    if let Ok(st) = serde_json::from_str::<KeyboardState>(&raw) {
                        let _ = tx_refresh.send(st);
                    }
                }
            });

            // Subscribe to StateChanged signals
            let bus_sig = bus.clone();
            let tx_sig = state_tx.clone();
            tokio::spawn(async move {
                if let Ok(rule) = MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface(IFACE_NAME)
                    .and_then(|b| b.member("StateChanged"))
                    .map(|b| b.build())
                {
                    if let Ok(mut stream) = MessageStream::for_match_rule(rule, &bus_sig, None).await {
                        while let Some(Ok(msg)) = stream.next().await {
                            if let Ok(raw) = msg.body().deserialize::<String>() {
                                if let Ok(st) = serde_json::from_str::<KeyboardState>(&raw) {
                                    let _ = tx_sig.send(st);
                                }
                            }
                        }
                    }
                }
            });

            // Handle UI actions
            loop {
                while let Ok(act) = action_rx.try_recv() {
                    match act {
                        UiAction::SetLimit(pol) => {
                            if let Ok(raw) =
                                proxy.call::<_, _, String>("SetChargeLimit", &(pol,)).await
                            {
                                if let Ok(st) = serde_json::from_str::<KeyboardState>(&raw) {
                                    let _ = state_tx.send(st);
                                }
                            }
                        }
                        UiAction::StopCharging => {
                            if let Ok(raw) = proxy.call::<_, _, String>("StopCharging", &()).await {
                                if let Ok(st) = serde_json::from_str::<KeyboardState>(&raw) {
                                    let _ = state_tx.send(st);
                                }
                            }
                        }
                        UiAction::SetNotifications(enabled) => {
                            let _ = proxy
                                .call::<_, _, bool>("SetNotifications", &(enabled,))
                                .await;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        });
    });
}

fn main() {
    let app = Application::builder()
        .application_id("dev.b4nn4n4.SplitsUI")
        .build();

    let active_window: Rc<RefCell<Option<ApplicationWindow>>> = Rc::new(RefCell::new(None));
    let active_win_cb = active_window.clone();

    app.connect_activate(move |app| {
        // Toggle behavior: if already open, close on second activation.
        // Release the borrow before close() synchronously runs close-request.
        if let Some(win) = active_win_cb.take() {
            win.close();
            return;
        }

        let provider = CssProvider::new();
        provider.load_from_string(POPOVER_CSS);
        if let Some(display) = gtk4::gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        let win = ApplicationWindow::builder()
            .application(app)
            .title("Splits")
            .decorated(false)
            .resizable(false)
            .build();
        win.add_css_class("splits-window");

        // Full-screen transparent backdrop on layer-shell so clicking anywhere outside the card
        // or pressing Escape immediately dismisses the popover on Hyprland/Wayland.
        let is_layer = gtk4_layer_shell::is_supported();
        if is_layer {
            win.init_layer_shell();
            win.set_layer(Layer::Overlay);
            win.set_anchor(Edge::Top, true);
            win.set_anchor(Edge::Bottom, true);
            win.set_anchor(Edge::Left, true);
            win.set_anchor(Edge::Right, true);
            win.set_keyboard_mode(KeyboardMode::Exclusive);
            win.set_namespace(Some("splits-popover"));
            if let Some(display) = gtk4::gdk::Display::default() {
                if let Some(obj) = display.monitors().item(0) {
                    if let Ok(mon) = obj.downcast::<gtk4::gdk::Monitor>() {
                        let geom = mon.geometry();
                        win.set_default_size(geom.width(), geom.height());
                    }
                }
            }
        }

        let card = GtkBox::new(Orientation::Vertical, 4);
        card.add_css_class("splits-card");
        card.set_size_request(308, -1);
        card.set_halign(Align::End);
        card.set_valign(Align::Start);
        card.set_margin_top(8);
        card.set_margin_end(12);

        // Header
        let header = GtkBox::new(Orientation::Horizontal, 10);
        header.set_valign(Align::Center);
        let icon_img = Image::new();
        icon_img.set_pixel_size(36);
        update_header_icon(&icon_img, &KeyboardState::default());

        let title_col = GtkBox::new(Orientation::Vertical, 1);
        let title = Label::new(Some("ZMK Keyboard"));
        title.set_xalign(0.0);
        title.add_css_class("splits-title");
        let subtitle = Label::new(Some("CONNECTING…"));
        subtitle.set_xalign(0.0);
        subtitle.add_css_class("splits-subtitle");
        title_col.append(&title);
        title_col.append(&subtitle);

        header.append(&icon_img);
        header.append(&title_col);
        card.append(&header);

        // Battery section
        let batt_hdr = Label::new(Some("BATTERY"));
        batt_hdr.set_xalign(0.0);
        batt_hdr.add_css_class("splits-section");
        card.append(&batt_hdr);

        let (left_row, left_w) = make_half_row("Left");
        let (right_row, right_w) = make_half_row("Right");
        card.append(&left_row);
        card.append(&right_row);

        // Hatsu charge limit toggle section
        let charger_box = GtkBox::new(Orientation::Vertical, 4);
        let sep1 = Separator::new(Orientation::Horizontal);
        sep1.add_css_class("splits-sep");
        charger_box.append(&sep1);

        let limit_row = GtkBox::new(Orientation::Horizontal, 8);
        limit_row.set_valign(Align::Center);
        limit_row.set_margin_top(4);
        let limit_col = GtkBox::new(Orientation::Vertical, 1);
        limit_col.set_hexpand(true);
        let limit_title = Label::new(Some("80% Charge Limit"));
        limit_title.set_xalign(0.0);
        limit_title.add_css_class("splits-toggle-title");
        let limit_sub = Label::new(Some("Stop USB & Qi charging at 80%"));
        limit_sub.set_xalign(0.0);
        limit_sub.add_css_class("splits-toggle-sub");
        limit_col.append(&limit_title);
        limit_col.append(&limit_sub);

        let limit_switch = Switch::new();
        limit_switch.set_valign(Align::Center);
        limit_row.append(&limit_col);
        limit_row.append(&limit_switch);
        charger_box.append(&limit_row);

        let stop_btn = Button::with_label("Stop Charging");
        stop_btn.add_css_class("splits-danger");
        stop_btn.set_visible(false);
        charger_box.append(&stop_btn);
        charger_box.set_visible(false);
        card.append(&charger_box);

        // Footer toggles
        let sep2 = Separator::new(Orientation::Horizontal);
        sep2.add_css_class("splits-sep");
        card.append(&sep2);

        let notif_row = GtkBox::new(Orientation::Horizontal, 8);
        notif_row.set_valign(Align::Center);
        let notif_col = GtkBox::new(Orientation::Vertical, 1);
        notif_col.set_hexpand(true);
        let notif_title = Label::new(Some("Low Battery Alerts"));
        notif_title.set_xalign(0.0);
        notif_title.add_css_class("splits-toggle-title");
        let notif_sub = Label::new(Some("Alert at or below 20%"));
        notif_sub.set_xalign(0.0);
        notif_sub.add_css_class("splits-toggle-sub");
        notif_col.append(&notif_title);
        notif_col.append(&notif_sub);

        let notif_switch = Switch::new();
        notif_switch.set_valign(Align::Center);
        notif_row.append(&notif_col);
        notif_row.append(&notif_switch);
        card.append(&notif_row);

        let backdrop = GtkBox::new(Orientation::Vertical, 0);
        backdrop.add_css_class("splits-backdrop");
        backdrop.set_hexpand(true);
        backdrop.set_vexpand(true);
        backdrop.append(&card);

        // Click anywhere outside the card dismisses the popover immediately.
        let click = GestureClick::new();
        let win_click = win.clone();
        let card_ref = card.clone();
        let backdrop_ref = backdrop.clone();
        click.connect_pressed(move |_, _, x, y| {
            let inside = card_ref
                .compute_bounds(&backdrop_ref)
                .is_some_and(|b| b.contains_point(&gtk4::graphene::Point::new(x as f32, y as f32)));
            if !inside {
                win_click.close();
            }
        });
        backdrop.add_controller(click);
        win.set_child(Some(&backdrop));

        let (state_tx, state_rx) = mpsc::channel::<KeyboardState>();
        let (action_tx, action_rx) = mpsc::channel::<UiAction>();
        spawn_dbus_worker(state_tx, action_rx);

        let syncing_switches = Rc::new(RefCell::new(false));
        {
            let tx = action_tx.clone();
            let syncing = syncing_switches.clone();
            limit_switch.connect_state_set(move |_, active| {
                if !*syncing.borrow() {
                    let policy = if active { "on" } else { "off" };
                    let _ = tx.send(UiAction::SetLimit(policy.to_string()));
                }
                glib::Propagation::Proceed
            });
        }
        {
            let tx = action_tx.clone();
            stop_btn.connect_clicked(move |_| {
                let _ = tx.send(UiAction::StopCharging);
            });
        }
        {
            let tx = action_tx.clone();
            let syncing = syncing_switches.clone();
            notif_switch.connect_state_set(move |_, active| {
                if !*syncing.borrow() {
                    let _ = tx.send(UiAction::SetNotifications(active));
                }
                glib::Propagation::Proceed
            });
        }

        // Escape key closes popover
        let key_ctrl = EventControllerKey::new();
        let win_esc = win.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == Key::Escape {
                win_esc.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        win.add_controller(key_ctrl);

        // Close when focus leaves the popover (click outside)
        let had_focus = Rc::new(RefCell::new(false));
        let had_focus_cb = had_focus.clone();
        win.connect_is_active_notify(move |w| {
            if w.is_active() {
                *had_focus_cb.borrow_mut() = true;
            } else if *had_focus_cb.borrow() {
                w.close();
            }
        });

        let widgets = Rc::new(UiWidgets {
            icon_img,
            title,
            subtitle,
            left: left_w,
            right: right_w,
            charger_box,
            limit_switch,
            limit_sub,
            stop_btn,
            notif_switch,
            notif_sub,
            syncing_switches,
        });

        let widgets_poll = widgets.clone();
        let win_weak = win.downgrade();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if win_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            while let Ok(st) = state_rx.try_recv() {
                apply_state(&widgets_poll, &st);
            }
            glib::ControlFlow::Continue
        });

        let active_close = active_win_cb.clone();
        win.connect_close_request(move |_| {
            *active_close.borrow_mut() = None;
            glib::Propagation::Proceed
        });

        *active_win_cb.borrow_mut() = Some(win.clone());
        win.present();
    });

    app.run();
}
