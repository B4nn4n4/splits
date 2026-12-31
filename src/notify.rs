use std::collections::{HashMap, HashSet};

use crate::protocol::KeyboardState;

/// A keyboard from `identify` and its "Left", "Right" or "charger".
type Subject = (usize, &'static str);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Urgency {
    Normal,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    subject: Subject,
    /// The poll that raised it, which tells it from the same alert raised again.
    poll: u64,
    pub urgency: Urgency,
    pub summary: String,
    pub body: String,
}

/// What happened to one subject, with the poll of each event so that two histories
/// of the same subject can be joined in the order things happened.
#[derive(Default)]
struct History {
    /// The alerts raised since the last recovery, except undelivered ones. Joined
    /// histories may both have raised the same urgency.
    sent: HashSet<(Urgency, u64)>,
    recovered: u64,
    /// The last battery reading, with its level if the half was charging.
    charging: (u64, Option<u8>),
}

impl History {
    fn recover(&mut self, poll: u64) {
        self.sent.clear();
        self.recovered = poll;
    }

    // Keep the normal alert recorded while a critical one is in flight.
    // Once critical, suppress both urgencies until the subject recovers.
    fn record(&mut self, urgency: Urgency, poll: u64) -> bool {
        if self
            .sent
            .iter()
            .any(|&(sent, _)| sent == Urgency::Critical || sent == urgency)
        {
            return false;
        }
        self.sent.insert((urgency, poll))
    }

    fn join(&mut self, other: History) {
        self.sent.extend(other.sent);
        self.recovered = self.recovered.max(other.recovered);
        self.sent.retain(|&(_, poll)| poll > self.recovered);
        self.charging = self.charging.max(other.charging);
    }
}

pub struct NotificationTracker {
    low_threshold: u8,
    reset_margin: u8,
    /// The Bluetooth address of each keyboard, once it is known.
    addresses: Vec<Option<String>>,
    /// The keyboard last seen with each title.
    last_seen: HashMap<String, usize>,
    /// Keyboards that turned out to be another one, for alerts still in flight.
    joined: HashMap<usize, usize>,
    history: HashMap<Subject, History>,
    /// Counts the evaluated states.
    poll: u64,
}

impl NotificationTracker {
    pub fn new(low_threshold: u8, reset_margin: u8) -> Self {
        Self {
            low_threshold,
            reset_margin,
            addresses: Vec::new(),
            last_seen: HashMap::new(),
            joined: HashMap::new(),
            history: HashMap::new(),
            poll: 0,
        }
    }

    /// Which keyboard this is. Only Bluetooth can tell two of the same model apart:
    /// ZMK keyboards may have no USB serial number, and the port changes with the
    /// cable. Without an address this continues with the one last seen by that title.
    fn identify(&mut self, title: &str, address: Option<&str>) -> usize {
        let last = self.last_seen.get(title).copied();
        let known = match address {
            Some(_) => {
                let known = self
                    .addresses
                    .iter()
                    .position(|known| known.as_deref() == address);
                let usb_only = last.filter(|&id| self.addresses[id].is_none());
                if let (Some(id), Some(usb_only)) = (known, usb_only) {
                    // Its title changed, so USB alone could not tell it was this one.
                    self.join(usb_only, id);
                }
                // Its first time on Bluetooth. Keep what it did on USB.
                known.or(usb_only)
            }
            None => last,
        };
        let id = known.unwrap_or_else(|| {
            self.addresses.push(None);
            self.addresses.len() - 1
        });
        if let Some(address) = address {
            self.addresses[id] = Some(address.to_string());
        }
        self.last_seen.insert(title.to_string(), id);
        id
    }

    fn join(&mut self, from: usize, into: usize) {
        for label in ["Left", "Right", "charger"] {
            if let Some(history) = self.history.remove(&(from, label)) {
                self.history.entry((into, label)).or_default().join(history);
            }
        }
        self.joined.insert(from, into);
    }

    pub fn evaluate(&mut self, state: &KeyboardState) -> Vec<Alert> {
        if !state.connected {
            return Vec::new();
        }

        self.poll += 1;
        let poll = self.poll;
        let mut alerts = Vec::new();
        let title = state
            .model
            .as_deref()
            .or(state.name.as_deref())
            .unwrap_or("ZMK Keyboard");
        let keyboard = self.identify(title, state.ble_address.as_deref());

        for (label, half) in [("Left", &state.left), ("Right", &state.right)] {
            if !half.available {
                continue;
            }
            let Some(level) = half.level else {
                continue;
            };
            let subject = (keyboard, label);
            let history = self.history.entry(subject).or_default();
            // A missed read says nothing about charging, but a falling level does.
            let charging = half
                .charging
                .unwrap_or_else(|| history.charging.1.is_some_and(|l| level >= l));
            history.charging = (poll, charging.then_some(level));
            if charging || level > self.low_threshold.saturating_add(self.reset_margin) {
                history.recover(poll);
            } else if state.notifications_enabled && level <= self.low_threshold {
                let urgency = if level <= 10 {
                    Urgency::Critical
                } else {
                    Urgency::Normal
                };
                if !history.record(urgency, poll) {
                    continue;
                }
                alerts.push(Alert {
                    subject,
                    poll,
                    urgency,
                    summary: format!("{title}: {label} battery low ({level}%)"),
                    body: format!(
                        "Plug in or place the {} half on a charger.",
                        label.to_lowercase()
                    ),
                });
            }
        }

        let subject = (keyboard, "charger");
        let history = self.history.entry(subject).or_default();
        if state.charger.is_locked {
            if state.notifications_enabled && history.record(Urgency::Critical, poll) {
                let reason = state.charger.reason.as_deref().unwrap_or("unknown");
                alerts.push(Alert {
                    subject,
                    poll,
                    urgency: Urgency::Critical,
                    summary: format!("{title}: charger locked ({reason})"),
                    body: "Disconnect power and inspect the keyboard charger state.".to_string(),
                });
            }
        } else if state.charger.supported {
            // A missed control read gives us no evidence that the lock cleared.
            history.recover(poll);
        }

        alerts
    }

    /// Raise this alert again on the next poll if it still applies and no other one
    /// covers it.
    pub fn undelivered(&mut self, alert: &Alert) {
        let (keyboard, label) = alert.subject;
        let keyboard = self.joined.get(&keyboard).copied().unwrap_or(keyboard);
        if let Some(history) = self.history.get_mut(&(keyboard, label)) {
            history.sent.remove(&(alert.urgency, alert.poll));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{HalfBattery, HatsuChargerState};

    fn low_and_locked() -> KeyboardState {
        let mut state = KeyboardState {
            connected: true,
            left: HalfBattery {
                available: true,
                level: Some(20),
                charging: Some(false),
                ..Default::default()
            },
            charger: HatsuChargerState {
                supported: true,
                mode: Some("locked".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.refresh_derived();
        state
    }

    /// What the user sees, which stays the same when an alert is raised again.
    fn shown(alerts: &[Alert]) -> Vec<(Urgency, &str, &str)> {
        alerts
            .iter()
            .map(|alert| (alert.urgency, alert.summary.as_str(), alert.body.as_str()))
            .collect()
    }

    fn low_battery() -> KeyboardState {
        KeyboardState {
            charger: HatsuChargerState::default(),
            ..low_and_locked()
        }
    }

    #[test]
    fn low_battery_escalates_once_per_half() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_battery();
        state.right = state.left.clone();
        let normal = tracker.evaluate(&state);
        assert_eq!(normal.len(), 2);
        assert!(normal.iter().all(|alert| alert.urgency == Urgency::Normal));
        state.left.level = Some(11);
        assert!(tracker.evaluate(&state).is_empty());

        state.left.level = Some(10);
        let critical = tracker.evaluate(&state);
        assert_eq!(critical.len(), 1);
        assert_eq!(critical[0].urgency, Urgency::Critical);
        assert!(critical[0].summary.contains("Left battery low (10%)"));
        for level in [9, 11, 10] {
            state.left.level = Some(level);
            assert!(tracker.evaluate(&state).is_empty());
        }
        state.right.level = Some(8);
        let critical = tracker.evaluate(&state);
        assert_eq!(critical.len(), 1);
        assert_eq!(critical[0].urgency, Urgency::Critical);
        assert!(critical[0].summary.contains("Right battery low (8%)"));
        assert!(tracker.evaluate(&state).is_empty());
    }

    #[test]
    fn a_first_read_at_ten_percent_alerts_only_as_critical() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_battery();
        state.left.level = Some(10);
        let alerts = tracker.evaluate(&state);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].urgency, Urgency::Critical);
        for level in [10, 9, 15, 10] {
            state.left.level = Some(level);
            assert!(tracker.evaluate(&state).is_empty());
        }
    }

    #[test]
    fn an_undelivered_escalation_retries_only_the_critical_alert() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_battery();
        assert_eq!(tracker.evaluate(&state)[0].urgency, Urgency::Normal);
        state.left.level = Some(10);
        let alerts = tracker.evaluate(&state);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].urgency, Urgency::Critical);
        tracker.undelivered(&alerts[0]);
        state.left.level = Some(11);
        assert!(tracker.evaluate(&state).is_empty());
        state.left.level = Some(10);
        assert_eq!(shown(&tracker.evaluate(&state)), shown(&alerts));
        assert!(tracker.evaluate(&state).is_empty());
    }

    #[test]
    fn a_late_normal_delivery_failure_does_not_rearm_a_critical_alert() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_battery();
        let normal = tracker.evaluate(&state);
        state.left.level = Some(10);
        assert_eq!(tracker.evaluate(&state).len(), 1);
        tracker.undelivered(&normal[0]);
        assert!(tracker.evaluate(&state).is_empty());
    }

    #[test]
    fn recovery_while_muted_rearms_alerts_without_consuming_them() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_and_locked();
        let first = tracker.evaluate(&state);
        assert_eq!(first.len(), 2);

        state.notifications_enabled = false;
        state.left.level = Some(26);
        state.charger.mode = Some("armed".into());
        state.refresh_derived();
        assert!(tracker.evaluate(&state).is_empty());

        state = low_and_locked();
        state.notifications_enabled = false;
        assert!(tracker.evaluate(&state).is_empty());
        state.notifications_enabled = true;
        assert_eq!(shown(&tracker.evaluate(&state)), shown(&first));
        assert!(tracker.evaluate(&state).is_empty());
    }

    #[test]
    fn charging_while_muted_rearms_only_the_charging_half() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_and_locked();
        state.right = state.left.clone();
        state.right.level = Some(10);
        let alerts = tracker.evaluate(&state);
        assert_eq!(alerts.len(), 3);

        state.notifications_enabled = false;
        state.left.level = Some(25);
        state.right.charging = Some(true);
        assert!(tracker.evaluate(&state).is_empty());
        state.notifications_enabled = true;
        state.left.level = Some(20);
        state.right.charging = Some(false);
        let alerts = tracker.evaluate(&state);
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].summary.contains("Right battery low (10%)"));
        assert_eq!(alerts[0].urgency, Urgency::Critical);
    }

    #[test]
    fn a_missed_control_read_does_not_repeat_a_lock_warning() {
        let mut tracker = NotificationTracker::new(20, 5);
        let state = low_and_locked();
        assert_eq!(tracker.evaluate(&state).len(), 2);
        let mut missed = state.clone();
        missed.charger = HatsuChargerState::default();
        for _ in 0..3 {
            assert!(tracker.evaluate(&missed).is_empty());
            assert!(tracker.evaluate(&state).is_empty());
        }

        let mut unlocked = state.clone();
        unlocked.charger.mode = Some("armed".into());
        unlocked.refresh_derived();
        assert!(tracker.evaluate(&unlocked).is_empty());
        let alerts = tracker.evaluate(&state);
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].summary.contains("charger locked"));
    }

    #[test]
    fn missing_levels_and_sleep_do_not_rearm_alerts() {
        let mut tracker = NotificationTracker::new(20, 5);
        let state = low_and_locked();
        assert_eq!(tracker.evaluate(&state).len(), 2);
        let mut missed = state.clone();
        missed.left.level = None;
        assert!(tracker.evaluate(&missed).is_empty());
        missed.left.available = false;
        missed.left.level = Some(90);
        assert!(tracker.evaluate(&missed).is_empty());
        assert!(tracker.evaluate(&state).is_empty());

        assert!(tracker.evaluate(&KeyboardState::default()).is_empty());
        for _ in 0..3 {
            assert!(tracker.evaluate(&state).is_empty());
        }
    }

    fn hatsu(address: Option<&str>) -> KeyboardState {
        KeyboardState {
            model: Some("Hatsu".into()),
            ble_address: address.map(Into::into),
            ..low_and_locked()
        }
    }

    #[test]
    fn each_keyboard_gets_its_own_alerts() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut zen = low_and_locked();
        zen.model = Some("Corneish Zen".into());
        let first = hatsu(Some("AA:BB:CC:DD:EE:01"));
        let second = hatsu(Some("AA:BB:CC:DD:EE:02"));
        for (state, title) in [
            (&zen, "Corneish Zen"),
            (&first, "Hatsu"),
            (&second, "Hatsu"),
        ] {
            let alerts = tracker.evaluate(state);
            assert_eq!(alerts.len(), 2);
            assert_eq!(
                alerts[0].summary,
                format!("{title}: Left battery low (20%)")
            );
            assert_eq!(
                alerts[1].summary,
                format!("{title}: charger locked (unknown)")
            );
        }
        for state in [&zen, &first, &second] {
            assert!(tracker.evaluate(state).is_empty());
        }
    }

    #[test]
    fn identical_models_recover_and_charge_independently() {
        let mut tracker = NotificationTracker::new(20, 5);
        let first = hatsu(Some("AA:BB:CC:DD:EE:01"));
        let second = hatsu(Some("AA:BB:CC:DD:EE:02"));
        assert_eq!(tracker.evaluate(&first).len(), 2);
        assert_eq!(tracker.evaluate(&second).len(), 2);

        let mut recovered = first.clone();
        recovered.left.level = Some(90);
        recovered.charger.mode = Some("armed".into());
        recovered.refresh_derived();
        assert!(tracker.evaluate(&recovered).is_empty());
        assert!(tracker.evaluate(&second).is_empty());
        assert_eq!(tracker.evaluate(&first).len(), 2);
        assert!(tracker.evaluate(&second).is_empty());

        // A missed charging status must not be filled in from the other keyboard.
        let mut charging = first;
        charging.left.charging = Some(true);
        charging.left.level = Some(5);
        assert!(tracker.evaluate(&charging).is_empty());
        let mut missed = second;
        missed.left.charging = None;
        missed.left.level = Some(9);
        assert_eq!(tracker.evaluate(&missed).len(), 1);
    }

    #[test]
    fn a_keyboard_keeps_its_history_when_bluetooth_comes_and_goes() {
        let mut tracker = NotificationTracker::new(20, 5);
        let usb = hatsu(None);
        let ble = hatsu(Some("AA:BB:CC:DD:EE:01"));
        let alerts = tracker.evaluate(&usb);
        assert_eq!(alerts.len(), 2);
        for state in [&ble, &usb, &ble] {
            assert!(tracker.evaluate(state).is_empty());
        }
        // The answer to the first alerts may arrive after the address is known.
        tracker.undelivered(&alerts[0]);
        assert_eq!(shown(&tracker.evaluate(&ble)), shown(&alerts[..1]));

        // Recovery over Bluetooth also counts for the next alert over USB.
        let mut charged = ble.clone();
        charged.left.level = Some(90);
        assert!(tracker.evaluate(&charged).is_empty());
        assert_eq!(shown(&tracker.evaluate(&usb)), shown(&alerts[..1]));
        assert!(tracker.evaluate(&ble).is_empty());
    }

    const ADDRESS: Option<&str> = Some("AA:BB:CC:DD:EE:01");

    /// A Hatsu whose Bluetooth name does not tell its model yet.
    fn unnamed(address: Option<&str>, level: u8) -> KeyboardState {
        let mut state = low_battery();
        state.name = Some("ZMK Keyboard".into());
        state.ble_address = address.map(Into::into);
        state.left.level = Some(level);
        state
    }

    fn hatsu_battery(address: Option<&str>, level: u8) -> KeyboardState {
        KeyboardState {
            model: Some("Hatsu".into()),
            ..unnamed(address, level)
        }
    }

    #[test]
    fn a_usb_warning_under_a_new_title_is_not_repeated_over_bluetooth() {
        let mut tracker = NotificationTracker::new(20, 5);
        assert!(tracker.evaluate(&unnamed(ADDRESS, 80)).is_empty());
        let alerts = tracker.evaluate(&hatsu_battery(None, 17));
        assert_eq!(alerts.len(), 1);
        let both = hatsu_battery(ADDRESS, 17);
        assert!(tracker.evaluate(&both).is_empty());
        // The answer to the USB alert may arrive after the histories are joined.
        tracker.undelivered(&alerts[0]);
        assert_eq!(tracker.evaluate(&both).len(), 1);
        for state in [hatsu_battery(None, 17), unnamed(ADDRESS, 17), both] {
            assert!(tracker.evaluate(&state).is_empty());
        }
    }

    #[test]
    fn a_late_usb_delivery_failure_keeps_the_delivered_bluetooth_warning() {
        let mut tracker = NotificationTracker::new(20, 5);
        let delivered = tracker.evaluate(&unnamed(ADDRESS, 17));
        assert_eq!(delivered.len(), 1);
        let usb = tracker.evaluate(&hatsu_battery(None, 17));
        assert_eq!(usb.len(), 1);
        let both = hatsu_battery(ADDRESS, 17);
        assert!(tracker.evaluate(&both).is_empty());
        tracker.undelivered(&usb[0]);
        assert!(tracker.evaluate(&both).is_empty());

        // Once no warning is left that arrived, the next poll raises it again.
        tracker.undelivered(&delivered[0]);
        assert_eq!(tracker.evaluate(&both).len(), 1);
    }

    #[test]
    fn a_late_delivery_failure_from_before_a_recovery_keeps_the_new_warning() {
        let mut tracker = NotificationTracker::new(20, 5);
        let low = hatsu_battery(ADDRESS, 17);
        let old = tracker.evaluate(&low);
        assert_eq!(old.len(), 1);
        assert!(tracker.evaluate(&hatsu_battery(ADDRESS, 80)).is_empty());
        assert_eq!(tracker.evaluate(&low).len(), 1);
        tracker.undelivered(&old[0]);
        assert!(tracker.evaluate(&low).is_empty());
    }

    #[test]
    fn a_usb_recovery_under_a_new_title_rearms_the_bluetooth_warning() {
        let mut tracker = NotificationTracker::new(20, 5);
        assert_eq!(tracker.evaluate(&unnamed(ADDRESS, 17)).len(), 1);
        assert!(tracker.evaluate(&hatsu_battery(None, 80)).is_empty());
        let low = hatsu_battery(ADDRESS, 17);
        assert_eq!(tracker.evaluate(&low).len(), 1);
        assert!(tracker.evaluate(&low).is_empty());
    }

    #[test]
    fn an_older_usb_history_does_not_undo_what_bluetooth_saw_later() {
        let mut tracker = NotificationTracker::new(20, 5);
        assert_eq!(tracker.evaluate(&hatsu_battery(None, 17)).len(), 1);
        assert!(tracker.evaluate(&unnamed(ADDRESS, 80)).is_empty());
        assert_eq!(tracker.evaluate(&hatsu_battery(ADDRESS, 17)).len(), 1);

        let mut tracker = NotificationTracker::new(20, 5);
        assert!(tracker.evaluate(&hatsu_battery(None, 80)).is_empty());
        assert_eq!(tracker.evaluate(&unnamed(ADDRESS, 17)).len(), 1);
        assert!(tracker.evaluate(&hatsu_battery(ADDRESS, 17)).is_empty());
    }

    #[test]
    fn usb_under_a_new_title_rearms_only_what_it_saw_recover() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut before = low_and_locked();
        before.right = before.left.clone();
        before.ble_address = ADDRESS.map(Into::into);
        assert_eq!(tracker.evaluate(&before).len(), 3);

        // USB does not report the charger, and 23% is not a recovery.
        let mut usb = hatsu_battery(None, 80);
        usb.right = usb.left.clone();
        usb.right.level = Some(23);
        assert!(tracker.evaluate(&usb).is_empty());

        let mut both = hatsu(ADDRESS);
        both.right = both.left.clone();
        let alerts = tracker.evaluate(&both);
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].summary.contains("Left battery low"));
    }

    #[test]
    fn a_missed_charging_status_continues_from_the_latest_reading_of_either_title() {
        for (over_bluetooth, over_usb, alerts) in [(true, false, 1), (false, true, 0)] {
            let mut tracker = NotificationTracker::new(20, 5);
            let mut bluetooth = unnamed(ADDRESS, 12);
            bluetooth.left.charging = Some(over_bluetooth);
            let mut usb = hatsu_battery(None, 13);
            usb.left.charging = Some(over_usb);
            for mut state in [bluetooth, usb] {
                state.notifications_enabled = false;
                assert!(tracker.evaluate(&state).is_empty());
            }
            let mut missed = hatsu_battery(ADDRESS, 14);
            missed.left.charging = None;
            assert_eq!(tracker.evaluate(&missed).len(), alerts);
        }
    }

    #[test]
    fn usb_continues_the_history_of_the_identical_model_seen_last() {
        let mut tracker = NotificationTracker::new(20, 5);
        let first = hatsu(Some("AA:BB:CC:DD:EE:01"));
        let second = hatsu(Some("AA:BB:CC:DD:EE:02"));
        assert_eq!(tracker.evaluate(&first).len(), 2);
        assert_eq!(tracker.evaluate(&second).len(), 2);
        assert!(tracker.evaluate(&first).is_empty());

        let mut charged = hatsu(None);
        charged.left.level = Some(90);
        assert!(tracker.evaluate(&charged).is_empty());
        assert!(tracker.evaluate(&second).is_empty());
        assert_eq!(tracker.evaluate(&first).len(), 1);
    }

    #[test]
    fn a_missed_charging_status_counts_as_charging_until_the_level_drops() {
        let mut tracker = NotificationTracker::new(20, 5);
        let mut state = low_and_locked();
        state.charger = HatsuChargerState::default();
        for charging in [Some(true), None, Some(true), None] {
            state.left.charging = charging;
            assert!(tracker.evaluate(&state).is_empty(), "{charging:?}");
        }
        state.left.level = Some(19);
        assert_eq!(tracker.evaluate(&state).len(), 1);
        assert!(tracker.evaluate(&state).is_empty());

        // Charged from 5% while the computer slept, then used without a status.
        state.left.charging = Some(true);
        state.left.level = Some(5);
        assert!(tracker.evaluate(&state).is_empty());
        state.left.charging = None;
        for level in [72, 71, 21] {
            state.left.level = Some(level);
            assert!(tracker.evaluate(&state).is_empty(), "{level}");
        }
        state.left.level = Some(20);
        assert_eq!(tracker.evaluate(&state).len(), 1);
    }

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
        assert_eq!(a2[0].urgency, Urgency::Critical);
        assert!(a2[0].summary.contains("charger locked"));
    }
}
