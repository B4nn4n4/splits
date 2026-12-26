//! D-Bus client shared by the CLI and popover.

use std::time::Duration;

use zbus::{Connection, Proxy};

use crate::{BUS_NAME, IFACE_NAME, OBJ_PATH};

pub const TIMEOUT_WARNING: &str = "Command timed out. The keyboard may still have applied it.";

pub async fn session() -> zbus::Result<Connection> {
    // Saving a charge policy and waiting for overlapping polls can take ~45 s.
    zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(60))
        .build()
        .await
}

pub async fn proxy(bus: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(bus, BUS_NAME, OBJ_PATH, IFACE_NAME).await
}

pub async fn get_state(proxy: &Proxy<'_>) -> zbus::Result<String> {
    // GetState only reads the daemon's cache. Never wait for hardware here.
    tokio::time::timeout(Duration::from_secs(5), proxy.call("GetState", &()))
        .await
        .map_err(|_| zbus::Error::Failure("GetState timed out".into()))?
}

pub async fn refresh(proxy: &Proxy<'_>) -> zbus::Result<String> {
    // Refresh may wait for a running poll before starting its own.
    tokio::time::timeout(Duration::from_secs(40), proxy.call("Refresh", &()))
        .await
        .map_err(|_| zbus::Error::Failure("Refresh timed out".into()))?
}

pub fn timed_out(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::InputOutput(e) => e.kind() == std::io::ErrorKind::TimedOut,
        zbus::Error::MethodError(name, ..) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.NoReply"
                | "org.freedesktop.DBus.Error.Timeout"
                | "org.freedesktop.DBus.Error.TimedOut"
        ),
        _ => false,
    }
}
