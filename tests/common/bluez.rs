//! A fake BlueZ that serves the objects `splits` reads.
//!
//! Like BlueZ 5.87 (`chrc_read_cb` and `desc_read_cb` in `src/gatt-client.c`),
//! every successful `ReadValue` first emits `PropertiesChanged` for `Value`.

use super::*;
use std::collections::{HashMap, VecDeque};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;
use zbus::{fdo, interface};

/// How a fake attribute answers a read or a write.
#[derive(Debug, Clone)]
pub enum Reply {
    /// Reads return this value. Writes succeed.
    Value(Vec<u8>),
    /// Fail with `org.freedesktop.DBus.Error.Failed` and this text.
    Error(&'static str),
    /// Never answer, like a keyboard that stopped responding.
    Hang,
}

/// The test's handle on one characteristic or descriptor.
pub struct Attribute {
    pub path: String,
    uuid: String,
    read: Mutex<Reply>,
    next_reads: Mutex<VecDeque<Reply>>,
    read_delay: Mutex<Duration>,
    write: Mutex<Reply>,
    reads: AtomicUsize,
    writes: Mutex<Vec<Vec<u8>>>,
}

impl Attribute {
    pub fn set_read(&self, reply: Reply) {
        *self.read.lock().unwrap() = reply;
    }

    /// Script consecutive ReadValue replies. The last one remains in effect.
    pub fn queue_reads(&self, replies: impl IntoIterator<Item = Reply>) {
        self.next_reads.lock().unwrap().extend(replies);
    }

    /// Simulate peripheral latency on ReadValue without delaying discovery.
    pub fn set_read_delay(&self, delay: Duration) {
        *self.read_delay.lock().unwrap() = delay;
    }

    pub fn set_write(&self, reply: Reply) {
        *self.write.lock().unwrap() = reply;
    }

    /// Number of `ReadValue` calls received so far.
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// Payloads received through `WriteValue`, oldest first.
    pub fn writes(&self) -> Vec<Vec<u8>> {
        self.writes.lock().unwrap().clone()
    }

    fn value(&self) -> Vec<u8> {
        match &*self.read.lock().unwrap() {
            Reply::Value(value) => value.clone(),
            _ => Vec::new(),
        }
    }

    async fn answer_read(&self) -> fdo::Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(reply) = self.next_reads.lock().unwrap().pop_front() {
            self.set_read(reply);
        }
        let reply = self.read.lock().unwrap().clone();
        let delay = *self.read_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        answer(reply).await
    }

    async fn answer_write(&self, payload: Vec<u8>) -> fdo::Result<()> {
        self.writes.lock().unwrap().push(payload);
        let reply = self.write.lock().unwrap().clone();
        answer(reply).await.map(|_| ())
    }
}

async fn answer(reply: Reply) -> fdo::Result<Vec<u8>> {
    match reply {
        Reply::Value(value) => Ok(value),
        Reply::Error(text) => Err(fdo::Error::Failed(text.to_string())),
        Reply::Hang => std::future::pending().await,
    }
}

struct Device {
    name: String,
    address: String,
    connected: bool,
}

#[interface(name = "org.bluez.Device1")]
impl Device {
    #[zbus(property)]
    fn name(&self) -> String {
        self.name.clone()
    }

    #[zbus(property)]
    fn alias(&self) -> String {
        self.name.clone()
    }

    #[zbus(property)]
    fn address(&self) -> String {
        self.address.clone()
    }

    #[zbus(property)]
    fn connected(&self) -> bool {
        self.connected
    }
}

struct Battery {
    percentage: u8,
}

#[interface(name = "org.bluez.Battery1")]
impl Battery {
    #[zbus(property)]
    fn percentage(&self) -> u8 {
        self.percentage
    }
}

struct Service {
    uuid: String,
}

#[interface(name = "org.bluez.GattService1")]
impl Service {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        self.uuid.clone()
    }
}

struct Characteristic(Arc<Attribute>);

#[interface(name = "org.bluez.GattCharacteristic1")]
impl Characteristic {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        self.0.uuid.clone()
    }

    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        self.0.value()
    }

    async fn read_value(
        &self,
        _options: HashMap<String, OwnedValue>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<Vec<u8>> {
        let value = self.0.answer_read().await?;
        self.value_changed(&emitter).await?;
        Ok(value)
    }

    async fn write_value(
        &self,
        value: Vec<u8>,
        _options: HashMap<String, OwnedValue>,
    ) -> fdo::Result<()> {
        self.0.answer_write(value).await
    }
}

struct Descriptor(Arc<Attribute>);

#[interface(name = "org.bluez.GattDescriptor1")]
impl Descriptor {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> String {
        self.0.uuid.clone()
    }

    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        self.0.value()
    }

    async fn read_value(
        &self,
        _options: HashMap<String, OwnedValue>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<Vec<u8>> {
        let value = self.0.answer_read().await?;
        self.value_changed(&emitter).await?;
        Ok(value)
    }
}

pub struct FakeBluez {
    pub connection: Connection,
    next_handle: Arc<AtomicU32>,
}

impl FakeBluez {
    /// Own `org.bluez` on `bus`, with no devices yet.
    pub async fn start(bus: &PrivateBus) -> Self {
        let connection = bus.connect().await;
        connection
            .object_server()
            .at("/", fdo::ObjectManager)
            .await
            .unwrap();
        connection.request_name("org.bluez").await.unwrap();
        Self {
            connection,
            next_handle: Arc::new(AtomicU32::new(1)),
        }
    }

    /// Add a connected device. `address` looks like `AA:BB:CC:DD:EE:01`.
    pub async fn device(&self, name: &str, address: &str) -> FakeDevice {
        let path = format!("/org/bluez/hci0/dev_{}", address.replace(':', "_"));
        self.connection
            .object_server()
            .at(
                path.clone(),
                Device {
                    name: name.to_string(),
                    address: address.to_string(),
                    connected: true,
                },
            )
            .await
            .unwrap();
        FakeDevice {
            path,
            connection: self.connection.clone(),
            next_handle: self.next_handle.clone(),
        }
    }
}

pub struct FakeDevice {
    pub path: String,
    connection: Connection,
    next_handle: Arc<AtomicU32>,
}

impl FakeDevice {
    fn handle(&self) -> u32 {
        self.next_handle.fetch_add(1, Ordering::SeqCst)
    }

    pub async fn set_connected(&self, connected: bool) {
        let device = self
            .connection
            .object_server()
            .interface::<_, Device>(self.path.as_str())
            .await
            .unwrap();
        device.get_mut().await.connected = connected;
        let guard = device.get().await;
        guard
            .connected_changed(device.signal_emitter())
            .await
            .unwrap();
    }

    /// Expose `org.bluez.Battery1` with this percentage.
    pub async fn battery(&self, percentage: u8) {
        self.connection
            .object_server()
            .at(self.path.as_str(), Battery { percentage })
            .await
            .unwrap();
    }

    pub async fn service(&self, uuid: &str) -> String {
        let path = format!("{}/service{:04x}", self.path, self.handle());
        self.connection
            .object_server()
            .at(
                path.clone(),
                Service {
                    uuid: uuid.to_string(),
                },
            )
            .await
            .unwrap();
        path
    }

    /// Add a characteristic in a service of its own. Paths sort in call order.
    pub async fn characteristic(&self, uuid: &str, read: Reply) -> Arc<Attribute> {
        let service = self.service("0000ffff-0000-1000-8000-00805f9b34fb").await;
        let attribute = attribute(format!("{service}/char{:04x}", self.handle()), uuid, read);
        self.connection
            .object_server()
            .at(attribute.path.as_str(), Characteristic(attribute.clone()))
            .await
            .unwrap();
        attribute
    }

    pub async fn descriptor(
        &self,
        characteristic: &Attribute,
        uuid: &str,
        read: Reply,
    ) -> Arc<Attribute> {
        let path = format!("{}/desc{:04x}", characteristic.path, self.handle());
        let attribute = attribute(path, uuid, read);
        self.connection
            .object_server()
            .at(attribute.path.as_str(), Descriptor(attribute.clone()))
            .await
            .unwrap();
        attribute
    }
}

fn attribute(path: String, uuid: &str, read: Reply) -> Arc<Attribute> {
    Arc::new(Attribute {
        path,
        uuid: uuid.to_string(),
        read: Mutex::new(read),
        next_reads: Mutex::default(),
        read_delay: Mutex::default(),
        write: Mutex::new(Reply::Value(Vec::new())),
        reads: AtomicUsize::new(0),
        writes: Mutex::new(Vec::new()),
    })
}
