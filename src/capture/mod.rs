//! Captura dos periféricos em uma thread própria.
//!
//! A thread não depende do D-Bus, do Bluetooth nem do runtime assíncrono: o
//! atalho de emergência funciona mesmo que todo o resto esteja travado.
//!
//! Garantias:
//! * nada é lido enquanto não houver um tablet pronto;
//! * com o destino no computador, os dispositivos são apenas observados;
//! * com o destino no tablet, são capturados com `EVIOCGRAB`, que o kernel
//!   desfaz sozinho se o processo terminar por qualquer motivo.

pub mod device;
mod touchpad;

use std::{
    io,
    mem::MaybeUninit,
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

use evdev::{Device, EventType};
use rustix::{
    event::{EventfdFlags, epoll, eventfd},
    fs::inotify,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, info, warn};

use crate::{
    config::Config,
    edge::{EdgeDetector, PointerSource},
    hotkey::KeySet,
    hyprland::Hyprland,
    metrics::Metrics,
    outbox::Outbox,
    router::{Engine, Signal, Target},
};
use device::{DeviceInfo, Kind};
use touchpad::Touchpad;

/// Por que o destino mudou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    User,
    Edge,
    Emergency,
    Disconnected,
    /// O tablet parou de responder ou de receber.
    LinkStalled,
    Suspend,
    NoDevices,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SwitchError {
    #[error("nenhum tablet conectado e pronto")]
    NotReady,
    #[error("solte todas as teclas e botões para concluir a alternância")]
    KeysHeld,
    #[error("nenhum teclado ou mouse pôde ser capturado")]
    NothingGrabbed,
    #[error("alternância cancelada")]
    Cancelled,
}

#[derive(Debug)]
pub enum Command {
    Switch(Target, Reason),
    Toggle,
    /// O tablet está conectado, criptografado e inscrito nos relatórios.
    RemoteReady(bool),
    Config(Arc<Config>),
    Ping,
    Shutdown,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Target(Target, Reason),
    SwitchFailed(SwitchError),
    Devices(Vec<DeviceInfo>),
    Pong,
}

/// Parâmetros substituíveis nos testes.
pub struct Options {
    pub dir: PathBuf,
    pub allow_virtual: bool,
    /// Restringe a captura a estes nós.
    pub only: Option<Vec<PathBuf>>,
    pub pointer: Box<dyn PointerSource + Send>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dir: "/dev/input".into(),
            allow_virtual: false,
            only: None,
            pointer: Box::new(Hyprland::default()),
        }
    }
}

pub struct Capture {
    commands: mpsc::Sender<Command>,
    wake: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub fn spawn(
        options: Options,
        config: Arc<Config>,
        outbox: Arc<Outbox>,
        metrics: Arc<Metrics>,
    ) -> io::Result<(Self, UnboundedReceiver<Event>)> {
        let (commands, receiver) = mpsc::channel();
        let (sender, events) = unbounded_channel();
        let wake = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?);
        let worker_wake = wake.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        // O libinput não pode mudar de thread, então o estado nasce dentro dela.
        let thread = std::thread::Builder::new().name("captura".into()).spawn(move || {
            let engine = Engine::new(config.clone(), outbox, metrics.clone());
            match Worker::new(options, config, engine, metrics, worker_wake, receiver, sender) {
                Ok(mut worker) => {
                    let _ = ready_tx.send(Ok(()));
                    worker.run();
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })?;
        ready_rx.recv().map_err(|_| io::Error::other("a thread de captura não iniciou"))??;
        Ok((Self { commands, wake, thread: Some(thread) }, events))
    }

    pub fn send(&self, command: Command) {
        if self.commands.send(command).is_ok() {
            let _ = rustix::io::write(&self.wake, &1u64.to_ne_bytes());
        }
    }

    /// Encerra a thread; ao retornar, todos os periféricos já foram liberados.
    pub fn shutdown(&mut self) {
        self.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Slot {
    token: u64,
    info: DeviceInfo,
    device: Option<Device>,
    touchpad: Option<Touchpad>,
    held: KeySet,
    /// Última posição absoluta do dedo, para estimar movimento em modo local.
    finger: (Option<i32>, Option<i32>),
}

impl Slot {
    /// `true` quando nenhuma tecla ou botão está pressionado segundo o kernel.
    fn is_released(&self) -> bool {
        let Some(state) = self.device.as_ref().and_then(|d| d.get_key_state().ok()) else {
            return true;
        };
        // Um dedo apoiado no touchpad não é um botão.
        let finger = |code: u16| self.info.kind == Kind::Touchpad && code >= 0x140;
        state.iter().all(|key| finger(key.code()))
    }
}

/// Consequência de um lote de eventos.
#[derive(Default)]
struct Outcome {
    signal: Option<Signal>,
    /// A borda da tela foi atravessada.
    crossed: bool,
}

struct Pending {
    by_edge: bool,
    reason: Reason,
    deadline: Instant,
}

const WAKE: u64 = 0;
const HOTPLUG: u64 = 1;
const FIRST_SLOT: u64 = 2;
/// Tempo máximo esperando o usuário soltar as teclas do atalho.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

struct Worker {
    options: Options,
    config: Arc<Config>,
    engine: Engine,
    metrics: Arc<Metrics>,
    epoll: OwnedFd,
    wake: Arc<OwnedFd>,
    hotplug: OwnedFd,
    commands: mpsc::Receiver<Command>,
    events: UnboundedSender<Event>,
    slots: Vec<Slot>,
    next_token: u64,
    remote_ready: bool,
    pending: Option<Pending>,
    detector: EdgeDetector,
}

impl Worker {
    fn new(
        options: Options,
        config: Arc<Config>,
        engine: Engine,
        metrics: Arc<Metrics>,
        wake: Arc<OwnedFd>,
        commands: mpsc::Receiver<Command>,
        events: UnboundedSender<Event>,
    ) -> io::Result<Self> {
        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        let hotplug =
            inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)?;
        // ATTRIB: o udev ajusta as permissões pouco depois de o nó ser criado.
        inotify::add_watch(
            &hotplug,
            &options.dir,
            inotify::WatchFlags::CREATE | inotify::WatchFlags::ATTRIB | inotify::WatchFlags::DELETE,
        )?;
        epoll::add(&epoll, &wake, epoll::EventData::new_u64(WAKE), epoll::EventFlags::IN)?;
        epoll::add(&epoll, &hotplug, epoll::EventData::new_u64(HOTPLUG), epoll::EventFlags::IN)?;
        let mut worker = Self {
            options,
            config,
            engine,
            metrics,
            epoll,
            wake,
            hotplug,
            commands,
            events,
            slots: Vec::new(),
            next_token: FIRST_SLOT,
            remote_ready: false,
            pending: None,
            detector: EdgeDetector::default(),
        };
        for path in device::event_nodes(&worker.options.dir)? {
            worker.probe(&path);
        }
        worker.reconcile();
        worker.publish_devices();
        Ok(worker)
    }

    fn run(&mut self) {
        let mut ready: Vec<epoll::Event> = Vec::with_capacity(32);
        loop {
            let timeout = self.pending.as_ref().map(|p| {
                let left = p.deadline.saturating_duration_since(Instant::now());
                rustix::event::Timespec {
                    tv_sec: left.as_secs() as _,
                    tv_nsec: left.subsec_nanos() as _,
                }
            });
            ready.clear();
            match epoll::wait(
                &self.epoll,
                rustix::buffer::spare_capacity(&mut ready),
                timeout.as_ref(),
            ) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => {
                    // Sem epoll não há como atender o atalho de emergência.
                    warn!("a espera por eventos falhou: {e}");
                    self.enter_computer(Reason::Shutdown);
                    return;
                }
            }
            for event in &ready {
                match event.data.u64() {
                    WAKE => {
                        let _ = rustix::io::read(&self.wake, &mut [0u8; 8]);
                        if !self.run_commands() {
                            self.enter_computer(Reason::Shutdown);
                            return;
                        }
                    }
                    HOTPLUG => self.read_hotplug(),
                    token => self.read_slot(token),
                }
            }
            self.complete_pending();
        }
    }

    /// Devolve `false` quando a thread deve terminar.
    fn run_commands(&mut self) -> bool {
        loop {
            match self.commands.try_recv() {
                Ok(Command::Switch(Target::Tablet, reason)) => self.enter_tablet(false, reason),
                Ok(Command::Switch(Target::Computer, reason)) => self.enter_computer(reason),
                Ok(Command::Toggle) => self.apply(Signal::Toggle),
                Ok(Command::RemoteReady(ready)) => {
                    self.remote_ready = ready;
                    if ready {
                        // Cobre um encerramento abrupto com teclas pressionadas.
                        self.engine.release_all(Instant::now());
                    } else {
                        self.enter_computer(Reason::Disconnected);
                    }
                    self.reconcile();
                }
                Ok(Command::Config(config)) => {
                    self.engine.set_config(config.clone());
                    self.config = config;
                    self.reconcile();
                    self.publish_devices();
                }
                Ok(Command::Ping) => self.emit(Event::Pong),
                Ok(Command::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => return false,
                Err(mpsc::TryRecvError::Empty) => return true,
            }
        }
    }

    fn emit(&self, event: Event) {
        // Se o serviço já encerrou, o canal de comandos também fechará em seguida.
        let _ = self.events.send(event);
    }

    fn publish_devices(&self) {
        self.emit(Event::Devices(self.slots.iter().map(|s| s.info.clone()).collect()));
    }

    // --- Dispositivos -------------------------------------------------------

    fn probe(&mut self, path: &Path) -> bool {
        if self.slots.iter().any(|s| s.info.path == path)
            || self.options.only.as_ref().is_some_and(|only| !only.iter().any(|p| p == path))
        {
            return false;
        }
        match device::probe(path, self.options.allow_virtual) {
            Ok(Some(info)) => {
                info!(nome = info.name, tipo = ?info.kind, "periférico disponível");
                self.slots.push(Slot {
                    token: self.next_token,
                    info,
                    device: None,
                    touchpad: None,
                    held: KeySet::default(),
                    finger: (None, None),
                });
                self.next_token += 1;
                true
            }
            Ok(None) => false,
            Err(e) => {
                debug!("{}: {e}", path.display());
                false
            }
        }
    }

    fn read_hotplug(&mut self) {
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut reader = inotify::Reader::new(&self.hotplug, &mut buffer);
        while let Ok(event) = reader.next() {
            let Some(name) = event.file_name().and_then(|n| n.to_str().ok()) else { continue };
            if !name.starts_with("event") {
                continue;
            }
            let path = self.options.dir.join(name);
            if event.events().contains(inotify::ReadFlags::DELETE) {
                removed.push(path);
            } else {
                added.push(path);
            }
        }
        let mut changed = false;
        for path in removed {
            if let Some(slot) = self.slots.iter().find(|s| s.info.path == path) {
                self.remove_slot(slot.token);
                changed = true;
            }
        }
        for path in added {
            // O nó pode já ter sumido; a sondagem simplesmente falha.
            changed |= self.probe(&path);
        }
        if changed {
            self.reconcile();
            self.publish_devices();
        }
    }

    fn remove_slot(&mut self, token: u64) {
        let Some(index) = self.slots.iter().position(|s| s.token == token) else { return };
        let mut slot = self.slots.remove(index);
        Self::close(&self.epoll, &mut slot);
        info!(nome = slot.info.name, "periférico removido");
        if let Some(signal) = self.engine.device_lost(&slot.held, Instant::now()) {
            self.apply(signal);
        }
        if self.engine.target() == Target::Tablet && !self.slots.iter().any(|s| s.info.grabbed) {
            self.enter_computer(Reason::NoDevices);
        }
    }

    /// Fecha os descritores, o que também desfaz a captura.
    fn close(epoll: &OwnedFd, slot: &mut Slot) {
        if let Some(device) = slot.device.take() {
            let _ = epoll::delete(epoll, &device);
        }
        if let Some(touchpad) = slot.touchpad.take() {
            let _ = epoll::delete(epoll, &touchpad);
        }
        slot.info.grabbed = false;
        slot.finger = (None, None);
    }

    fn watch(epoll: &OwnedFd, fd: impl AsFd, token: u64) -> io::Result<()> {
        epoll::add(epoll, fd, epoll::EventData::new_u64(token), epoll::EventFlags::IN)?;
        Ok(())
    }

    fn open(epoll: &OwnedFd, slot: &mut Slot) -> io::Result<()> {
        if slot.device.is_none() && slot.touchpad.is_none() {
            let device = Device::open(&slot.info.path)?;
            device.set_nonblocking(true)?;
            Self::watch(epoll, &device, slot.token)?;
            slot.device = Some(device);
        }
        Ok(())
    }

    fn grab(epoll: &OwnedFd, slot: &mut Slot, config: &Config) -> io::Result<()> {
        if slot.info.grabbed {
            return Ok(());
        }
        if slot.info.kind == Kind::Touchpad {
            let touchpad = Touchpad::grab(&slot.info.path, &config.input)?;
            Self::close(epoll, slot);
            Self::watch(epoll, &touchpad, slot.token)?;
            slot.touchpad = Some(touchpad);
        } else {
            Self::open(epoll, slot)?;
            if let Some(device) = &mut slot.device {
                device.grab()?;
                // O que já estava na fila pertence ao computador.
                while device.fetch_events().is_ok_and(|events| events.count() > 0) {}
            }
        }
        slot.held = KeySet::default();
        slot.info.grabbed = true;
        Ok(())
    }

    fn ungrab(epoll: &OwnedFd, slot: &mut Slot) {
        if !slot.info.grabbed {
            return;
        }
        // Fechar é a forma mais confiável de soltar; `reconcile` reabre se preciso.
        let released = slot.touchpad.is_none()
            && slot.device.as_mut().is_some_and(|device| device.ungrab().is_ok());
        if !released {
            Self::close(epoll, slot);
        }
        slot.info.grabbed = false;
    }

    /// Ajusta seleção, abertura e captura de cada periférico ao estado atual.
    fn reconcile(&mut self) {
        let keyboards: Vec<(u16, u16)> = self
            .slots
            .iter()
            .filter(|s| s.info.kind == Kind::Keyboard)
            .map(|s| (s.info.vendor, s.info.product))
            .collect();
        let on_tablet = self.engine.target() == Target::Tablet;
        let mut lost = KeySet::default();
        for slot in &mut self.slots {
            let info = &mut slot.info;
            info.selected = !self.config.input.excluded.contains(&info.id)
                && (info.kind != Kind::Media || keyboards.contains(&(info.vendor, info.product)));
            let needed = info.selected
                && (on_tablet
                    || self.pending.is_some()
                    || self.remote_ready
                        && match info.kind {
                            Kind::Keyboard => true,
                            Kind::Media => false,
                            Kind::Mouse | Kind::Touchpad => self.config.edge.enabled,
                        });
            let result = if !needed {
                slot.held.iter().for_each(|code| lost.set(code, true));
                slot.held = KeySet::default();
                Self::close(&self.epoll, slot);
                Ok(())
            } else if on_tablet {
                Self::grab(&self.epoll, slot, &self.config)
            } else {
                Self::open(&self.epoll, slot)
            };
            let error = result.err().map(|e| e.to_string());
            if let Some(e) = &error
                && slot.info.error.as_ref() != Some(e)
            {
                warn!(nome = slot.info.name, "periférico indisponível: {e}");
            }
            slot.info.error = error;
        }
        if !lost.is_empty()
            && let Some(signal) = self.engine.device_lost(&lost, Instant::now())
        {
            self.apply(signal);
        }
    }

    // --- Eventos ------------------------------------------------------------

    fn read_slot(&mut self, token: u64) {
        match self.process_events(token) {
            Ok(Outcome { signal: Some(signal), .. }) => self.apply(signal),
            Ok(Outcome { crossed: true, .. }) => self.enter_tablet(true, Reason::Edge),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => {
                debug!("periférico perdido: {e}");
                self.remove_slot(token);
                self.publish_devices();
            }
        }
    }

    fn process_events(&mut self, token: u64) -> io::Result<Outcome> {
        let Some(slot) = self.slots.iter_mut().find(|s| s.token == token) else {
            return Ok(Outcome::default());
        };
        let (now, wall) = (Instant::now(), SystemTime::now());
        if let Some(touchpad) = &mut slot.touchpad {
            let signal = touchpad.dispatch(&mut self.engine, now)?;
            return Ok(Outcome { signal, crossed: false });
        }
        let Some(device) = &mut slot.device else { return Ok(Outcome::default()) };
        let on_tablet = self.engine.target() == Target::Tablet;
        let mut signal = None;
        let mut motion = (0.0, 0.0);
        let mut crossed = false;
        for event in device.fetch_events()? {
            // O carimbo do kernel usa o relógio de parede; convertido para o monotônico.
            let age = wall.duration_since(event.timestamp()).unwrap_or_default();
            let at = now.checked_sub(age.min(Duration::from_secs(1))).unwrap_or(now);
            let (code, value) = (event.code(), event.value());
            let result = match event.event_type() {
                EventType::KEY if value != 2 => {
                    if code == 0x14a {
                        slot.finger = (None, None); // BTN_TOUCH: novo contato
                    }
                    if !(0x140..0x160).contains(&code) {
                        slot.held.set(code, value == 1);
                        self.engine.key(code, value == 1, at)
                    } else {
                        None
                    }
                }
                EventType::RELATIVE if on_tablet => {
                    match code {
                        0x00 => self.engine.relative(value, 0, 0, 0),
                        0x01 => self.engine.relative(0, value, 0, 0),
                        0x08 => self.engine.relative(0, 0, value, 0),
                        0x06 => self.engine.relative(0, 0, 0, value),
                        _ => {}
                    }
                    None
                }
                EventType::RELATIVE => {
                    match code {
                        0x00 => motion.0 += value as f64,
                        0x01 => motion.1 += value as f64,
                        _ => {}
                    }
                    None
                }
                EventType::ABSOLUTE if !on_tablet => {
                    let delta = |last: &mut Option<i32>| {
                        last.replace(value).map_or(0.0, |before| (value - before) as f64)
                    };
                    match code {
                        0x00 => motion.0 += delta(&mut slot.finger.0),
                        0x01 => motion.1 += delta(&mut slot.finger.1),
                        _ => {}
                    }
                    None
                }
                EventType::SYNCHRONIZATION if on_tablet => {
                    let result = self.engine.sync(at);
                    self.metrics.capture.record(at.elapsed());
                    result
                }
                EventType::SYNCHRONIZATION => {
                    let step = std::mem::take(&mut motion);
                    if step != (0.0, 0.0)
                        && self.config.edge.enabled
                        && self.remote_ready
                        && self.pending.is_none()
                        && !crossed
                        && !self.engine.buttons_held()
                    {
                        crossed = self.detector.on_motion(
                            &self.config.edge,
                            step,
                            now,
                            self.options.pointer.as_mut(),
                        );
                    }
                    None
                }
                _ => None,
            };
            // Os eventos restantes do lote ainda atualizam o estado das teclas.
            signal = signal.or(result);
        }
        Ok(Outcome { signal, crossed })
    }

    // --- Alternância --------------------------------------------------------

    fn apply(&mut self, signal: Signal) {
        match (signal, self.engine.target()) {
            (Signal::Toggle, Target::Computer) if self.pending.is_none() => {
                self.enter_tablet(false, Reason::User)
            }
            (Signal::Toggle, _) => self.enter_computer(Reason::User),
            (Signal::Emergency, _) => self.enter_computer(Reason::Emergency),
            (Signal::EdgeReturn, _) => self.enter_computer(Reason::Edge),
            (Signal::Congested, _) => self.enter_computer(Reason::LinkStalled),
        }
    }

    fn enter_tablet(&mut self, by_edge: bool, reason: Reason) {
        if self.engine.target() == Target::Tablet {
            return;
        }
        if !self.remote_ready {
            self.emit(Event::SwitchFailed(SwitchError::NotReady));
            return;
        }
        self.pending =
            Some(Pending { by_edge, reason, deadline: Instant::now() + RELEASE_TIMEOUT });
        self.reconcile();
        self.complete_pending();
    }

    /// Conclui a ida ao tablet assim que tudo estiver solto.
    ///
    /// Capturar com uma tecla pressionada esconderia a liberação do compositor,
    /// que a consideraria pressionada até o próximo toque.
    fn complete_pending(&mut self) {
        let Some(pending) = &self.pending else { return };
        let (by_edge, reason) = (pending.by_edge, pending.reason);
        let selected = |s: &&mut Slot| s.info.selected;
        if !self.slots.iter().filter(|s| s.info.selected).all(Slot::is_released) {
            if Instant::now() >= pending.deadline {
                self.pending = None;
                self.reconcile();
                self.emit(Event::SwitchFailed(SwitchError::KeysHeld));
            }
            return;
        }
        for slot in self.slots.iter_mut().filter(selected) {
            if let Err(e) = Self::grab(&self.epoll, slot, &self.config) {
                warn!(nome = slot.info.name, "não foi possível capturar: {e}");
                slot.info.error = Some(e.to_string());
            }
        }
        // Uma tecla pode ter sido pressionada entre a verificação e a captura; nesse
        // caso o compositor a viu, então desfaz e espera de novo.
        if !self.slots.iter().filter(|s| s.info.grabbed).all(Slot::is_released) {
            for slot in &mut self.slots {
                Self::ungrab(&self.epoll, slot);
            }
            self.reconcile();
            return;
        }
        self.pending = None;
        if !self.slots.iter().any(|s| s.info.grabbed) {
            self.reconcile();
            self.publish_devices();
            self.emit(Event::SwitchFailed(SwitchError::NothingGrabbed));
            return;
        }
        self.engine.enter(by_edge, Instant::now());
        info!(motivo = ?reason, "controlando o tablet");
        self.emit(Event::Target(Target::Tablet, reason));
        self.publish_devices();
    }

    /// Devolve o controle ao computador. Nunca espera por nada.
    fn enter_computer(&mut self, reason: Reason) {
        let was_pending = self.pending.take().is_some();
        if self.engine.target() == Target::Computer {
            if was_pending {
                self.reconcile();
                self.emit(Event::SwitchFailed(SwitchError::Cancelled));
            }
            return;
        }
        for slot in &mut self.slots {
            Self::ungrab(&self.epoll, slot);
        }
        self.engine.leave(Instant::now());
        self.detector.disarm();
        info!(motivo = ?reason, "controlando o computador");
        self.emit(Event::Target(Target::Computer, reason));
        self.reconcile();
        self.publish_devices();
    }
}
