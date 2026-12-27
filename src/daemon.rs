//! O serviço: liga a captura, o Bluetooth, a configuração e os clientes locais.

use std::{
    fs::{DirBuilder, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::{
        Semaphore,
        mpsc::{UnboundedSender, unbounded_channel},
        oneshot, watch,
    },
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use tracing::{error, info, warn};
use zbus::Connection;

use crate::{
    bluetooth::{self, BtEvent, LinkSource},
    capture::{self, Capture, Reason, SwitchError},
    config::{AuthorizedDevice, Config, ConfigError},
    desktop::{self, Notifier, TrayIcon},
    history::History,
    ipc::{MAX_REQUEST, Request, Response, Status, reason_text},
    metrics::Metrics,
    outbox::Outbox,
    router::Target,
};

const MAX_CLIENTS: usize = 32;
/// Sem resposta da captura por este número de verificações, o processo se encerra
/// à força, e o kernel devolve os periféricos.
const MISSED_PONGS: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("o Input Share já está em execução")]
    AlreadyRunning,
    #[error("{0}")]
    Config(#[from] ConfigError),
    #[error("falha de comunicação com o D-Bus: {0}")]
    DBus(#[from] zbus::Error),
    #[error("{0}")]
    Io(#[from] io::Error),
}

pub struct Options {
    pub config_path: PathBuf,
    pub runtime_dir: PathBuf,
    pub capture: capture::Options,
    pub system: Connection,
    pub session: Option<Connection>,
    pub links: Option<LinkSource>,
    pub history: History,
}

struct Call {
    request: Request,
    reply: oneshot::Sender<Response>,
}

struct Daemon {
    config: Arc<Config>,
    config_path: PathBuf,
    capture: Capture,
    bluetooth: UnboundedSender<bluetooth::Command>,
    metrics: Arc<Metrics>,
    history: History,
    status: Status,
    publisher: watch::Sender<Arc<Status>>,
    /// Pedidos de alternância aguardando o resultado.
    switching: Vec<oneshot::Sender<Response>>,
    notifier: Notifier,
    system: Connection,
    /// Mantido apenas enquanto o tablet é controlado.
    idle_inhibitor: Option<zbus::OwnedFd>,
    tray: Option<ksni::Handle<TrayIcon>>,
    tray_requests: UnboundedSender<Request>,
    unanswered: u32,
}

/// Impede duas instâncias; o kernel solta a trava se o processo morrer.
fn acquire_lock(dir: &Path) -> Result<File, DaemonError> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(DaemonError::AlreadyRunning),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn listen(dir: &Path) -> io::Result<UnixListener> {
    let path = dir.join("control.sock");
    // Com a trava obtida, um socket existente é sobra de um encerramento abrupto.
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

pub async fn run(options: Options) -> Result<(), DaemonError> {
    let _lock = acquire_lock(&options.runtime_dir)?;
    // Antes de tudo: um pedido de encerramento durante a partida também é atendido.
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let config = Arc::new(Config::load(&options.config_path)?);
    let metrics = Arc::<Metrics>::default();
    let outbox = Arc::new(Outbox::new(metrics.clone()));

    let (mut manager, mut bt) = {
        let (manager, handle) = bluetooth::create(
            options.system.clone(),
            config.clone(),
            metrics.clone(),
            options.links,
        )
        .await?;
        (tokio::spawn(manager.run()), handle)
    };
    tokio::spawn(bluetooth::pump(
        options.system.clone(),
        bluetooth::BLUEZ,
        outbox.clone(),
        bt.link.clone(),
        metrics.clone(),
        bt.events_sender.clone(),
    ));
    let (capture, mut capture_events) =
        Capture::spawn(options.capture, config.clone(), outbox.clone(), metrics.clone())?;

    let status = Status {
        version: env!("CARGO_PKG_VERSION").into(),
        config: (*config).clone(),
        ..Status::default()
    };
    let (publisher, subscriber) = watch::channel(Arc::new(status.clone()));
    let (calls_sender, mut calls) = unbounded_channel();
    let (tray_requests, mut tray_actions) = unbounded_channel();
    let clients = Clients {
        calls: calls_sender,
        status: subscriber,
        metrics: metrics.clone(),
        outbox: outbox.clone(),
    };
    let listener = listen(&options.runtime_dir)?;
    tokio::spawn(clients.accept(listener));

    let mut daemon = Daemon {
        config,
        config_path: options.config_path,
        capture,
        bluetooth: bt.commands.clone(),
        metrics,
        history: options.history,
        status,
        publisher,
        switching: Vec::new(),
        notifier: Notifier::new(options.session.clone()),
        system: options.system.clone(),
        idle_inhibitor: None,
        tray: None,
        tray_requests,
        unanswered: 0,
    };
    if options.session.is_some() {
        daemon.update_tray().await;
    }

    let mut heartbeat = interval(desktop::watchdog_interval().unwrap_or(Duration::from_secs(5)));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    desktop::sd_notify("READY=1");
    info!("serviço iniciado");

    let mut manager_running = true;
    let result = loop {
        tokio::select! {
            biased;
            _ = interrupt.recv() => break Ok(()),
            _ = terminate.recv() => break Ok(()),
            _ = hangup.recv() => break Ok(()),
            Some(event) = capture_events.recv() => daemon.on_capture(event).await,
            Some(event) = bt.events.recv() => daemon.on_bluetooth(event),
            Ok(()) = bt.status.changed() => {
                let status = bt.status.borrow_and_update().clone();
                daemon.on_bluetooth_status(status).await;
            }
            Some(call) = calls.recv() => {
                if daemon.on_call(call).await {
                    break Ok(());
                }
            }
            Some(request) = tray_actions.recv() => {
                if daemon.on_call(Call { request, reply: oneshot::channel().0 }).await {
                    break Ok(());
                }
            }
            _ = heartbeat.tick() => daemon.heartbeat(),
            outcome = &mut manager => {
                manager_running = false;
                break match outcome {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(e)) => Err(e.into()),
                    Err(e) => Err(io::Error::other(e).into()),
                };
            }
        }
    };

    desktop::sd_notify("STOPPING=1");
    // Primeiro o controle volta ao computador; o resto pode demorar.
    daemon.capture.shutdown();
    let _ = timeout(Duration::from_millis(500), async {
        while !outbox.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let _ = daemon.bluetooth.send(bluetooth::Command::Shutdown);
    if manager_running && timeout(Duration::from_secs(3), manager).await.is_err() {
        warn!("o Bluetooth não encerrou a tempo");
    }
    if let Some(tray) = &daemon.tray {
        let _ = timeout(Duration::from_secs(1), tray.shutdown()).await;
    }
    let _ = std::fs::remove_file(options.runtime_dir.join("control.sock"));
    info!("serviço encerrado");
    result
}

impl Daemon {
    async fn publish(&mut self) {
        self.status.history = self.history.entries();
        if **self.publisher.borrow() == self.status {
            return;
        }
        let status = Arc::new(self.status.clone());
        self.publisher.send_replace(status.clone());
        if let Some(tray) = &self.tray {
            desktop::update_tray(tray, status).await;
        }
    }

    async fn update_tray(&mut self) {
        if self.config.app.tray && self.tray.is_none() {
            let status = Arc::new(self.status.clone());
            self.tray = desktop::spawn_tray(status, self.tray_requests.clone()).await;
        } else if !self.config.app.tray
            && let Some(tray) = self.tray.take()
        {
            tray.shutdown().await;
        }
    }

    fn notify(&self, title: &str, body: &str) {
        if self.config.app.notifications {
            self.notifier.show(title, body);
        }
    }

    fn heartbeat(&mut self) {
        if self.unanswered >= MISSED_PONGS {
            error!("a captura travou; encerrando para devolver o teclado e o mouse");
            std::process::abort();
        }
        self.unanswered += 1;
        self.capture.send(capture::Command::Ping);
    }

    async fn on_capture(&mut self, event: capture::Event) {
        match event {
            capture::Event::Pong => {
                self.unanswered = 0;
                desktop::sd_notify("WATCHDOG=1");
                return;
            }
            capture::Event::Devices(devices) => self.status.devices = devices,
            capture::Event::SwitchFailed(e) => {
                self.answer_switch(Response::Error(e.to_string()));
                if e != SwitchError::Cancelled {
                    warn!("alternância não realizada: {e}");
                    self.notify("Alternância não realizada", &e.to_string());
                }
            }
            capture::Event::Target(target, reason) => {
                self.status.target = target;
                self.status.reason = Some(reason);
                let _ = self.bluetooth.send(bluetooth::Command::Active(target == Target::Tablet));
                self.answer_switch(Response::Done);
                self.idle_inhibitor = match target {
                    Target::Tablet => desktop::inhibit_idle(&self.system).await,
                    Target::Computer => None,
                };
                let name = self.status.bluetooth.host.as_ref().map(|h| h.name.as_str());
                match (target, reason) {
                    (Target::Tablet, _) => {
                        let hotkey = &self.config.hotkeys.toggle;
                        self.notify(
                            &format!("Controlando {}", name.unwrap_or("o tablet")),
                            &format!("{hotkey} volta ao computador"),
                        );
                    }
                    // A desconexão tem aviso próprio.
                    (Target::Computer, Reason::Disconnected | Reason::Shutdown) => {}
                    (Target::Computer, reason) => {
                        self.notify("Controlando o computador", reason_text(reason));
                    }
                }
            }
        }
        self.publish().await;
    }

    fn answer_switch(&mut self, response: Response) {
        for reply in self.switching.drain(..) {
            let _ = reply.send(response.clone());
        }
    }

    fn on_bluetooth(&mut self, event: BtEvent) {
        match event {
            BtEvent::Authorized(device) => {
                let name = device.name.clone();
                match self.authorize(device) {
                    Ok(()) => self.notify("Tablet pareado", &format!("{name} foi autorizado")),
                    Err(e) => error!("o tablet pareou, mas não foi salvo: {e}"),
                }
            }
            BtEvent::Stalled => {
                self.capture.send(capture::Command::Switch(Target::Computer, Reason::LinkStalled));
            }
            BtEvent::Suspending => {
                self.capture.send(capture::Command::Switch(Target::Computer, Reason::Suspend));
            }
            BtEvent::Problem(problem) => self.notify("Bluetooth", &problem),
        }
    }

    async fn on_bluetooth_status(&mut self, status: bluetooth::BtStatus) {
        let was_ready = self.status.bluetooth.is_ready();
        let ready = status.is_ready();
        let name = |s: &bluetooth::BtStatus| s.host.as_ref().map(|h| h.name.clone());
        let previous = name(&self.status.bluetooth);
        self.status.bluetooth = status;
        if ready != was_ready {
            // Antes de qualquer outra coisa: sem tablet, nada pode ficar capturado.
            self.capture.send(capture::Command::RemoteReady(ready));
            if ready {
                let name = name(&self.status.bluetooth).unwrap_or_default();
                info!("tablet pronto");
                self.notify(
                    &format!("{name} conectado"),
                    &format!("{} alterna o controle", self.config.hotkeys.toggle),
                );
            } else {
                warn!("tablet desconectado");
                let name = previous.unwrap_or_else(|| "O tablet".into());
                self.notify(&format!("{name} desconectado"), "O controle está no computador");
            }
        }
        self.publish().await;
    }

    // --- Configuração -------------------------------------------------------------

    fn authorize(&mut self, device: AuthorizedDevice) -> Result<(), ConfigError> {
        let mut config = (*self.config).clone();
        config.bluetooth.authorized.retain(|d| !d.address.eq_ignore_ascii_case(&device.address));
        config.bluetooth.authorized.push(device);
        self.apply_config(config)
    }

    /// Só passa a valer depois de gravada.
    fn apply_config(&mut self, config: Config) -> Result<(), ConfigError> {
        if config == *self.config {
            return Ok(());
        }
        config.save(&self.config_path)?;
        self.config = Arc::new(config);
        self.status.config = (*self.config).clone();
        self.capture.send(capture::Command::Config(self.config.clone()));
        let _ = self.bluetooth.send(bluetooth::Command::Config(self.config.clone()));
        Ok(())
    }

    // --- Pedidos --------------------------------------------------------------------

    /// Devolve `true` quando o serviço deve encerrar.
    async fn on_call(&mut self, call: Call) -> bool {
        use bluetooth::Command as Bt;
        let Call { request, reply } = call;
        let bluetooth = |command| {
            let _ = self.bluetooth.send(command);
            Ok(())
        };
        let result: Result<(), String> = match request {
            Request::Status | Request::Subscribe { .. } => Ok(()), // atendidos na conexão
            Request::Switch { to } => {
                let target = to.unwrap_or(match self.status.target {
                    Target::Computer => Target::Tablet,
                    Target::Tablet => Target::Computer,
                });
                self.capture.send(capture::Command::Switch(target, Reason::User));
                if target != self.status.target {
                    self.switching.push(reply);
                    return false;
                }
                Ok(())
            }
            Request::Connect if self.config.bluetooth.authorized.is_empty() => {
                Err("nenhum tablet autorizado; pareie um primeiro".into())
            }
            Request::Connect => bluetooth(Bt::Connect),
            Request::Disconnect => bluetooth(Bt::Disconnect),
            Request::Pair { active } => bluetooth(Bt::Pair(active)),
            Request::ConfirmPairing { accept } => bluetooth(Bt::ConfirmPairing(accept)),
            Request::Scan { seconds } => {
                bluetooth(Bt::Scan(Duration::from_secs(seconds.clamp(1, 120) as u64)))
            }
            Request::Authorize { address } => {
                let known = self
                    .status
                    .bluetooth
                    .devices
                    .iter()
                    .find(|d| d.paired && d.address.eq_ignore_ascii_case(&address));
                match known {
                    None => Err("só é possível autorizar um dispositivo já pareado".into()),
                    Some(device) => {
                        let device = AuthorizedDevice {
                            address: device.address.clone(),
                            name: device.name.clone(),
                        };
                        self.authorize(device).map_err(|e| e.to_string())
                    }
                }
            }
            Request::Revoke { address } => self.revoke(&address),
            Request::Forget { address } => match self.revoke(&address) {
                Ok(()) => {
                    let (sender, receiver) = oneshot::channel();
                    let _ = self.bluetooth.send(Bt::Remove(address, sender));
                    // Responde quando o BlueZ terminar, sem parar o serviço.
                    tokio::spawn(async move {
                        let response = match receiver.await {
                            Ok(Ok(())) => Response::Done,
                            Ok(Err(e)) => Response::Error(e),
                            Err(_) => Response::Error("o Bluetooth foi encerrado".into()),
                        };
                        let _ = reply.send(response);
                    });
                    self.publish().await;
                    return false;
                }
                error => error,
            },
            Request::SelectDevice { id, selected } => {
                let mut config = (*self.config).clone();
                config.input.excluded.retain(|excluded| *excluded != id);
                if !selected {
                    config.input.excluded.push(id);
                }
                self.apply_config(config).map_err(|e| e.to_string())
            }
            Request::Set { key, value } => {
                let result = if key == "bluetooth.authorized" {
                    Err("use “pair”, “authorize” ou “forget”".to_owned())
                } else {
                    self.config
                        .with_value(&key, &value)
                        .and_then(|config| self.apply_config(config))
                        .map_err(|e| e.to_string())
                };
                self.update_tray().await;
                result
            }
            Request::ResetMetrics => {
                let metrics = &self.metrics;
                for counter in
                    [&metrics.events, &metrics.reports, &metrics.coalesced, &metrics.dropped]
                {
                    counter.store(0, Relaxed);
                }
                for histogram in
                    [&metrics.capture, &metrics.dispatch, &metrics.pacing, &metrics.round_trip]
                {
                    histogram.reset();
                }
                Ok(())
            }
            Request::Shutdown => {
                let _ = reply.send(Response::Done);
                return true;
            }
        };
        self.publish().await;
        let _ = reply.send(result.map_or_else(Response::Error, |()| Response::Done));
        false
    }

    fn revoke(&mut self, address: &str) -> Result<(), String> {
        let mut config = (*self.config).clone();
        config.bluetooth.authorized.retain(|d| !d.address.eq_ignore_ascii_case(address));
        self.apply_config(config).map_err(|e| e.to_string())
    }
}

// --- Clientes locais ------------------------------------------------------------------

#[derive(Clone)]
struct Clients {
    calls: UnboundedSender<Call>,
    status: watch::Receiver<Arc<Status>>,
    metrics: Arc<Metrics>,
    outbox: Arc<Outbox>,
}

impl Clients {
    async fn accept(self, listener: UnixListener) {
        let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
        let uid = rustix::process::getuid().as_raw();
        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(e) => {
                    warn!("falha ao aceitar um cliente local: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            // As permissões do diretório já impedem outros usuários; confirma mesmo assim.
            if !stream.peer_cred().is_ok_and(|peer| peer.uid() == uid) {
                warn!("cliente de outro usuário recusado");
                continue;
            }
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                warn!("clientes locais em excesso");
                continue;
            };
            let clients = self.clone();
            tokio::spawn(async move {
                let _ = clients.serve(stream).await;
                drop(slot);
            });
        }
    }

    fn snapshot(&mut self, last: &mut (u64, Instant), metrics: bool) -> Status {
        let mut status = (**self.status.borrow_and_update()).clone();
        if metrics {
            let events = self.metrics.events.load(Relaxed);
            let elapsed = last.1.elapsed().as_secs_f64();
            let rate = events.saturating_sub(last.0) as f64 / elapsed.max(0.001);
            // Atualizações muito próximas não servem para calcular a taxa.
            let rate = if elapsed >= 0.5 { rate } else { 0.0 };
            *last = (events, Instant::now());
            status.metrics = Some(self.metrics.snapshot(self.outbox.len(), rate));
        }
        status
    }

    async fn serve(mut self, stream: UnixStream) -> io::Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let mut last = (self.metrics.events.load(Relaxed), Instant::now());
        loop {
            let mut line = Vec::new();
            let read = (&mut reader).take(MAX_REQUEST).read_until(b'\n', &mut line).await?;
            if read == 0 {
                return Ok(());
            }
            if line.last() != Some(&b'\n') {
                return send(&mut writer, &Response::Error("pedido longo demais".into())).await;
            }
            let response = match serde_json::from_slice::<Request>(&line) {
                Err(e) => Response::Error(format!("pedido inválido: {e}")),
                Ok(Request::Status) => Response::Status(Box::new(self.snapshot(&mut last, true))),
                Ok(Request::Subscribe { metrics }) => {
                    return self.stream(&mut reader, &mut writer, metrics).await;
                }
                Ok(request) => {
                    let (reply, answer) = oneshot::channel();
                    let _ = self.calls.send(Call { request, reply });
                    answer
                        .await
                        .unwrap_or_else(|_| Response::Error("o serviço está encerrando".into()))
                }
            };
            send(&mut writer, &response).await?;
        }
    }

    async fn stream(
        mut self,
        reader: &mut (impl AsyncReadExt + Unpin),
        writer: &mut (impl AsyncWriteExt + Unpin),
        metrics: bool,
    ) -> io::Result<()> {
        let mut last = (self.metrics.events.load(Relaxed), Instant::now());
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        self.status.mark_changed(); // o estado inicial é sempre enviado
        loop {
            tokio::select! {
                _ = tick.tick(), if metrics => {}
                changed = self.status.changed() => if changed.is_err() { return Ok(()) },
                // Qualquer coisa vinda do cliente, inclusive o fim, encerra a assinatura.
                _ = reader.read_u8() => return Ok(()),
            }
            let status = if metrics && last.1.elapsed() < Duration::from_millis(500) {
                // Mudança de estado entre duas medições: não reinicia a janela da taxa.
                let mut probe = last;
                self.snapshot(&mut probe, true)
            } else {
                self.snapshot(&mut last, metrics)
            };
            send(writer, &Response::Status(Box::new(status))).await?;
        }
    }
}

async fn send(writer: &mut (impl AsyncWriteExt + Unpin), response: &Response) -> io::Result<()> {
    let mut line = serde_json::to_vec(response)?;
    line.push(b'\n');
    // Um cliente que não lê não pode prender recursos do serviço.
    timeout(Duration::from_secs(5), writer.write_all(&line))
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}
