//! Popover presentation and actions independent of GTK.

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
