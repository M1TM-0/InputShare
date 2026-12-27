//! Servidor GATT: serviço HID (HOGP) e bateria, exportados ao BlueZ por D-Bus.
//!
//! O serviço *Device Information* com PnP ID já é publicado pelo próprio BlueZ.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};
use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, fdo, interface};

use super::{BLUEZ, get_property};
use crate::hid::report::{ID_CONSUMER, ID_KEYBOARD, ID_MOUSE, REPORT_MAP};

pub const ROOT: &str = "/org/inputshare/gatt";
pub const KEYBOARD_INPUT: &str = "/org/inputshare/gatt/hid/keyboard";
pub const MOUSE_INPUT: &str = "/org/inputshare/gatt/hid/mouse";
pub const CONSUMER_INPUT: &str = "/org/inputshare/gatt/hid/consumer";
const HID: &str = "/org/inputshare/gatt/hid";
const BATTERY: &str = "/org/inputshare/gatt/battery";

macro_rules! uuid {
    ($short:literal) => {
        concat!("0000", $short, "-0000-1000-8000-00805f9b34fb")
    };
}

pub const UUID_HID: &str = uuid!("1812");
const UUID_BATTERY: &str = uuid!("180f");

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub enum GattError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotAuthorized(String),
    InvalidOffset(String),
    NotSupported(String),
}

#[derive(Debug)]
pub enum GattEvent {
    /// O tablet ativou ou desativou as notificações de um relatório.
    Subscribed,
    /// Um dispositivo não autorizado tentou usar o teclado.
    Denied(OwnedObjectPath),
}

/// Quem pode usar o serviço HID. Compartilhado com o gerenciador.
#[derive(Debug, Default)]
pub struct Access {
    /// Endereços autorizados pelo usuário.
    pub authorized: HashSet<String>,
    /// Dispositivos já pareados quando o modo de pareamento começou.
    pub previously_paired: HashSet<String>,
    /// Dispositivo cujo código o usuário acabou de confirmar.
    pub confirmed: Option<(OwnedObjectPath, Instant)>,
}

const CONFIRMATION_TTL: Duration = Duration::from_secs(60);

impl Access {
    /// Decide o acesso de um dispositivo já pareado com proteção contra
    /// interceptação (exigência que o próprio BlueZ aplica às características).
    pub fn allows(&self, path: &str, address: &str, paired: bool) -> bool {
        if self.authorized.contains(address) {
            return true;
        }
        let Some((confirmed, at)) = &self.confirmed else { return false };
        if at.elapsed() > CONFIRMATION_TTL {
            return false;
        }
        // O BlueZ pode trocar o objeto do dispositivo ao descobrir seu endereço
        // real; nesse caso vale o único que acabou de ser pareado.
        confirmed.as_str() == path || paired && !self.previously_paired.contains(address)
    }
}

#[derive(Debug, Clone)]
pub struct Shared {
    pub access: Arc<Mutex<Access>>,
    pub subscriptions: Arc<Mutex<HashSet<&'static str>>>,
    pub events: UnboundedSender<GattEvent>,
}

impl Shared {
    pub fn is_subscribed(&self) -> bool {
        let subscriptions = lock(&self.subscriptions);
        subscriptions.contains(KEYBOARD_INPUT) && subscriptions.contains(MOUSE_INPUT)
    }

    async fn check(
        &self,
        conn: &Connection,
        options: &Options,
        characteristic: &str,
    ) -> Result<(), GattError> {
        let denied = || GattError::NotAuthorized("dispositivo não autorizado".into());
        let device: OwnedObjectPath =
            options.get("device").and_then(|v| v.clone().try_into().ok()).ok_or_else(denied)?;
        const DEVICE: &str = "org.bluez.Device1";
        let address: String = get_property(conn, device.as_str(), DEVICE, "Address").await?;
        let paired = get_property(conn, device.as_str(), DEVICE, "Paired").await.unwrap_or(false);
        if lock(&self.access).allows(device.as_str(), &address, paired) {
            return Ok(());
        }
        // Celulares leem a bateria de tudo a que se conectam; isso não é abuso.
        if characteristic.starts_with(HID) {
            warn!("acesso ao teclado negado a um dispositivo não autorizado");
            let _ = self.events.send(GattEvent::Denied(device));
        }
        Err(denied())
    }
}

pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

type Options = HashMap<String, OwnedVariant>;

fn slice_from(value: &[u8], options: &Options) -> Result<Vec<u8>, GattError> {
    let offset: u16 = options.get("offset").and_then(|v| v.clone().try_into().ok()).unwrap_or(0);
    value
        .get(offset as usize..)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| GattError::InvalidOffset("deslocamento além do valor".into()))
}

struct Service {
    uuid: &'static str,
}

#[interface(name = "org.bluez.GattService1", introspection_docs = false)]
impl Service {
    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        self.uuid
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn primary(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
enum Value {
    Static(Vec<u8>),
    /// Aceita escrita (LEDs, modo de protocolo, suspensão); nada é repassado ao sistema.
    Written(Arc<Mutex<Vec<u8>>>),
    BatteryLevel,
}

struct Characteristic {
    path: &'static str,
    uuid: &'static str,
    service: &'static str,
    flags: &'static [&'static str],
    value: Value,
    shared: Shared,
}

#[interface(name = "org.bluez.GattCharacteristic1", introspection_docs = false)]
impl Characteristic {
    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        self.uuid
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn service(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(self.service)
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn flags(&self) -> Vec<&'static str> {
        self.flags.to_vec()
    }

    async fn read_value(
        &self,
        options: Options,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<Vec<u8>, GattError> {
        self.shared.check(conn, &options, self.path).await?;
        let value = match &self.value {
            Value::Static(bytes) => bytes.clone(),
            Value::Written(bytes) => lock(bytes).clone(),
            Value::BatteryLevel => vec![battery_level()],
        };
        slice_from(&value, &options)
    }

    async fn write_value(
        &self,
        value: Vec<u8>,
        options: Options,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), GattError> {
        self.shared.check(conn, &options, self.path).await?;
        let Value::Written(stored) = &self.value else {
            return Err(GattError::NotSupported("somente leitura".into()));
        };
        if value.len() == 1 {
            *lock(stored) = value;
        }
        Ok(())
    }

    /// O BlueZ só chama isto depois de o tablet gravar o CCC com enlace
    /// criptografado e autenticado. Numa reconexão, o CCC persiste e não há nova
    /// chamada; por isso a inscrição sobrevive à queda do enlace.
    fn start_notify(&self) {
        debug!(relatorio = self.path, "notificações ativadas");
        lock(&self.shared.subscriptions).insert(self.path);
        let _ = self.shared.events.send(GattEvent::Subscribed);
    }

    fn stop_notify(&self) {
        debug!(relatorio = self.path, "notificações desativadas");
        lock(&self.shared.subscriptions).remove(self.path);
        let _ = self.shared.events.send(GattEvent::Subscribed);
    }
}

struct Descriptor {
    uuid: &'static str,
    characteristic: &'static str,
    value: Vec<u8>,
}

#[interface(name = "org.bluez.GattDescriptor1", introspection_docs = false)]
impl Descriptor {
    #[zbus(property(emits_changed_signal = "const"), name = "UUID")]
    fn uuid(&self) -> &str {
        self.uuid
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn characteristic(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(self.characteristic)
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn flags(&self) -> Vec<&'static str> {
        vec!["encrypt-authenticated-read"]
    }
    fn read_value(&self, options: Options) -> Result<Vec<u8>, GattError> {
        slice_from(&self.value, &options)
    }
}

/// Bateria do próprio computador; 100 quando ele não tem bateria.
fn battery_level() -> u8 {
    let read = |path: &std::path::Path, name: &str| std::fs::read_to_string(path.join(name)).ok();
    std::fs::read_dir("/sys/class/power_supply")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| read(p, "type").is_some_and(|t| t.trim() == "Battery"))
        .filter(|p| read(p, "scope").is_none_or(|s| s.trim() != "Device"))
        .find_map(|p| read(&p, "capacity")?.trim().parse::<u8>().ok())
        .map_or(100, |level| level.min(100))
}

const READ: &[&str] = &["encrypt-authenticated-read"];
const NOTIFY: &[&str] = &["encrypt-authenticated-read", "encrypt-authenticated-notify"];
const CONTROL: &[&str] = &["write-without-response", "encrypt-authenticated-write"];
const READ_CONTROL: &[&str] =
    &["encrypt-authenticated-read", "write-without-response", "encrypt-authenticated-write"];

/// Publica todos os objetos na conexão. O registro no BlueZ é feito à parte.
pub async fn serve(conn: &Connection, shared: &Shared) -> zbus::Result<()> {
    let server = conn.object_server();
    server.at(HID, Service { uuid: UUID_HID }).await?;
    server.at(BATTERY, Service { uuid: UUID_BATTERY }).await?;

    let written = |initial: u8| Value::Written(Arc::new(Mutex::new(vec![initial])));
    let fixed = |bytes: &[u8]| Value::Static(bytes.to_vec());
    let characteristics = [
        // bcdHID 1.11, país não especificado, RemoteWake | NormallyConnectable.
        ("/org/inputshare/gatt/hid/info", uuid!("2a4a"), READ, fixed(&[0x11, 0x01, 0x00, 0x03])),
        ("/org/inputshare/gatt/hid/map", uuid!("2a4b"), READ, fixed(REPORT_MAP)),
        ("/org/inputshare/gatt/hid/control", uuid!("2a4c"), CONTROL, written(0)),
        ("/org/inputshare/gatt/hid/protocol", uuid!("2a4e"), READ_CONTROL, written(1)),
        (KEYBOARD_INPUT, uuid!("2a4d"), NOTIFY, fixed(&[0; 13])),
        ("/org/inputshare/gatt/hid/leds", uuid!("2a4d"), READ_CONTROL, written(0)),
        (MOUSE_INPUT, uuid!("2a4d"), NOTIFY, fixed(&[0; 7])),
        (CONSUMER_INPUT, uuid!("2a4d"), NOTIFY, fixed(&[0; 4])),
        ("/org/inputshare/gatt/battery/level", uuid!("2a19"), READ, Value::BatteryLevel),
    ];
    for (path, uuid, flags, value) in characteristics {
        let service = if path.starts_with(BATTERY) { BATTERY } else { HID };
        let shared = shared.clone();
        server.at(path, Characteristic { path, uuid, service, flags, value, shared }).await?;
    }

    // Report Reference: (identificador, 1 = entrada | 2 = saída).
    for (path, characteristic, id, kind) in [
        ("/org/inputshare/gatt/hid/keyboard/ref", KEYBOARD_INPUT, ID_KEYBOARD, 1),
        ("/org/inputshare/gatt/hid/leds/ref", "/org/inputshare/gatt/hid/leds", ID_KEYBOARD, 2),
        ("/org/inputshare/gatt/hid/mouse/ref", MOUSE_INPUT, ID_MOUSE, 1),
        ("/org/inputshare/gatt/hid/consumer/ref", CONSUMER_INPUT, ID_CONSUMER, 1),
    ] {
        let value = vec![id, kind];
        server.at(path, Descriptor { uuid: uuid!("2908"), characteristic, value }).await?;
    }
    // Por último, para não emitir um sinal por objeto.
    server.at(ROOT, fdo::ObjectManager).await?;
    Ok(())
}

pub async fn register(conn: &Connection, adapter: &str) -> zbus::Result<()> {
    let options = HashMap::<&str, zbus::Variant<'_>>::new();
    let root = ObjectPath::from_static_str_unchecked(ROOT);
    conn.call_method(
        Some(BLUEZ),
        adapter,
        Some("org.bluez.GattManager1"),
        "RegisterApplication",
        &(root, options),
    )
    .await?;
    Ok(())
}

pub async fn unregister(conn: &Connection, adapter: &str) -> zbus::Result<()> {
    let root = ObjectPath::from_static_str_unchecked(ROOT);
    conn.call_method(
        Some(BLUEZ),
        adapter,
        Some("org.bluez.GattManager1"),
        "UnregisterApplication",
        &(root,),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(p: &str) -> OwnedObjectPath {
        ObjectPath::try_from(p.to_owned()).unwrap().into()
    }

    #[test]
    fn only_authorized_or_just_confirmed_devices_have_access() {
        let mut access = Access::default();
        assert!(!access.allows("/dev_a", "AA", true));
        access.authorized.insert("AA".into());
        assert!(access.allows("/dev_a", "AA", true));

        access.previously_paired.insert("BB".into());
        access.confirmed = Some((path("/dev_c"), Instant::now()));
        assert!(access.allows("/dev_c", "CC", false), "o próprio dispositivo confirmado");
        assert!(access.allows("/dev_novo", "DD", true), "mesmo dispositivo com novo caminho");
        assert!(!access.allows("/dev_b", "BB", true), "já pareado antes, nunca autorizado");
        assert!(!access.allows("/dev_x", "EE", false), "não pareado");

        let old = Instant::now().checked_sub(CONFIRMATION_TTL * 2).unwrap();
        access.confirmed = Some((path("/dev_c"), old));
        assert!(!access.allows("/dev_c", "CC", true), "confirmação expirada");
    }

    #[test]
    fn long_reads_use_the_offset() {
        let mut options = Options::new();
        assert_eq!(slice_from(&[1, 2, 3], &options).unwrap(), [1, 2, 3]);
        options.insert("offset".into(), OwnedVariant::from(2u16));
        assert_eq!(slice_from(&[1, 2, 3], &options).unwrap(), [3]);
        options.insert("offset".into(), OwnedVariant::from(4u16));
        assert!(slice_from(&[1, 2, 3], &options).is_err());
    }

    #[test]
    fn battery_is_a_percentage() {
        assert!(battery_level() <= 100);
    }
}
