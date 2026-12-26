//! D-Bus client shared by the CLI and popover.

use std::time::Duration;

use zbus::{Connection, Proxy};

use crate::{BUS_NAME, IFACE_NAME, OBJ_PATH};

pub async fn session() -> zbus::Result<Connection> {
    // Saving a charge policy and refreshing a slow keyboard can take ~20 s.
    zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(30))
        .build()
        .await
}

pub async fn proxy(bus: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await
}

pub async fn get_state(proxy: &Proxy<'_>) -> zbus::Result<String> {
    // GetState only reads the daemon's cache. Never wait for hardware here.
    tokio::time::timeout(Duration::from_secs(2), proxy.call("GetState", &()))
        .await
        .map_err(|_| zbus::Error::Failure("GetState timed out".into()))?
}
