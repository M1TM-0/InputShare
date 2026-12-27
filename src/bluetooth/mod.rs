//! Comunicação com o BlueZ: estado, conexão, pareamento e envio dos relatórios.
//!
//! O gerenciador trabalha por reconciliação: qualquer sinal relevante leva a uma
//! releitura do estado real do BlueZ, e só então se decide o que fazer. Assim,
//! reinícios do serviço, suspensão e troca de adaptador seguem o mesmo caminho.

pub mod gatt;
pub mod pairing;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot, watch,
    },
    time::{Instant, sleep_until, timeout},
};
use tracing::{debug, info, warn};
use zbus::{
    Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
    fdo::ManagedObjects, message::Type,
};

use crate::{
    config::{AuthorizedDevice, Config},
    metrics::Metrics,
    outbox::{Next, Outbox, Report},
    sys::{self, LeLink},
};
use gatt::{Access, GattEvent, Shared, lock};
use pairing::{ActiveAdvert, AdvertKind, AgentEvent, Confirmation};

pub const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const LE_BEARER: &str = "org.bluez.Bearer.LE1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

const PAIRING_WINDOW: Duration = Duration::from_secs(180);
/// Prazo para um tablet recém-conectado criptografar o enlace e ativar o teclado.
const SETUP_WINDOW: Duration = Duration::from_secs(15);
const REPEATED_PAIRING_DELAY: Duration = Duration::from_secs(3);
const SEND_TIMEOUT: Duration = Duration::from_secs(1);

// --- Estado publicado ---------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterInfo {
    /// `hci0`, `hci1`...
    pub id: String,
    pub name: String,
    pub address: String,
    pub powered: bool,
    /// Por que o adaptador não serve, se for o caso.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDevice {
    pub address: String,
    pub name: String,
    pub icon: String,
    pub paired: bool,
    pub connected: bool,
    /// Pode controlar e receber eventos deste computador.
    pub authorized: bool,
    /// Presente apenas enquanto o aparelho é visto por uma busca.
    pub rssi: Option<i16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub address: String,
    pub name: String,
    pub encrypted: bool,
    pub subscribed: bool,
    /// O rádio está demorando a ponto de o cursor parecer travado.
    #[serde(default)]
    pub slow: bool,
    /// Intervalo de conexão negociado, informado pelo BlueZ.
    pub interval_us: Option<u32>,
}

impl Host {
    pub fn is_ready(&self) -> bool {
        self.encrypted && self.subscribed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequest {
    pub name: String,
    /// Seis dígitos, para comparar com a tela do tablet.
    pub passkey: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtStatus {
    pub service_available: bool,
    pub adapter: Option<AdapterInfo>,
    pub adapters: Vec<AdapterInfo>,
    pub devices: Vec<RemoteDevice>,
    /// Aguardando o tablet autorizado se conectar.
    pub advertising: bool,
    pub scanning: bool,
    pub pairing: bool,
    pub pairing_request: Option<PairingRequest>,
    pub host: Option<Host>,
    pub problem: Option<String>,
}

impl BtStatus {
    pub fn is_ready(&self) -> bool {
        self.host.as_ref().is_some_and(Host::is_ready)
    }
}

#[derive(Debug)]
pub enum Command {
    Connect,
    Disconnect,
    Pair(bool),
    ConfirmPairing(bool),
    Scan(Duration),
    /// Apaga o pareamento no BlueZ.
    Remove(String, oneshot::Sender<Result<(), String>>),
    Config(Arc<Config>),
    /// O tablet está sendo controlado: mede o enlace e detecta travamentos.
    Active(bool),
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtEvent {
    /// Pareamento confirmado: deve entrar na lista de autorizados.
    Authorized(AuthorizedDevice),
    /// O tablet parou de responder.
    Stalled,
    Suspending,
    Problem(String),
}

// --- Envio --------------------------------------------------------------------

/// Estado do enlace consultado a cada envio.
#[derive(Debug)]
pub struct Link {
    open: AtomicBool,
    gap_us: AtomicU64,
}

impl Default for Link {
    fn default() -> Self {
        Self { open: AtomicBool::new(false), gap_us: AtomicU64::new(4000) }
    }
}

impl Link {
    /// Enlace sempre aberto, para medir o desempenho sem um tablet.
    pub fn opened() -> Self {
        Self { open: AtomicBool::new(true), ..Self::default() }
    }

    pub fn gap(&self) -> Duration {
        Duration::from_micros(self.gap_us.load(Relaxed))
    }

    /// Dois ou três relatórios de movimento por evento de conexão bastam: mais do
    /// que isso só alonga a fila do rádio.
    ///
    /// Nem sempre o BlueZ informa o intervalo. A ida e volta medida leva cerca de
    /// dois intervalos e ainda cresce quando há fila, então também serve de freio.
    fn tune(&self, minimum_ms: u32, interval_us: Option<u32>, round_trip: Option<Duration>) {
        let measured = round_trip.map_or(0, |r| r.as_micros() as u64 / 6);
        let wanted = interval_us.map_or(measured, |interval| interval as u64 / 2);
        self.gap_us.store((minimum_ms as u64 * 1000).max(wanted.min(25_000)), Relaxed);
    }
}

/// Qualidade do rádio com o tablet atual, a partir das idas e voltas medidas.
#[derive(Debug, Default)]
struct Quality {
    /// Média móvel, para que um pico isolado não mude nada.
    round_trip: Option<Duration>,
    samples: u32,
    slow: bool,
    warned: bool,
}

impl Quality {
    const SLOW: Duration = Duration::from_millis(50);
    const RECOVERED: Duration = Duration::from_millis(40);

    /// Devolve `true` quando a classificação do enlace muda.
    fn record(&mut self, sample: Duration) -> bool {
        let average = self.round_trip.map_or(sample, |before| (before * 3 + sample) / 4);
        self.round_trip = Some(average);
        self.samples += 1;
        let limit = if self.slow { Self::RECOVERED } else { Self::SLOW };
        let slow = self.samples >= 5 && average > limit;
        std::mem::replace(&mut self.slow, slow) != slow
    }
}

/// Entrega um relatório ao BlueZ.
///
/// O sinal é endereçado (*unicast*): um sinal comum no barramento do sistema
/// poderia ser lido por qualquer processo da máquina, o que exporia a digitação.
async fn notify(conn: &Connection, destination: &str, report: &Report) -> zbus::Result<()> {
    let path = match report {
        Report::Keyboard(_) => gatt::KEYBOARD_INPUT,
        Report::Mouse(_) => gatt::MOUSE_INPUT,
        Report::Consumer(_) => gatt::CONSUMER_INPUT,
    };
    let changed = HashMap::from([("Value", Variant::from(report.bytes()))]);
    let invalidated: &[&str] = &[];
    conn.emit_signal(
        Some(destination),
        path,
        PROPERTIES,
        "PropertiesChanged",
        &(CHARACTERISTIC, changed, invalidated),
    )
    .await
}

/// Consome a fila de saída até o fim do programa.
///
/// `destination` é o BlueZ; apenas a medição de desempenho usa outro.
pub async fn pump(
    conn: Connection,
    destination: &str,
    outbox: Arc<Outbox>,
    link: Arc<Link>,
    metrics: Arc<Metrics>,
    events: UnboundedSender<BtEvent>,
) {
    let mut last_motion: Option<std::time::Instant> = None;
    loop {
        let gap = link.gap();
        match outbox.next(std::time::Instant::now(), gap) {
            Next::Empty => outbox.notify.notified().await,
            Next::WaitUntil(slot) => {
                tokio::select! {
                    _ = sleep_until(slot.into()) => {}
                    _ = outbox.notify.notified() => {}
                }
            }
            Next::Send { report, queued_at, motion } => {
                if !link.open.load(Relaxed) {
                    metrics.dropped.fetch_add(1, Relaxed);
                    continue;
                }
                // O agrupamento é uma espera escolhida, contada separadamente.
                let mut eligible = queued_at;
                if motion {
                    if let Some(slot) = last_motion.map(|t| t + gap) {
                        eligible = eligible.max(slot.min(std::time::Instant::now()));
                    }
                    metrics.pacing.record(eligible - queued_at);
                    last_motion = Some(std::time::Instant::now());
                }
                match timeout(SEND_TIMEOUT, notify(&conn, destination, &report)).await {
                    Ok(Ok(())) => {
                        metrics.reports.fetch_add(1, Relaxed);
                        metrics.dispatch.record(eligible.elapsed());
                    }
                    failure => {
                        warn!("falha ao entregar um relatório ao BlueZ: {failure:?}");
                        metrics.dropped.fetch_add(1, Relaxed);
                        link.open.store(false, Relaxed);
                        let _ = events.send(BtEvent::Stalled);
                    }
                }
            }
        }
    }
}

// --- Leitura do BlueZ ---------------------------------------------------------

pub(crate) async fn get_property<T>(
    conn: &Connection,
    path: &str,
    interface: &str,
    name: &str,
) -> zbus::Result<T>
where
    T: TryFrom<OwnedVariant>,
{
    let reply =
        conn.call_method(Some(BLUEZ), path, Some(PROPERTIES), "Get", &(interface, name)).await?;
    let value: OwnedVariant = reply.body().deserialize()?;
    value.try_into().map_err(|_| zbus::Error::IncorrectType)
}

async fn set_property(
    conn: &Connection,
    path: &str,
    interface: &str,
    name: &str,
    value: bool,
) -> zbus::Result<()> {
    conn.call_method(
        Some(BLUEZ),
        path,
        Some(PROPERTIES),
        "Set",
        &(interface, name, Variant::from(value)),
    )
    .await?;
    Ok(())
}

type Properties = HashMap<String, OwnedVariant>;

fn property<T: TryFrom<OwnedVariant>>(properties: &Properties, name: &str) -> Option<T> {
    properties.get(name)?.clone().try_into().ok()
}

#[derive(Debug, Clone)]
struct Adapter {
    path: String,
    info: AdapterInfo,
    discoverable: bool,
    pairable: bool,
}

#[derive(Debug, Clone)]
struct Device {
    path: OwnedObjectPath,
    adapter: String,
    info: RemoteDevice,
    interval_us: Option<u32>,
    /// Característica legível do tablet usada para medir a ida e volta.
    probe: Option<String>,
}

#[derive(Debug, Default)]
struct Snapshot {
    adapters: Vec<Adapter>,
    devices: Vec<Device>,
}

impl Snapshot {
    async fn read(conn: &Connection) -> zbus::Result<Self> {
        let reply = conn
            .call_method(
                Some(BLUEZ),
                "/",
                Some("org.freedesktop.DBus.ObjectManager"),
                "GetManagedObjects",
                &(),
            )
            .await?;
        let objects: ManagedObjects = reply.body().deserialize()?;
        Ok(Self::parse(&objects))
    }

    fn parse(objects: &ManagedObjects) -> Self {
        let mut snapshot = Self::default();
        for (path, interfaces) in objects {
            if let Some(p) = interfaces.get(ADAPTER) {
                let roles: Vec<String> = property(p, "Roles").unwrap_or_default();
                let peripheral = roles.iter().any(|r| r.contains("peripheral"));
                let advertises =
                    interfaces.get("org.bluez.LEAdvertisingManager1").is_some_and(|m| {
                        let count = |name| property::<u8>(m, name).unwrap_or(0) as u32;
                        count("SupportedInstances") + count("ActiveInstances") > 0
                    });
                let gatt = interfaces.contains_key("org.bluez.GattManager1");
                let powered = property(p, "Powered").unwrap_or(false);
                // Desligado, o adaptador não informa seus recursos.
                let problem = match (peripheral, advertises, gatt) {
                    _ if !powered => None,
                    (false, ..) => Some("não suporta o papel de periférico Bluetooth LE"),
                    (_, false, _) => Some("não suporta anúncios Bluetooth LE"),
                    (.., false) => Some("o BlueZ não oferece um servidor GATT"),
                    _ => None,
                };
                snapshot.adapters.push(Adapter {
                    path: path.to_string(),
                    info: AdapterInfo {
                        id: path.as_str().rsplit('/').next().unwrap_or_default().to_owned(),
                        name: property(p, "Alias").unwrap_or_default(),
                        address: property(p, "Address").unwrap_or_default(),
                        powered,
                        problem: problem.map(str::to_owned),
                    },
                    discoverable: property(p, "Discoverable").unwrap_or(false),
                    pairable: property(p, "Pairable").unwrap_or(false),
                });
            }
            if let Some(p) = interfaces.get(DEVICE) {
                let address: String = property(p, "Address").unwrap_or_default();
                snapshot.devices.push(Device {
                    path: path.clone(),
                    adapter: property::<OwnedObjectPath>(p, "Adapter")
                        .map(|a| a.to_string())
                        .unwrap_or_default(),
                    info: RemoteDevice {
                        name: property(p, "Alias").unwrap_or_else(|| address.clone()),
                        address,
                        icon: property(p, "Icon").unwrap_or_default(),
                        paired: property(p, "Paired").unwrap_or(false),
                        connected: property(p, "Connected").unwrap_or(false),
                        authorized: false,
                        rssi: property(p, "RSSI"),
                    },
                    interval_us: interfaces.get(LE_BEARER).and_then(|b| property(b, "Interval")),
                    probe: find_probe(objects, path.as_str()),
                });
            }
        }
        snapshot.adapters.sort_by(|a, b| a.path.cmp(&b.path));
        snapshot.devices.sort_by(|a, b| {
            let key = |d: &Device| (!d.info.paired, d.info.name.clone(), d.info.address.clone());
            key(a).cmp(&key(b))
        });
        snapshot
    }

    /// O adaptador pedido na configuração, ou o melhor disponível.
    fn choose(&self, wanted: &str) -> Option<&Adapter> {
        if !wanted.is_empty() {
            return self.adapters.iter().find(|a| a.info.id == wanted);
        }
        self.adapters.iter().min_by_key(|a| (a.info.problem.is_some(), !a.info.powered))
    }
}

/// Nome do dispositivo (0x2A00): todo Android o expõe e qualquer um pode lê-lo.
fn find_probe(objects: &ManagedObjects, device: &str) -> Option<String> {
    objects.iter().find_map(|(path, interfaces)| {
        let properties = interfaces.get(CHARACTERISTIC)?;
        let below = path.as_str().strip_prefix(device)?.starts_with('/');
        let uuid: String = property(properties, "UUID")?;
        let flags: Vec<String> = property(properties, "Flags")?;
        (below && uuid.starts_with("00002a00-") && flags.iter().any(|f| f == "read"))
            .then(|| path.to_string())
    })
}

// --- Gerenciador --------------------------------------------------------------

/// Como descobrir os enlaces LE; substituível nos testes.
pub type LinkSource = Box<dyn Fn(u16) -> Vec<LeLink> + Send + Sync>;

pub struct Manager {
    conn: Connection,
    config: Arc<Config>,
    shared: Shared,
    link: Arc<Link>,
    links: LinkSource,
    metrics: Arc<Metrics>,
    status: watch::Sender<BtStatus>,
    events: UnboundedSender<BtEvent>,
    commands: UnboundedReceiver<Command>,
    gatt_events: UnboundedReceiver<GattEvent>,
    agent_sender: UnboundedSender<AgentEvent>,
    agent_events: UnboundedReceiver<AgentEvent>,

    /// Deseja-se um tablet conectado (o usuário pode ter pedido para desconectar).
    enabled: bool,
    registered: Option<String>,
    advert: Option<ActiveAdvert>,
    advert_sequence: u32,
    advert_retry: Option<Instant>,
    pairing: Option<Pairing>,
    scan_until: Option<Instant>,
    denied: HashSet<OwnedObjectPath>,
    host: Option<Device>,
    host_since: Option<Instant>,
    /// O enlace já foi reiniciado uma vez por não ficar pronto.
    reconnected: bool,
    encrypted: bool,
    snapshot: Snapshot,
    /// Quando reler o estado do BlueZ.
    dirty: Option<Instant>,
    problem: Option<String>,
    active: bool,
    probe: Probe,
    quality: Quality,
}

struct Pairing {
    until: Instant,
    request: Option<Confirmation>,
    confirmed: Option<(OwnedObjectPath, Instant)>,
    /// Propriedades do adaptador a restaurar ao final: (nome, valor original).
    restore: Vec<(&'static str, bool)>,
    adapter: String,
}

#[derive(Default)]
struct Probe {
    running: Option<Instant>,
    succeeded: bool,
    next: Option<Instant>,
}

pub struct Handle {
    pub commands: UnboundedSender<Command>,
    pub status: watch::Receiver<BtStatus>,
    pub events: UnboundedReceiver<BtEvent>,
    pub events_sender: UnboundedSender<BtEvent>,
    pub link: Arc<Link>,
}

/// Prepara o gerenciador; `run` precisa ser executado em seguida.
pub async fn create(
    conn: Connection,
    config: Arc<Config>,
    metrics: Arc<Metrics>,
    links: Option<LinkSource>,
) -> zbus::Result<(Manager, Handle)> {
    let (status, status_receiver) = watch::channel(BtStatus::default());
    let (events_sender, events) = unbounded_channel();
    let (commands_sender, commands) = unbounded_channel();
    let (gatt_sender, gatt_events) = unbounded_channel();
    let (agent_sender, agent_events) = unbounded_channel();
    let access = Access { authorized: authorized_set(&config), ..Access::default() };
    let shared = Shared {
        access: Arc::new(Mutex::new(access)),
        subscriptions: Arc::default(),
        events: gatt_sender,
    };
    gatt::serve(&conn, &shared).await?;
    let link = Arc::<Link>::default();
    let handle = Handle {
        commands: commands_sender,
        status: status_receiver,
        events,
        events_sender: events_sender.clone(),
        link: link.clone(),
    };
    let links = links.unwrap_or_else(|| {
        Box::new(|adapter| {
            sys::le_links(adapter).unwrap_or_else(|e| {
                debug!("não foi possível listar os enlaces LE: {e}");
                Vec::new()
            })
        })
    });
    let manager = Manager {
        conn,
        enabled: config.bluetooth.auto_reconnect,
        config,
        shared,
        link,
        links,
        metrics,
        status,
        events: events_sender,
        commands,
        gatt_events,
        agent_sender,
        agent_events,
        registered: None,
        advert: None,
        advert_sequence: 0,
        advert_retry: None,
        pairing: None,
        scan_until: None,
        denied: HashSet::new(),
        host: None,
        host_since: None,
        reconnected: false,
        encrypted: false,
        snapshot: Snapshot::default(),
        dirty: None,
        problem: None,
        active: false,
        probe: Probe::default(),
        quality: Quality::default(),
    };
    Ok((manager, handle))
}

/// Situação dos adaptadores sem registrar nada no BlueZ, para diagnóstico.
pub async fn inspect() -> BtStatus {
    let snapshot = async { Snapshot::read(&Connection::system().await?).await }.await;
    match snapshot {
        Ok(snapshot) => BtStatus {
            service_available: true,
            adapters: snapshot.adapters.into_iter().map(|a| a.info).collect(),
            ..BtStatus::default()
        },
        Err(_) => BtStatus::default(),
    }
}

fn authorized_set(config: &Config) -> HashSet<String> {
    config.bluetooth.authorized.iter().map(|d| d.address.to_ascii_uppercase()).collect()
}

async fn signals(conn: &Connection, rule: &str) -> zbus::Result<MessageStream> {
    let rule = MatchRule::try_from(rule)?;
    MessageStream::for_match_rule(rule, conn, std::num::NonZeroUsize::new(512)).await
}

impl Manager {
    /// Executa até o comando de encerramento ou a perda do barramento D-Bus.
    pub async fn run(mut self) -> zbus::Result<()> {
        let mut bluez = signals(&self.conn, "type='signal',sender='org.bluez'").await?;
        let mut owner = signals(
            &self.conn,
            "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.bluez'",
        )
        .await?;
        let mut sleep = signals(
            &self.conn,
            "type='signal',sender='org.freedesktop.login1',member='PrepareForSleep'",
        )
        .await?;
        let (probe_sender, mut probe_results) = unbounded_channel();
        self.reconcile().await;
        loop {
            let wake = [
                self.dirty,
                self.pairing.as_ref().map(|p| p.until),
                self.scan_until,
                self.advert_retry,
                self.probe.next,
            ]
            .into_iter()
            .flatten()
            .min();
            tokio::select! {
                command = self.commands.recv() => match command {
                    None | Some(Command::Shutdown) => break,
                    Some(command) => self.command(command).await,
                },
                message = bluez.next() => match message {
                    Some(Ok(message)) => self.on_signal(&message),
                    Some(Err(e)) => debug!("sinal inválido: {e}"),
                    None => return Err(zbus::Error::Failure("conexão D-Bus encerrada".into())),
                },
                Some(_) = owner.next() => {
                    info!("o serviço Bluetooth do sistema mudou de estado");
                    self.forget_registrations().await;
                    self.touch(Duration::from_millis(300));
                },
                Some(Ok(message)) = sleep.next() => {
                    if message.body().deserialize::<bool>().unwrap_or(false) {
                        let _ = self.events.send(BtEvent::Suspending);
                    } else {
                        self.touch(Duration::from_millis(500));
                    }
                },
                Some(event) = self.gatt_events.recv() => {
                    if let GattEvent::Denied(path) = event {
                        self.denied.insert(path);
                    }
                    self.touch(Duration::ZERO);
                },
                Some(event) = self.agent_events.recv() => self.on_agent(event),
                Some(result) = probe_results.recv() => self.on_probe(result),
                _ = sleep_until(wake.unwrap_or_else(far_future)), if wake.is_some() => {
                    self.on_timer(&probe_sender).await;
                }
            }
        }
        self.teardown().await;
        Ok(())
    }

    fn touch(&mut self, delay: Duration) {
        let at = Instant::now() + delay;
        self.dirty = Some(self.dirty.map_or(at, |d| d.min(at)));
    }

    fn on_signal(&mut self, message: &Message) {
        if message.message_type() != Type::Signal {
            return;
        }
        let header = message.header();
        let member = header.member().map(|m| m.as_str()).unwrap_or_default();
        match member {
            "PropertiesChanged" => {
                let body = message.body();
                let Ok((interface, changed, _)) =
                    body.deserialize::<(String, Properties, Vec<String>)>()
                else {
                    return;
                };
                if ![ADAPTER, DEVICE, LE_BEARER].contains(&interface.as_str()) {
                    return;
                }
                // Intensidade de sinal e afins mudam muito durante uma busca.
                const URGENT: &[&str] =
                    &["Connected", "Paired", "Bonded", "Powered", "Interval", "Address", "Role"];
                let urgent = changed.keys().any(|k| URGENT.contains(&k.as_str()));
                self.touch(if urgent { Duration::ZERO } else { Duration::from_millis(400) });
            }
            "InterfacesAdded" | "InterfacesRemoved" => self.touch(Duration::from_millis(100)),
            _ => {}
        }
    }

    async fn on_timer(&mut self, probe_sender: &UnboundedSender<Option<Duration>>) {
        let now = Instant::now();
        let due = |at: Option<Instant>| at.is_some_and(|t| t <= now);
        if due(self.pairing.as_ref().map(|p| p.until)) {
            self.problem = Some("o tempo para parear terminou".into());
            self.finish_pairing().await;
            self.touch(Duration::ZERO);
        }
        if due(self.scan_until) {
            self.stop_scan().await;
            self.touch(Duration::ZERO);
        }
        if due(self.advert_retry) {
            self.advert_retry = None;
            self.touch(Duration::ZERO);
        }
        if due(self.probe.next) {
            self.run_probe(probe_sender);
        }
        if due(self.dirty) {
            self.reconcile().await;
        }
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::Connect => {
                self.enabled = true;
                self.problem = None;
                self.advert_retry = None;
            }
            Command::Disconnect => {
                self.enabled = false;
                self.finish_pairing().await;
                if let Some(host) = &self.host {
                    self.disconnect(host.path.as_str()).await;
                }
            }
            Command::Pair(true) => self.start_pairing().await,
            Command::Pair(false) => self.finish_pairing().await,
            Command::ConfirmPairing(accepted) => self.confirm(accepted),
            Command::Scan(duration) => self.start_scan(duration).await,
            Command::Remove(address, reply) => {
                let _ = reply.send(self.remove(&address).await);
            }
            Command::Config(config) => {
                if config.bluetooth.auto_reconnect && !self.config.bluetooth.auto_reconnect {
                    self.enabled = true;
                }
                lock(&self.shared.access).authorized = authorized_set(&config);
                self.config = config;
            }
            Command::Active(active) => {
                self.active = active;
                if active {
                    self.touch(Duration::ZERO);
                }
                self.probe = Probe {
                    next: active.then(|| Instant::now() + Duration::from_millis(500)),
                    ..Probe::default()
                };
                return;
            }
            Command::Shutdown => return,
        }
        self.reconcile().await;
    }

    // --- Reconciliação ----------------------------------------------------------

    async fn reconcile(&mut self) {
        self.dirty = None;
        match Snapshot::read(&self.conn).await {
            Ok(snapshot) => self.snapshot = snapshot,
            Err(e) => {
                debug!("BlueZ indisponível: {e}");
                self.snapshot = Snapshot::default();
                self.registered = None;
                self.advert = None;
                self.set_host(None);
                self.status.send_replace(BtStatus {
                    problem: Some("o serviço Bluetooth do sistema não está em execução".into()),
                    ..BtStatus::default()
                });
                return;
            }
        }
        let adapter = self.snapshot.choose(&self.config.bluetooth.adapter).cloned();
        self.reconcile_registration(adapter.as_ref()).await;
        self.reconcile_pairing().await;
        self.reconcile_host(adapter.as_ref()).await;
        self.reconcile_advert(adapter.as_ref()).await;
        self.publish(adapter.as_ref());
    }

    async fn reconcile_registration(&mut self, adapter: Option<&Adapter>) {
        let wanted =
            adapter.filter(|a| a.info.powered && a.info.problem.is_none()).map(|a| a.path.as_str());
        if let Some(old) = self.registered.clone() {
            // Desligar o adaptador não desfaz o registro; removê-lo, sim.
            let present = self.snapshot.adapters.iter().any(|a| a.path == old);
            if present && adapter.is_some_and(|a| a.path == old) {
                return;
            }
            self.stop_advert().await;
            if present {
                let _ = gatt::unregister(&self.conn, &old).await;
            }
            self.registered = None;
            lock(&self.shared.subscriptions).clear();
        }
        let Some(path) = wanted else { return };
        match gatt::register(&self.conn, path).await {
            Ok(()) => {
                info!(adaptador = path, "serviço HID registrado no BlueZ");
                self.registered = Some(path.to_owned());
            }
            Err(e) => {
                self.report(format!("o BlueZ recusou o serviço de teclado: {e}"));
                self.touch(Duration::from_secs(10));
            }
        }
    }

    /// Conclui o pareamento quando o BlueZ confirma o dispositivo que o usuário aceitou.
    async fn reconcile_pairing(&mut self) {
        let Some((confirmed, at)) = self.pairing.as_ref().and_then(|p| p.confirmed.clone()) else {
            return;
        };
        let devices = &self.snapshot.devices;
        let device = if let Some(same) = devices.iter().find(|d| d.path == confirmed) {
            Some(same).filter(|d| d.info.paired)
        } else {
            // O objeto foi substituído ao se conhecer o endereço real do tablet.
            let access = lock(&self.shared.access);
            devices.iter().find(|d| {
                d.info.paired
                    && d.info.connected
                    && !access.previously_paired.contains(&d.info.address)
            })
        };
        let Some(device) = device.cloned() else { return };
        // Quem já era pareado aparece assim desde o início: dá tempo de o BlueZ
        // receber a confirmação e concluir o novo pareamento antes de seguir.
        let repeated = lock(&self.shared.access).previously_paired.contains(&device.info.address);
        if repeated && at.elapsed() < REPEATED_PAIRING_DELAY {
            self.touch(Duration::from_millis(500));
            return;
        }
        info!("pareamento concluído");
        lock(&self.shared.access).authorized.insert(device.info.address.clone());
        if let Err(e) =
            set_property(&self.conn, device.path.as_str(), DEVICE, "Trusted", true).await
        {
            debug!("não foi possível marcar como confiável: {e}");
        }
        let _ = self.events.send(BtEvent::Authorized(AuthorizedDevice {
            address: device.info.address.clone(),
            name: device.info.name.clone(),
        }));
        self.denied.remove(&device.path);
        self.enabled = true;
        self.problem = None;
        self.finish_pairing().await;
    }

    async fn reconcile_host(&mut self, adapter: Option<&Adapter>) {
        for path in std::mem::take(&mut self.denied) {
            warn!("desconectando um dispositivo não autorizado que tentou usar o teclado");
            self.report("um dispositivo não autorizado tentou usar o teclado e foi desconectado");
            self.disconnect(path.as_str()).await;
        }
        let links = adapter
            .and_then(|a| a.info.id.strip_prefix("hci")?.parse().ok())
            .map(|index| (self.links)(index))
            .unwrap_or_default();
        let link_of = |address: &str| links.iter().find(|l| l.address == address);
        let mut candidates: Vec<Device> = {
            let access = lock(&self.shared.access);
            self.snapshot
                .devices
                .iter()
                .filter(|d| access.authorized.contains(&d.info.address))
                .filter(|d| adapter.is_some_and(|a| a.path == d.adapter))
                .filter(|d| link_of(&d.info.address).is_some())
                .cloned()
                .collect()
        };
        // Um tablet por vez: quem já estava conectado tem preferência.
        let current = self.host.as_ref().map(|h| h.path.clone());
        candidates.sort_by_key(|d| Some(&d.path) != current.as_ref());
        for extra in candidates.iter().skip(1) {
            info!("outro tablet autorizado conectou; mantendo apenas o atual");
            self.disconnect(extra.path.as_str()).await;
        }
        let host = candidates.into_iter().next();
        let encrypted =
            host.as_ref().and_then(|h| link_of(&h.info.address)).is_some_and(|l| l.encrypted);
        let had_host = self.host.is_some();
        if had_host && host.is_none() && !self.config.bluetooth.auto_reconnect {
            self.enabled = false;
        }
        // Perdeu a autorização com o enlace aberto.
        if let Some(old) = &self.host
            && host.as_ref().map(|h| &h.path) != Some(&old.path)
            && !lock(&self.shared.access).authorized.contains(&old.info.address)
        {
            self.disconnect(old.path.as_str()).await;
        }
        self.set_host(host);
        let ready = self.host.is_some() && encrypted && self.shared.is_subscribed();
        self.link.open.store(ready, Relaxed);
        if let (Some(host), Some(since)) = (&self.host, self.host_since) {
            self.link.tune(
                self.config.bluetooth.report_interval_ms,
                host.interval_us,
                self.quality.round_trip,
            );
            if ready {
                self.problem = None;
                self.reconnected = false;
            } else if since.elapsed() < SETUP_WINDOW {
                // A criptografia do enlace não gera sinal no D-Bus.
                self.touch(Duration::from_millis(100));
            } else if !self.reconnected {
                // Uma nova conexão faz o Android refazer a ativação do teclado.
                info!("o tablet não ativou o teclado; reiniciando o enlace");
                self.reconnected = true;
                let path = host.path.clone();
                self.disconnect(path.as_str()).await;
                self.touch(Duration::from_secs(1));
            } else if self.problem.is_none() {
                self.report(
                    "o tablet conectou, mas não ativou o teclado; \
                     remova o pareamento nos dois aparelhos e pareie novamente",
                );
            }
        }
        self.encrypted = encrypted;
    }

    fn set_host(&mut self, host: Option<Device>) {
        let same = |a: &Device, b: &Device| a.path == b.path;
        let unchanged = match (&self.host, &host) {
            (Some(a), Some(b)) => same(a, b),
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            self.host_since = host.as_ref().map(|_| Instant::now());
            self.probe.running = None;
            self.probe.succeeded = false;
            self.quality = Quality::default();
        }
        if host.is_none() {
            self.link.open.store(false, Relaxed);
            self.encrypted = false;
        }
        self.host = host;
    }

    async fn reconcile_advert(&mut self, adapter: Option<&Adapter>) {
        let powered = adapter.is_some_and(|a| a.info.powered) && self.registered.is_some();
        let has_authorized = !lock(&self.shared.access).authorized.is_empty();
        let wanted = if !powered {
            None
        } else if self.pairing.is_some() {
            Some(AdvertKind::Pairing)
        } else {
            (self.enabled && self.host.is_none() && has_authorized).then_some(AdvertKind::Reconnect)
        };
        if self.advert.as_ref().map(|a| a.kind) == wanted {
            return;
        }
        self.stop_advert().await;
        let (Some(kind), Some(adapter)) = (wanted, adapter) else { return };
        if self.advert_retry.is_some() {
            return;
        }
        self.advert_sequence += 1;
        match ActiveAdvert::start(
            &self.conn,
            &adapter.path,
            &adapter.info.name,
            kind,
            self.advert_sequence,
        )
        .await
        {
            Ok(advert) => {
                debug!(?kind, "anúncio BLE ativo");
                self.advert = Some(advert);
            }
            Err(e) => {
                self.report(format!("não foi possível anunciar o teclado: {e}"));
                self.advert_retry = Some(Instant::now() + Duration::from_secs(5));
            }
        }
    }

    fn publish(&mut self, adapter: Option<&Adapter>) {
        let access = lock(&self.shared.access);
        let mut devices: Vec<RemoteDevice> = self
            .snapshot
            .devices
            .iter()
            .filter(|d| adapter.is_some_and(|a| a.path == d.adapter))
            .map(|d| RemoteDevice {
                authorized: access.authorized.contains(&d.info.address),
                ..d.info.clone()
            })
            .collect();
        drop(access);
        // Autorizados que o BlueZ não conhece mais precisam poder ser removidos.
        for device in &self.config.bluetooth.authorized {
            if !devices.iter().any(|d| d.address.eq_ignore_ascii_case(&device.address)) {
                devices.push(RemoteDevice {
                    address: device.address.clone(),
                    name: device.name.clone(),
                    authorized: true,
                    ..RemoteDevice::default()
                });
            }
        }
        let problem = match adapter {
            None if self.config.bluetooth.adapter.is_empty() => {
                Some("nenhum adaptador Bluetooth encontrado".to_owned())
            }
            None => Some("o adaptador Bluetooth configurado não foi encontrado".to_owned()),
            Some(a) if !a.info.powered => Some("o adaptador Bluetooth está desligado".to_owned()),
            Some(a) => a.info.problem.clone().or_else(|| self.problem.clone()),
        };
        let pairing_request =
            self.pairing.as_ref().and_then(|p| p.request.as_ref()).map(|request| {
                let known = self.snapshot.devices.iter().find(|d| d.path == request.device);
                PairingRequest {
                    name: known.map_or_else(|| "dispositivo".into(), |d| d.info.name.clone()),
                    passkey: format!("{:06}", request.passkey),
                }
            });
        let status = BtStatus {
            service_available: true,
            adapter: adapter.map(|a| a.info.clone()),
            adapters: self.snapshot.adapters.iter().map(|a| a.info.clone()).collect(),
            devices,
            advertising: self.advert.is_some(),
            scanning: self.scan_until.is_some(),
            pairing: self.pairing.is_some(),
            pairing_request,
            host: self.host.as_ref().map(|h| Host {
                address: h.info.address.clone(),
                name: h.info.name.clone(),
                encrypted: self.encrypted,
                subscribed: self.shared.is_subscribed(),
                slow: self.quality.slow,
                interval_us: h.interval_us,
            }),
            problem,
        };
        self.status.send_if_modified(|current| {
            let changed = *current != status;
            if changed {
                *current = status;
            }
            changed
        });
    }

    fn report(&mut self, problem: impl Into<String>) {
        let problem = problem.into();
        if self.problem.as_ref() != Some(&problem) {
            warn!("{problem}");
            let _ = self.events.send(BtEvent::Problem(problem.clone()));
            self.problem = Some(problem);
        }
    }

    // --- Ações ------------------------------------------------------------------

    /// Encerra só o enlace LE quando possível: o mesmo aparelho pode estar usando o
    /// Bluetooth clássico para áudio.
    async fn disconnect(&self, path: &str) {
        for interface in [LE_BEARER, DEVICE] {
            match self.conn.call_method(Some(BLUEZ), path, Some(interface), "Disconnect", &()).await
            {
                Ok(_) => return,
                Err(e) => debug!("ao desconectar: {e}"),
            }
        }
    }

    async fn remove(&mut self, address: &str) -> Result<(), String> {
        let Some(device) =
            self.snapshot.devices.iter().find(|d| d.info.address.eq_ignore_ascii_case(address))
        else {
            return Ok(()); // já não existe no BlueZ
        };
        self.conn
            .call_method(
                Some(BLUEZ),
                device.adapter.as_str(),
                Some(ADAPTER),
                "RemoveDevice",
                &(&device.path,),
            )
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }

    async fn start_scan(&mut self, duration: Duration) {
        let Some(adapter) = self.registered.clone() else { return };
        if self.scan_until.is_none()
            && let Err(e) = self
                .conn
                .call_method(Some(BLUEZ), adapter.as_str(), Some(ADAPTER), "StartDiscovery", &())
                .await
        {
            self.report(format!("não foi possível buscar dispositivos: {e}"));
            return;
        }
        self.scan_until = Some(Instant::now() + duration);
    }

    async fn stop_scan(&mut self) {
        if self.scan_until.take().is_some()
            && let Some(adapter) = &self.registered
        {
            let _ = self
                .conn
                .call_method(Some(BLUEZ), adapter.as_str(), Some(ADAPTER), "StopDiscovery", &())
                .await;
        }
    }

    async fn start_pairing(&mut self) {
        if self.pairing.is_some() {
            return;
        }
        self.problem = None;
        let Some(adapter) =
            self.snapshot.adapters.iter().find(|a| Some(&a.path) == self.registered.as_ref())
        else {
            self.report("o Bluetooth não está pronto para parear");
            return;
        };
        let adapter = adapter.clone();
        if let Err(e) = pairing::register_agent(&self.conn, self.agent_sender.clone()).await {
            self.report(format!("não foi possível iniciar o pareamento: {e}"));
            return;
        }
        // O adaptador visível por Bluetooth clássico faria o Android parear pelo
        // transporte errado; os valores originais voltam em `finish_pairing`.
        let mut restore = Vec::new();
        for (name, current, wanted) in
            [("Discoverable", adapter.discoverable, false), ("Pairable", adapter.pairable, true)]
        {
            if current != wanted
                && set_property(&self.conn, &adapter.path, ADAPTER, name, wanted).await.is_ok()
            {
                restore.push((name, current));
            }
        }
        {
            let mut access = lock(&self.shared.access);
            access.confirmed = None;
            access.previously_paired = self
                .snapshot
                .devices
                .iter()
                .filter(|d| d.info.paired)
                .map(|d| d.info.address.clone())
                .collect();
        }
        self.pairing = Some(Pairing {
            until: Instant::now() + PAIRING_WINDOW,
            request: None,
            confirmed: None,
            restore,
            adapter: adapter.path,
        });
        info!("modo de pareamento ativo por {} s", PAIRING_WINDOW.as_secs());
    }

    async fn finish_pairing(&mut self) {
        let Some(pairing) = self.pairing.take() else { return };
        // Descartar `request` responde "não" ao agente.
        drop(pairing.request);
        pairing::unregister_agent(&self.conn).await;
        for (name, value) in pairing.restore {
            let _ = set_property(&self.conn, &pairing.adapter, ADAPTER, name, value).await;
        }
    }

    fn on_agent(&mut self, event: AgentEvent) {
        let Some(pairing) = &mut self.pairing else { return };
        match event {
            AgentEvent::Confirm(request) => pairing.request = Some(request),
            AgentEvent::Canceled => pairing.request = None,
        }
        self.touch(Duration::ZERO);
    }

    fn confirm(&mut self, accepted: bool) {
        let Some(pairing) = &mut self.pairing else { return };
        let Some(request) = pairing.request.take() else { return };
        if accepted {
            pairing.confirmed = Some((request.device.clone(), Instant::now()));
            lock(&self.shared.access).confirmed = Some((request.device, std::time::Instant::now()));
        }
        let _ = request.reply.send(accepted);
    }

    async fn stop_advert(&mut self) {
        if let Some(advert) = self.advert.take() {
            advert.stop(&self.conn).await;
        }
    }

    /// O bluetoothd reiniciou: tudo o que estava registrado nele se perdeu.
    async fn forget_registrations(&mut self) {
        self.registered = None;
        self.scan_until = None;
        self.advert_retry = None;
        lock(&self.shared.subscriptions).clear();
        self.stop_advert().await;
        self.finish_pairing().await;
        self.set_host(None);
    }

    async fn teardown(&mut self) {
        self.finish_pairing().await;
        self.stop_scan().await;
        self.stop_advert().await;
        if let Some(adapter) = self.registered.take() {
            let _ = gatt::unregister(&self.conn, &adapter).await;
        }
    }

    // --- Medição do enlace --------------------------------------------------------

    fn run_probe(&mut self, results: &UnboundedSender<Option<Duration>>) {
        self.probe.next = Some(Instant::now() + Duration::from_secs(1));
        if let Some(started) = self.probe.running {
            let limit = Duration::from_millis(self.config.bluetooth.link_timeout_ms as u64);
            // Só conta como travamento se este tablet já respondeu antes.
            if self.probe.succeeded && started.elapsed() >= limit {
                self.probe = Probe::default();
                self.report("o tablet parou de responder");
                let _ = self.events.send(BtEvent::Stalled);
            }
            return;
        }
        let Some(path) = self.host.as_ref().and_then(|h| h.probe.clone()) else { return };
        self.probe.running = Some(Instant::now());
        let (conn, results) = (self.conn.clone(), results.clone());
        tokio::spawn(async move {
            let started = Instant::now();
            let options = HashMap::<&str, Variant<'_>>::new();
            let reply = conn
                .call_method(
                    Some(BLUEZ),
                    path.as_str(),
                    Some(CHARACTERISTIC),
                    "ReadValue",
                    &(options,),
                )
                .await;
            let _ = results.send(reply.is_ok().then(|| started.elapsed()));
        });
    }

    fn on_probe(&mut self, result: Option<Duration>) {
        self.probe.running = None;
        if let Some(round_trip) = result
            && self.active
        {
            self.probe.succeeded = true;
            self.metrics.round_trip.record(round_trip);
            let changed = self.quality.record(round_trip);
            if let Some(host) = &self.host {
                self.link.tune(
                    self.config.bluetooth.report_interval_ms,
                    host.interval_us,
                    self.quality.round_trip,
                );
            }
            if changed {
                if self.quality.slow && !self.quality.warned {
                    self.quality.warned = true; // um aviso por conexão basta
                    let average = self.quality.round_trip.unwrap_or_default().as_millis();
                    let warning = format!(
                        "o rádio está lento ({average} ms de ida e volta); \
                         veja como melhorar em docs/DESEMPENHO.md"
                    );
                    warn!("{warning}");
                    let _ = self.events.send(BtEvent::Problem(warning));
                }
                self.touch(Duration::ZERO);
            }
        }
    }
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_follows_the_connection_interval() {
        let link = Link::default();
        let gap = |interval, round_trip_ms: Option<u64>| {
            link.tune(4, interval, round_trip_ms.map(Duration::from_millis));
            link.gap().as_micros()
        };
        assert_eq!(gap(None, None), 4000);
        assert_eq!(gap(Some(7500), None), 4000);
        assert_eq!(gap(Some(45_000), Some(12)), 22_500, "o valor informado tem preferência");
        assert_eq!(gap(Some(4_000_000), None), 25_000);
        // Sem o intervalo, vale a ida e volta medida.
        assert_eq!(gap(None, Some(18)), 4000);
        assert_eq!(gap(None, Some(84)), 14_000);
        assert_eq!(gap(None, Some(900)), 25_000);
    }

    #[test]
    fn slow_radio_is_flagged_only_when_sustained() {
        let ms = Duration::from_millis;
        let mut quality = Quality::default();
        for sample in [29, 29, 29, 29, 29, 29, 90, 29, 29] {
            assert!(!quality.record(ms(sample)), "um pico isolado não conta");
        }
        assert!((0..10).any(|_| quality.record(ms(82))));
        assert!(quality.slow);
        assert!(!quality.record(ms(48)), "perto do limite não fica oscilando");
        assert!((0..20).any(|_| quality.record(ms(29))));
        assert!(!quality.slow);
    }

    #[test]
    fn default_adapter_prefers_compatible_and_powered() {
        let adapter = |id: &str, powered, problem: Option<&str>| Adapter {
            path: format!("/org/bluez/{id}"),
            info: AdapterInfo {
                id: id.into(),
                powered,
                problem: problem.map(Into::into),
                ..AdapterInfo::default()
            },
            discoverable: false,
            pairable: true,
        };
        let snapshot = Snapshot {
            adapters: vec![
                adapter("hci0", true, Some("sem LE")),
                adapter("hci1", false, None),
                adapter("hci2", true, None),
            ],
            devices: vec![],
        };
        let chosen = |wanted| snapshot.choose(wanted).map(|a| a.info.id.as_str());
        assert_eq!(chosen(""), Some("hci2"));
        assert_eq!(chosen("hci0"), Some("hci0"));
        assert_eq!(chosen("hci9"), None);
    }
}
