//! Fluxo completo com um BlueZ simulado em um barramento D-Bus privado.
//!
//! Verifica o contrato D-Bus (registro, pareamento, autorização, envio,
//! reconexão). Não substitui a validação com um tablet real.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use input_share::{
    bluetooth::{self, BtEvent, BtStatus, Command, Handle, gatt},
    config::{AuthorizedDevice, Config},
    hid::report::MouseReport,
    metrics::Metrics,
    outbox::Outbox,
    sys::LeLink,
};
use zbus::{
    Connection, MatchRule, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant,
    connection, fdo, fdo::ManagedObjects, interface, message::Header,
};

const HCI: &str = "/org/bluez/hci0";
const TABLET: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01";
const TABLET_ADDRESS: &str = "AA:BB:CC:DD:EE:01";
const STRANGER: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02";

#[derive(Default)]
struct World {
    application: Option<(String, ManagedObjects)>,
    adverts: HashMap<String, HashMap<String, OwnedVariant>>,
    agent: Option<(String, OwnedObjectPath, String)>,
    disconnected: Vec<String>,
}

type Shared = Arc<Mutex<World>>;

struct Adapter {
    discoverable: bool,
}

#[interface(name = "org.bluez.Adapter1")]
impl Adapter {
    #[zbus(property)]
    fn address(&self) -> &str {
        "00:11:22:33:44:55"
    }
    #[zbus(property)]
    fn alias(&self) -> &str {
        "Computador"
    }
    #[zbus(property)]
    fn powered(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn pairable(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn discoverable(&self) -> bool {
        self.discoverable
    }
    #[zbus(property)]
    fn set_discoverable(&mut self, value: bool) {
        self.discoverable = value;
    }
    #[zbus(property)]
    fn roles(&self) -> Vec<&str> {
        vec!["central", "peripheral"]
    }
}

struct GattManager(Shared);

#[interface(name = "org.bluez.GattManager1")]
impl GattManager {
    async fn register_application(
        &self,
        root: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<()> {
        let sender = header.sender().unwrap().to_string();
        let objects: ManagedObjects = conn
            .call_method(
                Some(sender.as_str()),
                &root,
                Some("org.freedesktop.DBus.ObjectManager"),
                "GetManagedObjects",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        self.0.lock().unwrap().application = Some((sender, objects));
        Ok(())
    }
    fn unregister_application(&self, _root: OwnedObjectPath) {
        self.0.lock().unwrap().application = None;
    }
}

struct AdvertManager(Shared);

#[interface(name = "org.bluez.LEAdvertisingManager1")]
impl AdvertManager {
    #[zbus(property)]
    fn supported_instances(&self) -> u8 {
        4
    }
    async fn register_advertisement(
        &self,
        path: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<()> {
        let properties: HashMap<String, OwnedVariant> = conn
            .call_method(
                header.sender().cloned(),
                &path,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &("org.bluez.LEAdvertisement1",),
            )
            .await?
            .body()
            .deserialize()?;
        self.0.lock().unwrap().adverts.insert(path.to_string(), properties);
        Ok(())
    }
    fn unregister_advertisement(&self, path: OwnedObjectPath) {
        self.0.lock().unwrap().adverts.remove(path.as_str());
    }
}

struct AgentManager(Shared);

#[interface(name = "org.bluez.AgentManager1")]
impl AgentManager {
    fn register_agent(
        &self,
        path: OwnedObjectPath,
        capability: String,
        #[zbus(header)] header: Header<'_>,
    ) {
        let sender = header.sender().unwrap().to_string();
        self.0.lock().unwrap().agent = Some((sender, path, capability));
    }
    fn request_default_agent(&self, _path: OwnedObjectPath) {}
    fn unregister_agent(&self, _path: OwnedObjectPath) {
        self.0.lock().unwrap().agent = None;
    }
}

struct Device {
    address: &'static str,
    paired: bool,
    connected: bool,
    trusted: bool,
    world: Shared,
}

#[interface(name = "org.bluez.Device1")]
impl Device {
    #[zbus(property)]
    fn address(&self) -> &str {
        self.address
    }
    #[zbus(property)]
    fn alias(&self) -> &str {
        "Tablet"
    }
    #[zbus(property)]
    fn adapter(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(HCI)
    }
    #[zbus(property)]
    fn paired(&self) -> bool {
        self.paired
    }
    #[zbus(property)]
    fn connected(&self) -> bool {
        self.connected
    }
    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.trusted
    }
    #[zbus(property)]
    fn set_trusted(&mut self, value: bool) {
        self.trusted = value;
    }
    fn disconnect(&self, #[zbus(header)] header: Header<'_>) {
        self.world.lock().unwrap().disconnected.push(header.path().unwrap().to_string());
    }
}

struct Bus {
    daemon: Child,
    address: String,
}

impl Bus {
    fn start() -> Self {
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args([
                concat!("--config-file=", env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bus.conf"),
                "--nofork",
                "--print-address",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon é necessário para este teste");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
        Self { daemon, address: address.trim().to_owned() }
    }
    async fn connect(&self) -> Connection {
        connection::Builder::address(self.address.as_str()).build().await.unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

struct Rig {
    bus: Bus,
    bluez: Connection,
    world: Shared,
    links: Arc<Mutex<Vec<LeLink>>>,
    handle: Handle,
    outbox: Arc<Outbox>,
    metrics: Arc<Metrics>,
}

impl Rig {
    async fn new(config: Config) -> Self {
        let bus = Bus::start();
        let world = Shared::default();
        let bluez = bus.connect().await;
        let server = bluez.object_server();
        server.at("/", fdo::ObjectManager).await.unwrap();
        server.at("/org/bluez", AgentManager(world.clone())).await.unwrap();
        server.at(HCI, GattManager(world.clone())).await.unwrap();
        server.at(HCI, AdvertManager(world.clone())).await.unwrap();
        server.at(HCI, Adapter { discoverable: true }).await.unwrap();
        for (path, address) in [(TABLET, TABLET_ADDRESS), (STRANGER, "AA:BB:CC:DD:EE:02")] {
            let device = Device {
                address,
                paired: path == STRANGER,
                connected: false,
                trusted: false,
                world: world.clone(),
            };
            server.at(path, device).await.unwrap();
        }
        bluez.request_name("org.bluez").await.unwrap();

        let links = Arc::<Mutex<Vec<LeLink>>>::default();
        let source = links.clone();
        let metrics = Arc::<Metrics>::default();
        let outbox = Arc::new(Outbox::new(metrics.clone()));
        let conn = bus.connect().await;
        let (manager, handle) = bluetooth::create(
            conn.clone(),
            Arc::new(config),
            metrics.clone(),
            Some(Box::new(move |_| source.lock().unwrap().clone())),
        )
        .await
        .unwrap();
        tokio::spawn(manager.run());
        tokio::spawn(bluetooth::pump(
            conn,
            bluetooth::BLUEZ,
            outbox.clone(),
            handle.link.clone(),
            metrics.clone(),
            handle.events_sender.clone(),
        ));
        Self { bus, bluez, world, links, handle, outbox, metrics }
    }

    async fn paired() -> Self {
        let mut config = Config::default();
        config
            .bluetooth
            .authorized
            .push(AuthorizedDevice { address: TABLET_ADDRESS.into(), name: "Tablet".into() });
        let rig = Self::new(config).await;
        rig.wait("registro", |r| r.world.lock().unwrap().application.is_some()).await;
        rig
    }

    async fn wait(&self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition(self) {
            assert!(Instant::now() < deadline, "tempo esgotado: {what}; {:?}", self.status());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn status(&self) -> BtStatus {
        self.handle.status.borrow().clone()
    }

    fn send(&self, command: Command) {
        self.handle.commands.send(command).unwrap();
    }

    async fn set_device(&self, path: &str, connected: bool, paired: bool) {
        let device = self.bluez.object_server().interface::<_, Device>(path).await.unwrap();
        let mut guard = device.get_mut().await;
        guard.connected = connected;
        guard.paired = paired;
        guard.connected_changed(device.signal_emitter()).await.unwrap();
        guard.paired_changed(device.signal_emitter()).await.unwrap();
    }

    async fn set_link(&self, encrypted: Option<bool>) {
        *self.links.lock().unwrap() = encrypted
            .map(|encrypted| LeLink { address: TABLET_ADDRESS.into(), encrypted })
            .into_iter()
            .collect();
        self.set_device(TABLET, encrypted.is_some(), true).await;
    }

    /// Chamada feita pelo BlueZ em nome de um dispositivo remoto.
    async fn call(
        &self,
        path: &str,
        method: &str,
        body: &(impl serde::Serialize + zbus::DynamicType),
    ) -> zbus::Result<zbus::Message> {
        let application = self.world.lock().unwrap().application.clone();
        let destination = application.expect("aplicação registrada").0;
        self.bluez
            .call_method(
                Some(destination.as_str()),
                path,
                Some("org.bluez.GattCharacteristic1"),
                method,
                body,
            )
            .await
    }

    async fn read_as(&self, device: &'static str, path: &str) -> zbus::Result<Vec<u8>> {
        let device = ObjectPath::from_static_str_unchecked(device);
        let options = HashMap::from([("device", Variant::from(device))]);
        self.call(path, "ReadValue", &(options,)).await?.body().deserialize()
    }

    async fn subscribe(&self) {
        for path in [gatt::KEYBOARD_INPUT, gatt::MOUSE_INPUT, gatt::CONSUMER_INPUT] {
            self.call(path, "StartNotify", &()).await.unwrap();
        }
    }

    fn advert_is_discoverable(&self) -> Option<bool> {
        let world = self.world.lock().unwrap();
        assert!(world.adverts.len() <= 1, "anúncios duplicados");
        world.adverts.values().next().map(|p| p["Discoverable"].clone().try_into().unwrap())
    }
}

#[tokio::test]
async fn exported_application_follows_the_hogp_profile() {
    let rig = Rig::paired().await;
    let (_, objects) = rig.world.lock().unwrap().application.clone().unwrap();
    let text = |v: &OwnedVariant| String::try_from(v.clone()).unwrap();
    let mut uuids = Vec::new();
    let mut references = 0;
    for interfaces in objects.values() {
        for (name, properties) in interfaces {
            match name.as_str() {
                "org.bluez.GattCharacteristic1" => {
                    uuids.push(text(&properties["UUID"])[4..8].to_owned());
                    let flags: Vec<String> = properties["Flags"].clone().try_into().unwrap();
                    assert!(flags.iter().all(|f| f != "read" && f != "write" && f != "notify"));
                    assert!(flags.iter().any(|f| f.starts_with("encrypt-authenticated-")));
                }
                "org.bluez.GattDescriptor1" => {
                    assert!(text(&properties["UUID"]).starts_with("00002908"));
                    references += 1;
                }
                "org.bluez.GattService1" => {
                    assert!(bool::try_from(properties["Primary"].clone()).unwrap());
                }
                _ => {}
            }
        }
    }
    uuids.sort();
    assert_eq!(uuids, ["2a19", "2a4a", "2a4b", "2a4c", "2a4d", "2a4d", "2a4d", "2a4d", "2a4e"]);
    assert_eq!(references, 4);
}

#[tokio::test]
async fn pairing_requires_confirmation_and_authorizes_the_tablet() {
    let mut rig = Rig::new(Config::default()).await;
    rig.wait("registro", |r| r.world.lock().unwrap().application.is_some()).await;
    assert_eq!(rig.advert_is_discoverable(), None, "sem tablets autorizados não há anúncio");

    rig.send(Command::Pair(true));
    rig.wait("anúncio visível", |r| r.advert_is_discoverable() == Some(true)).await;
    let adapter = rig.bluez.object_server().interface::<_, Adapter>(HCI).await.unwrap();
    assert!(!adapter.get().await.discoverable, "BR/EDR precisa ficar oculto durante o pareamento");
    let (agent, path, capability) = rig.world.lock().unwrap().agent.clone().unwrap();
    assert_eq!(capability, "DisplayYesNo");

    // Antes de confirmar, nada é acessível.
    assert!(rig.read_as(TABLET, "/org/inputshare/gatt/hid/map").await.is_err());

    let bluez = rig.bluez.clone();
    let confirmation = tokio::spawn(async move {
        let tablet = ObjectPath::from_static_str_unchecked(TABLET);
        bluez
            .call_method(
                Some(agent.as_str()),
                &path,
                Some("org.bluez.Agent1"),
                "RequestConfirmation",
                &(tablet, 4321u32),
            )
            .await
    });
    rig.wait("pedido", |r| r.status().pairing_request.is_some()).await;
    assert_eq!(rig.status().pairing_request.unwrap().passkey, "004321");
    assert!(!confirmation.is_finished(), "não pode aceitar sozinho");
    rig.send(Command::ConfirmPairing(true));
    confirmation.await.unwrap().unwrap();

    let map = rig.read_as(TABLET, "/org/inputshare/gatt/hid/map").await.unwrap();
    assert_eq!(map, input_share::hid::report::REPORT_MAP);
    rig.set_link(Some(true)).await;
    rig.wait("fim do pareamento", |r| !r.status().pairing).await;
    let authorized = loop {
        if let BtEvent::Authorized(device) = rig.handle.events.recv().await.unwrap() {
            break device;
        }
    };
    assert_eq!(authorized.address, TABLET_ADDRESS);
    assert!(rig.world.lock().unwrap().agent.is_none(), "o agente anterior deve voltar");
    assert!(adapter.get().await.discoverable, "a visibilidade original deve voltar");
    let device = rig.bluez.object_server().interface::<_, Device>(TABLET).await.unwrap();
    assert!(device.get().await.trusted);

    assert!(!rig.status().is_ready());
    rig.subscribe().await;
    rig.wait("pronto", |r| r.status().is_ready()).await;
    assert_eq!(rig.advert_is_discoverable(), None, "conectado não anuncia");
}

#[tokio::test]
async fn refused_code_rejects_the_pairing() {
    let rig = Rig::new(Config::default()).await;
    rig.wait("registro", |r| r.world.lock().unwrap().application.is_some()).await;
    rig.send(Command::Pair(true));
    rig.wait("agente", |r| r.world.lock().unwrap().agent.is_some()).await;
    let (agent, path, _) = rig.world.lock().unwrap().agent.clone().unwrap();
    let tablet = ObjectPath::from_static_str_unchecked(TABLET);
    let agent_call = |method: &'static str| {
        let (bluez, agent, path, tablet) =
            (rig.bluez.clone(), agent.clone(), path.clone(), tablet.clone());
        tokio::spawn(async move {
            let interface = Some("org.bluez.Agent1");
            if method == "RequestConfirmation" {
                bluez
                    .call_method(Some(agent.as_str()), &path, interface, method, &(tablet, 1u32))
                    .await
            } else {
                bluez.call_method(Some(agent.as_str()), &path, interface, method, &(tablet,)).await
            }
        })
    };
    // "Just Works" não protege contra interceptação.
    assert!(agent_call("RequestAuthorization").await.unwrap().is_err());
    let confirmation = agent_call("RequestConfirmation");
    rig.wait("pedido", |r| r.status().pairing_request.is_some()).await;
    rig.send(Command::ConfirmPairing(false));
    assert!(confirmation.await.unwrap().is_err());
    assert!(rig.read_as(TABLET, "/org/inputshare/gatt/hid/map").await.is_err());
    rig.send(Command::Pair(false));
    rig.wait("fim", |r| !r.status().pairing && r.advert_is_discoverable().is_none()).await;
}

#[tokio::test]
async fn reports_flow_only_over_encrypted_links_and_never_leak() {
    let rig = Rig::paired().await;
    rig.wait("anúncio de reconexão", |r| r.advert_is_discoverable() == Some(false)).await;

    // Um processo qualquer escutando o barramento.
    let spy = rig.bus.connect().await;
    let rule = MatchRule::try_from(
        "type='signal',member='PropertiesChanged',\
                                    path_namespace='/org/inputshare'",
    )
    .unwrap();
    let mut leaked = MessageStream::for_match_rule(rule, &spy, None).await.unwrap();
    let mut received = MessageStream::from(&rig.bluez);

    rig.set_link(Some(false)).await;
    rig.subscribe().await;
    rig.wait("conectado", |r| r.status().host.is_some_and(|h| h.subscribed)).await;
    assert!(!rig.status().is_ready(), "sem criptografia não pode enviar");
    rig.outbox.push_keyboard([9; 13], Instant::now()).unwrap();
    rig.wait("descarte", |r| r.outbox.is_empty()).await;

    rig.links.lock().unwrap()[0].encrypted = true;
    rig.wait("criptografado", |r| r.status().is_ready()).await;
    rig.outbox.push_keyboard([7; 13], Instant::now()).unwrap();
    rig.outbox.push_motion(MouseReport { dx: 3, ..Default::default() }, Instant::now()).unwrap();

    let mut values = Vec::new();
    while values.len() < 2 {
        let message = tokio::time::timeout(Duration::from_secs(5), received.next())
            .await
            .expect("relatório não chegou")
            .unwrap()
            .unwrap();
        let header = message.header();
        if header.member().is_some_and(|m| m.as_str() == "PropertiesChanged")
            && header.path().is_some_and(|p| p.as_str().starts_with("/org/inputshare"))
        {
            let body = message.body();
            let (_, changed, _): (String, HashMap<String, OwnedVariant>, Vec<String>) =
                body.deserialize().unwrap();
            values.push(Vec::<u8>::try_from(changed["Value"].clone()).unwrap());
        }
    }
    assert_eq!(values, [vec![7; 13], vec![0, 3, 0, 0, 0, 0, 0]]);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), leaked.next()).await.is_err(),
        "a digitação vazou para outro processo no barramento"
    );
    println!("despacho (fila → D-Bus): {:?}", rig.metrics.dispatch.summary().unwrap());
}

#[tokio::test]
async fn reconnection_works_without_a_new_subscription() {
    let rig = Rig::paired().await;
    rig.set_link(Some(true)).await;
    rig.subscribe().await;
    rig.wait("pronto", |r| r.status().is_ready()).await;

    rig.set_link(None).await;
    rig.wait("queda", |r| r.status().host.is_none()).await;
    rig.wait("anúncio", |r| r.advert_is_discoverable() == Some(false)).await;

    // O BlueZ mantém o CCC de dispositivos pareados e não repete StartNotify.
    rig.set_link(Some(true)).await;
    rig.wait("pronto de novo", |r| r.status().is_ready()).await;

    rig.send(Command::Disconnect);
    rig.wait("pedido", |r| r.world.lock().unwrap().disconnected.contains(&TABLET.to_owned())).await;
    rig.set_link(None).await;
    rig.wait("queda", |r| r.status().host.is_none()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.advert_is_discoverable(), None, "desconexão pedida não reconecta");
    rig.send(Command::Connect);
    rig.wait("anúncio", |r| r.advert_is_discoverable() == Some(false)).await;
}

#[tokio::test]
async fn unauthorized_device_is_refused_and_disconnected() {
    let rig = Rig::paired().await;
    rig.set_device(STRANGER, true, true).await;
    // Ler a bateria é recusado, mas não derruba o aparelho.
    assert!(rig.read_as(STRANGER, "/org/inputshare/gatt/battery/level").await.is_err());
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(rig.world.lock().unwrap().disconnected.is_empty());

    let error = rig.read_as(STRANGER, "/org/inputshare/gatt/hid/map").await.unwrap_err();
    assert!(error.to_string().contains("NotAuthorized"), "{error}");
    rig.wait("expulsão", |r| r.world.lock().unwrap().disconnected.contains(&STRANGER.to_owned()))
        .await;
    assert!(!rig.status().is_ready());
}

#[tokio::test]
async fn survives_a_bluetoothd_restart() {
    let rig = Rig::paired().await;
    rig.set_link(Some(true)).await;
    rig.subscribe().await;
    rig.wait("pronto", |r| r.status().is_ready()).await;

    *rig.world.lock().unwrap() = World::default();
    rig.links.lock().unwrap().clear();
    rig.bluez.release_name("org.bluez").await.unwrap();
    rig.wait("indisponível", |r| !r.status().is_ready()).await;
    rig.bluez.request_name("org.bluez").await.unwrap();
    rig.wait("novo registro", |r| r.world.lock().unwrap().application.is_some()).await;
    rig.wait("anúncio", |r| r.advert_is_discoverable() == Some(false)).await;

    rig.send(Command::Shutdown);
    rig.wait("limpeza", |r| {
        let world = r.world.lock().unwrap();
        world.application.is_none() && world.adverts.is_empty()
    })
    .await;
}
