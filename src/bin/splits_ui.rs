use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gtk4::gdk::{Key, MemoryFormat, MemoryTexture};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, EventControllerKey,
    GestureClick, Image, Label, Orientation, ProgressBar, Separator, Switch,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use tokio::sync::mpsc;

use splits::client;
use splits::icon::render_rgba_icon;
use splits::popover::{self, Action, HalfView, Target, Update};
use splits::protocol::KeyboardState;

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
.splits-warning {
    margin-top: 6px;
    font-size: 12px;
    color: #fca5a5;
}
"#;

struct HalfRowWidgets {
    bar: ProgressBar,
    pct: Label,
    status: Label,
}

struct ChargerControls {
    limit: Switch,
    stop: Button,
}

struct UiWidgets {
    icon_img: Image,
    title: Label,
    subtitle: Label,
    left: HalfRowWidgets,
    right: HalfRowWidgets,
    charger_box: GtkBox,
    limit_row: GtkBox,
    limit_sub: Label,
    charger_controls: Option<ChargerControls>,
    notif_switch: Switch,
    notif_sub: Label,
    warning: Label,
    syncing_switches: Rc<Cell<bool>>,
    target: Rc<RefCell<Target>>,
    actions: mpsc::UnboundedSender<(Target, Action)>,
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

fn apply_half(widgets: &HalfRowWidgets, row: &HalfView) {
    widgets.bar.set_fraction(row.fraction);
    widgets.pct.set_text(&row.percentage);
    widgets.status.set_text(&row.status);
    for class in ["charging", "charging-qi", "low", "unavailable"] {
        widgets.bar.remove_css_class(class);
        widgets.pct.remove_css_class(class);
        widgets.status.remove_css_class(class);
    }
    if let Some(class) = row.bar_class {
        widgets.bar.add_css_class(class);
    }
    if let Some(class) = row.percentage_class {
        widgets.pct.add_css_class(class);
    }
    if let Some(class) = row.status_class {
        widgets.status.add_css_class(class);
    }
}

fn update_header_icon(img: &Image, st: &KeyboardState) {
    let (w, h, rgba) = render_rgba_icon(st, 36);
    let bytes = glib::Bytes::from_owned(rgba);
    let tex = MemoryTexture::new(w, h, MemoryFormat::R8g8b8a8, &bytes, (w * 4) as usize);
    img.set_paintable(Some(&tex));
}

fn make_charger_controls(
    target: Target,
    actions: mpsc::UnboundedSender<(Target, Action)>,
    syncing: Rc<Cell<bool>>,
) -> ChargerControls {
    // GTK can finish a click, drag or switch animation after a refresh.
    // Each control sends only to the keyboard it was created for.
    let send = move |action| {
        let _ = actions.send((target.clone(), action));
    };
    let limit = Switch::new();
    limit.set_valign(Align::Center);
    let send_limit = send.clone();
    limit.connect_state_set(move |_, active| {
        if !syncing.get() {
            send_limit(Action::SetLimit(active));
        }
        glib::Propagation::Proceed
    });
    let stop = Button::with_label("Stop Charging");
    stop.add_css_class("splits-danger");
    stop.connect_clicked(move |_| send(Action::StopCharging));
    ChargerControls { limit, stop }
}

fn apply_state(w: &mut UiWidgets, update: &Update) {
    let target = update.target();
    w.syncing_switches.set(true);
    if *w.target.borrow() != target {
        if let Some(controls) = w.charger_controls.take() {
            w.limit_row.remove(&controls.limit);
            w.charger_box.remove(&controls.stop);
        }
        *w.target.borrow_mut() = target.clone();
    }
    let st = update.state.as_ref();
    w.warning
        .set_text(update.warning.as_deref().unwrap_or_default());
    w.warning.set_visible(update.warning.is_some());
    update_header_icon(&w.icon_img, st.unwrap_or(&KeyboardState::default()));
    let view = popover::view(st);
    w.title.set_text(view.title);
    w.subtitle.set_text(&view.subtitle);
    apply_half(&w.left, &view.left);
    apply_half(&w.right, &view.right);

    w.charger_box.set_visible(view.charger.is_some());
    if let Some(charger) = view.charger {
        let controls = w.charger_controls.get_or_insert_with(|| {
            let controls =
                make_charger_controls(target, w.actions.clone(), w.syncing_switches.clone());
            w.limit_row.append(&controls.limit);
            w.charger_box.append(&controls.stop);
            controls
        });
        controls.limit.set_active(charger.limit_active);
        w.limit_sub.set_text(charger.limit_subtitle);
        controls.stop.set_visible(charger.can_stop);
    }
    w.notif_switch.set_sensitive(view.notifications_sensitive);
    w.notif_switch.set_active(view.notifications);
    w.syncing_switches.set(false);
    w.notif_sub.set_text(&view.notification_subtitle);
}

fn spawn_dbus_worker(
    state_tx: mpsc::UnboundedSender<Update>,
    action_rx: mpsc::UnboundedReceiver<(Target, Action)>,
) {
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };

        rt.block_on(async move {
            if let Ok(bus) = client::session().await {
                let _ = popover::run_worker(&bus, state_tx, action_rx).await;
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

        limit_row.append(&limit_col);
        charger_box.append(&limit_row);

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
        notif_switch.set_sensitive(false);
        notif_switch.set_valign(Align::Center);
        notif_row.append(&notif_col);
        notif_row.append(&notif_switch);
        card.append(&notif_row);

        let warning = Label::new(None);
        warning.add_css_class("splits-warning");
        warning.set_xalign(0.0);
        warning.set_wrap(true);
        warning.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        warning.set_max_width_chars(38);
        warning.set_visible(false);
        card.append(&warning);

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

        let (state_tx, mut state_rx) = mpsc::unbounded_channel();
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        spawn_dbus_worker(state_tx, action_rx);
        let target = Rc::new(RefCell::new(Target::default()));
        let syncing_switches = Rc::new(Cell::new(false));
        {
            let shown = target.clone();
            let actions = action_tx.clone();
            let syncing = syncing_switches.clone();
            notif_switch.connect_state_set(move |_, active| {
                if !syncing.get() {
                    let _ =
                        actions.send((shown.borrow().clone(), Action::SetNotifications(active)));
                }
                glib::Propagation::Proceed
            });
        }

        // Escape key closes popover
        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        // Replacing a focused control can move focus to the new keyboard's
        // switch. A held key must not activate it through auto-repeat.
        let held = Rc::new(RefCell::new(HashSet::new()));
        let pressed = held.clone();
        let win_esc = win.clone();
        key_ctrl.connect_key_pressed(move |_, key, code, _| {
            if key == Key::Escape {
                win_esc.close();
                return glib::Propagation::Stop;
            }
            if matches!(
                key,
                Key::space | Key::KP_Space | Key::Return | Key::KP_Enter | Key::ISO_Enter
            ) && !pressed.borrow_mut().insert(code)
            {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        key_ctrl.connect_key_released(move |_, _, code, _| {
            held.borrow_mut().remove(&code);
        });
        win.add_controller(key_ctrl);

        // Close when focus leaves the popover (click outside)
        let had_focus = Rc::new(Cell::new(false));
        let had_focus_cb = had_focus.clone();
        win.connect_is_active_notify(move |w| {
            if w.is_active() {
                had_focus_cb.set(true);
            } else if had_focus_cb.get() {
                w.close();
            }
        });

        let mut widgets = UiWidgets {
            icon_img,
            title,
            subtitle,
            left: left_w,
            right: right_w,
            charger_box,
            limit_row,
            limit_sub,
            charger_controls: None,
            notif_switch,
            notif_sub,
            warning,
            syncing_switches,
            target,
            actions: action_tx,
        };

        let win_weak = win.downgrade();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if win_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            while let Ok(st) = state_rx.try_recv() {
                apply_state(&mut widgets, &st);
            }
            if state_rx.is_closed() {
                apply_state(&mut widgets, &Update::default());
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });

        let active_close = active_win_cb.clone();
        win.connect_close_request(move |_| {
            // Closing a focused window also emits is-active=false. Do not
            // ask GTK to remove the same window a second time.
            had_focus.set(false);
            *active_close.borrow_mut() = None;
            glib::Propagation::Proceed
        });

        *active_win_cb.borrow_mut() = Some(win.clone());
        win.present();
    });

    app.run();
}
