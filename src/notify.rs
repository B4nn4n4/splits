use std::collections::HashSet;

use crate::protocol::KeyboardState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub urgency: &'static str,
    pub summary: String,
    pub body: String,
}

pub struct NotificationTracker {
    low_threshold: u8,
    reset_margin: u8,
    low_notified: HashSet<&'static str>,
    locked_notified: bool,
}

impl NotificationTracker {
    pub fn new(low_threshold: u8, reset_margin: u8) -> Self {
        Self {
            low_threshold,
            reset_margin,
            low_notified: HashSet::new(),
            locked_notified: false,
        }
    }

    pub fn evaluate(&mut self, state: &KeyboardState) -> Vec<Alert> {
        if !state.notifications_enabled || !state.connected {
            if !state.connected {
                self.locked_notified = false;
            }
            return Vec::new();
        }

        let mut alerts = Vec::new();
        let title = state
            .model
            .as_deref()
            .or(state.name.as_deref())
            .unwrap_or("ZMK Keyboard");

        for (label, half) in [("Left", &state.left), ("Right", &state.right)] {
            if !half.available {
                continue;
            }
            let Some(level) = half.level else {
                continue;
            };
            if half.charging == Some(true)
                || level > self.low_threshold.saturating_add(self.reset_margin)
            {
                self.low_notified.remove(label);
            } else if level <= self.low_threshold && !self.low_notified.contains(label) {
                self.low_notified.insert(label);
                alerts.push(Alert {
                    urgency: if level <= 10 { "critical" } else { "normal" },
                    summary: format!("{title}: {label} battery low ({level}%)"),
                    body: format!(
                        "Plug in or place the {} half on a charger.",
                        label.to_lowercase()
                    ),
                });
            }
        }

        if state.charger.is_locked {
            if !self.locked_notified {
                self.locked_notified = true;
                let reason = state.charger.reason.as_deref().unwrap_or("unknown");
                alerts.push(Alert {
                    urgency: "critical",
                    summary: format!("{title}: charger locked ({reason})"),
                    body: "Disconnect power and inspect the keyboard charger state.".to_string(),
                });
            }
        } else {
            self.locked_notified = false;
        }

        alerts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{HalfBattery, HatsuChargerState};

    #[test]
    fn debounces_low_battery_and_charger_lock() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = KeyboardState {
            connected: true,
            name: Some("Hatsu Left".to_string()),
            model: Some("Hatsu".to_string()),
            transport: "ble".to_string(),
            left: HalfBattery {
                available: true,
                level: Some(18),
                charging: Some(false),
                power_source: None,
                source: Some("ble".to_string()),
            },
            charger: HatsuChargerState {
                supported: true,
                mode: Some("armed".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.refresh_derived();

        let a1 = tracker.evaluate(&state);
        assert_eq!(a1.len(), 1);
        assert!(a1[0].summary.contains("Left battery low (18%)"));

        // No duplicate spam at same level
        assert!(tracker.evaluate(&state).is_empty());

        // Charger lock emits critical once
        state.charger.mode = Some("locked".to_string());
        state.charger.reason = Some("fault".to_string());
        state.refresh_derived();
        let a2 = tracker.evaluate(&state);
        assert_eq!(a2.len(), 1);
        assert_eq!(a2[0].urgency, "critical");
        assert!(a2[0].summary.contains("charger locked"));
    }
}
