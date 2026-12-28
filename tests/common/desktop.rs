//! Session services for daemon tests. Only ever registered on the private bus.
use std::collections::HashMap;
use std::time::Duration;

use crate::common::PrivateBus;
use tokio::sync::mpsc;
use tokio::time::timeout;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, interface};

pub struct Notification {
    pub summary: String,
    pub body: String,
    pub urgency: u8,
}

struct Notifications {
    tx: mpsc::UnboundedSender<Notification>,
    hang: bool,
}

#[interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        _app: &str,
        _replaces: u32,
        _icon: &str,
        summary: String,
        body: String,
        _actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _expire: i32,
    ) -> u32 {
        self.tx
            .send(Notification {
                summary,
                body,
                urgency: u8::try_from(&hints["urgency"]).unwrap(),
            })
            .unwrap();
        if self.hang {
            std::future::pending().await
        } else {
            1
        }
    }
}

pub struct Service<T> {
    pub connection: Connection,
    pub calls: mpsc::UnboundedReceiver<T>,
}

impl<T> Service<T> {
    pub async fn next(&mut self) -> T {
        timeout(Duration::from_secs(2), self.calls.recv())
            .await
            .expect("desktop service received no call")
            .unwrap()
    }
}

pub async fn notifications(bus: &PrivateBus, hang: bool) -> Service<Notification> {
    let connection = bus.connect().await;
    let (tx, calls) = mpsc::unbounded_channel();
    connection
        .object_server()
        .at("/org/freedesktop/Notifications", Notifications { tx, hang })
        .await
        .unwrap();
    connection
        .request_name("org.freedesktop.Notifications")
        .await
        .unwrap();
    Service { connection, calls }
}

struct Watcher {
    tx: mpsc::UnboundedSender<String>,
    hang: bool,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(&self, service: String) {
        self.tx.send(service).unwrap();
        if self.hang {
            std::future::pending().await
        }
    }
}

pub async fn watcher(bus: &PrivateBus, hang: bool) -> Service<String> {
    let connection = bus.connect().await;
    let (tx, calls) = mpsc::unbounded_channel();
    connection
        .object_server()
        .at("/StatusNotifierWatcher", Watcher { tx, hang })
        .await
        .unwrap();
    connection
        .request_name("org.kde.StatusNotifierWatcher")
        .await
        .unwrap();
    Service { connection, calls }
}
