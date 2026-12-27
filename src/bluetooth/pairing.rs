//! Anúncio BLE e agente de pareamento.

use std::{collections::HashMap, time::Duration};

use tokio::{
    sync::{mpsc::UnboundedSender, oneshot},
    time::timeout,
};
use zbus::{Connection, ObjectPath, OwnedObjectPath, Variant, interface};

use super::{BLUEZ, gatt::UUID_HID};

const AGENT: &str = "/org/inputshare/agent";
/// Teclado, na lista de aparências do Bluetooth SIG.
const APPEARANCE_KEYBOARD: u16 = 0x03c1;
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvertKind {
    /// Visível para qualquer aparelho próximo; só durante o pareamento.
    Pairing,
    /// Conectável, porém não visível: permite que o tablet autorizado reconecte.
    Reconnect,
}

pub struct Advertisement {
    kind: AdvertKind,
    name: String,
}

#[interface(name = "org.bluez.LEAdvertisement1", introspection_docs = false)]
impl Advertisement {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> &str {
        "peripheral"
    }
    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<&'static str> {
        vec![UUID_HID]
    }
    #[zbus(property)]
    fn local_name(&self) -> &str {
        &self.name
    }
    #[zbus(property)]
    fn appearance(&self) -> u16 {
        APPEARANCE_KEYBOARD
    }
    /// Com o adaptador não visível, o BlueZ acrescenta a marca "BR/EDR Not
    /// Supported": o Android então pareia por LE em vez do Bluetooth clássico.
    #[zbus(property)]
    fn discoverable(&self) -> bool {
        self.kind == AdvertKind::Pairing
    }
    #[zbus(property)]
    fn min_interval(&self) -> u32 {
        if self.kind == AdvertKind::Pairing { 30 } else { 100 }
    }
    #[zbus(property)]
    fn max_interval(&self) -> u32 {
        if self.kind == AdvertKind::Pairing { 60 } else { 150 }
    }
    fn release(&self) {}
}

fn advert_path(sequence: u32) -> String {
    format!("/org/inputshare/advert{sequence}")
}

/// Um anúncio ativo no BlueZ.
#[derive(Debug)]
pub struct ActiveAdvert {
    pub kind: AdvertKind,
    adapter: String,
    path: String,
}

impl ActiveAdvert {
    pub async fn start(
        conn: &Connection,
        adapter: &str,
        name: &str,
        kind: AdvertKind,
        sequence: u32,
    ) -> zbus::Result<Self> {
        let path = advert_path(sequence);
        let advert = Advertisement { kind, name: name.to_owned() };
        conn.object_server().at(path.as_str(), advert).await?;
        let active = Self { kind, adapter: adapter.to_owned(), path };
        let options = HashMap::<&str, Variant<'_>>::new();
        let object = ObjectPath::try_from(active.path.as_str())?;
        let result = conn
            .call_method(
                Some(BLUEZ),
                adapter,
                Some("org.bluez.LEAdvertisingManager1"),
                "RegisterAdvertisement",
                &(object, options),
            )
            .await;
        if let Err(e) = result {
            active.unserve(conn).await;
            return Err(e);
        }
        Ok(active)
    }

    async fn unserve(&self, conn: &Connection) {
        let _ = conn.object_server().remove::<Advertisement, _>(self.path.as_str()).await;
    }

    /// Falhas são ignoradas: se o BlueZ reiniciou, o anúncio já não existe.
    pub async fn stop(self, conn: &Connection) {
        if let Ok(object) = ObjectPath::try_from(self.path.as_str()) {
            let _ = conn
                .call_method(
                    Some(BLUEZ),
                    self.adapter.as_str(),
                    Some("org.bluez.LEAdvertisingManager1"),
                    "UnregisterAdvertisement",
                    &(object,),
                )
                .await;
        }
        self.unserve(conn).await;
    }
}

/// Pedido de confirmação do código exibido nas duas telas.
#[derive(Debug)]
pub struct Confirmation {
    pub device: OwnedObjectPath,
    pub passkey: u32,
    pub reply: oneshot::Sender<bool>,
}

#[derive(Debug)]
pub enum AgentEvent {
    Confirm(Confirmation),
    Canceled,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

/// Só aceita *Numeric Comparison*: o usuário compara o código nas duas telas, o
/// que protege contra interceptação. Todo o resto é recusado.
struct Agent {
    events: UnboundedSender<AgentEvent>,
}

fn rejected<T>() -> Result<T, AgentError> {
    Err(AgentError::Rejected("método de pareamento não aceito".into()))
}

#[interface(name = "org.bluez.Agent1", introspection_docs = false)]
impl Agent {
    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
    ) -> Result<(), AgentError> {
        let (reply, answer) = oneshot::channel();
        let request = Confirmation { device, passkey, reply };
        if self.events.send(AgentEvent::Confirm(request)).is_err() {
            return rejected();
        }
        match timeout(CONFIRM_TIMEOUT, answer).await {
            Ok(Ok(true)) => Ok(()),
            _ => {
                let _ = self.events.send(AgentEvent::Canceled);
                Err(AgentError::Rejected("pareamento recusado".into()))
            }
        }
    }
    fn cancel(&self) {
        let _ = self.events.send(AgentEvent::Canceled);
    }
    fn release(&self) {}
    fn request_authorization(&self, _device: OwnedObjectPath) -> Result<(), AgentError> {
        rejected()
    }
    fn authorize_service(&self, _device: OwnedObjectPath, _uuid: &str) -> Result<(), AgentError> {
        rejected()
    }
    fn request_pin_code(&self, _device: OwnedObjectPath) -> Result<String, AgentError> {
        rejected()
    }
    fn request_passkey(&self, _device: OwnedObjectPath) -> Result<u32, AgentError> {
        rejected()
    }
    fn display_pin_code(&self, _device: OwnedObjectPath, _pin: &str) -> Result<(), AgentError> {
        rejected()
    }
    fn display_passkey(&self, _device: OwnedObjectPath, _passkey: u32, _entered: u16) {}
}

/// Assume o papel de agente padrão. O agente anterior (Blueman, por exemplo)
/// volta a ser o padrão quando este é removido.
pub async fn register_agent(
    conn: &Connection,
    events: UnboundedSender<AgentEvent>,
) -> zbus::Result<()> {
    conn.object_server().at(AGENT, Agent { events }).await?;
    let path = ObjectPath::from_static_str_unchecked(AGENT);
    const MANAGER: Option<&str> = Some("org.bluez.AgentManager1");
    let result = async {
        conn.call_method(
            Some(BLUEZ),
            "/org/bluez",
            MANAGER,
            "RegisterAgent",
            &(&path, "DisplayYesNo"),
        )
        .await?;
        conn.call_method(Some(BLUEZ), "/org/bluez", MANAGER, "RequestDefaultAgent", &(&path,)).await
    }
    .await;
    if let Err(e) = result {
        unregister_agent(conn).await;
        return Err(e);
    }
    Ok(())
}

pub async fn unregister_agent(conn: &Connection) {
    let path = ObjectPath::from_static_str_unchecked(AGENT);
    let _ = conn
        .call_method(
            Some(BLUEZ),
            "/org/bluez",
            Some("org.bluez.AgentManager1"),
            "UnregisterAgent",
            &(&path,),
        )
        .await;
    let _ = conn.object_server().remove::<Agent, _>(AGENT).await;
}
