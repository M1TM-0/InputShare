//! Integração com a sessão: notificações, bandeja, janela e systemd.

use std::{
    collections::HashMap,
    io,
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixDatagram},
    },
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};

use ksni::{
    Handle, MenuItem, ToolTip, Tray, TrayMethods,
    menu::{CheckmarkItem, StandardItem},
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};
use zbus::{Connection, Variant};

use crate::{ipc::Request, ipc::Status, router::Target};

// --- systemd --------------------------------------------------------------------

/// Envia um estado ao systemd; sem ele, não faz nada.
pub fn sd_notify(state: &str) {
    let Some(name) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let send = || -> io::Result<()> {
        let bytes = name.as_encoded_bytes();
        let address = match bytes.strip_prefix(b"@") {
            Some(abstract_name) => SocketAddr::from_abstract_name(abstract_name)?,
            None => SocketAddr::from_pathname(&name)?,
        };
        UnixDatagram::unbound()?.send_to_addr(state.as_bytes(), &address)?;
        Ok(())
    };
    if let Err(e) = send() {
        debug!("sd_notify: {e}");
    }
}

/// Intervalo do cão de guarda pedido pelo systemd.
pub fn watchdog_interval() -> Option<Duration> {
    let limit: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
    Some(Duration::from_micros(limit / 3))
}

/// Enquanto o tablet é controlado, o compositor não vê atividade e bloquearia a tela
/// ou suspenderia o computador. O inibidor vale enquanto o descritor estiver aberto.
pub async fn inhibit_idle(system: &Connection) -> Option<zbus::OwnedFd> {
    let request = system.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &("idle", "Input Share", "Teclado e mouse em uso no tablet", "block"),
    );
    let reply = tokio::time::timeout(Duration::from_millis(500), request).await.ok()?;
    match reply.and_then(|r| r.body().deserialize()) {
        Ok(fd) => Some(fd),
        Err(e) => {
            debug!("não foi possível inibir a ociosidade: {e}");
            None
        }
    }
}

// --- Notificações -----------------------------------------------------------------

#[derive(Clone)]
pub struct Notifier {
    session: Option<Connection>,
    /// Substitui a notificação anterior em vez de empilhar.
    last: Arc<AtomicU32>,
}

impl Notifier {
    pub fn new(session: Option<Connection>) -> Self {
        Self { session, last: Arc::default() }
    }

    pub fn show(&self, title: &str, body: &str) {
        let Some(session) = self.session.clone() else { return };
        let (last, title, body) = (self.last.clone(), title.to_owned(), body.to_owned());
        tokio::spawn(async move {
            let hints = HashMap::from([
                ("desktop-entry", Variant::from("io.github.inputshare")),
                ("transient", Variant::from(true)),
            ]);
            let actions: &[&str] = &[];
            let message = (
                "Input Share",
                last.load(Relaxed),
                "input-share",
                title.as_str(),
                body.as_str(),
                actions,
                hints,
                3000i32,
            );
            let reply = session
                .call_method(
                    Some("org.freedesktop.Notifications"),
                    "/org/freedesktop/Notifications",
                    Some("org.freedesktop.Notifications"),
                    "Notify",
                    &message,
                )
                .await;
            match reply.and_then(|r| r.body().deserialize::<u32>()) {
                Ok(id) => last.store(id, Relaxed),
                Err(e) => debug!("notificação não exibida: {e}"),
            }
        });
    }
}

// --- Janela -------------------------------------------------------------------------

/// Abre a janela fora da unidade do serviço, para que ela não herde suas restrições
/// nem seja encerrada junto com ele.
pub fn open_window() {
    let program = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("input-share-gui"))
        .filter(|path| path.exists())
        .unwrap_or_else(|| "input-share-gui".into());
    let spawn = |mut command: tokio::process::Command| {
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()
    };
    tokio::spawn(async move {
        let mut scoped = tokio::process::Command::new("systemd-run");
        scoped.args(["--user", "--quiet", "--collect", "--"]).arg(&program);
        if spawn(scoped).await.is_ok_and(|status| status.success()) {
            return;
        }
        if let Err(e) = spawn(tokio::process::Command::new(&program)).await {
            warn!("não foi possível abrir a janela: {e}");
        }
    });
}

// --- Bandeja --------------------------------------------------------------------------

pub struct TrayIcon {
    status: Arc<Status>,
    requests: UnboundedSender<Request>,
}

impl TrayIcon {
    fn request(&self, request: Request) {
        let _ = self.requests.send(request);
    }
}

fn item(
    label: &str,
    enabled: bool,
    activate: impl Fn(&mut TrayIcon) + Send + 'static,
) -> MenuItem<TrayIcon> {
    StandardItem {
        label: label.into(),
        enabled,
        activate: Box::new(move |tray, _| activate(tray)),
        ..Default::default()
    }
    .into()
}

impl Tray for TrayIcon {
    fn id(&self) -> String {
        "input-share".into()
    }
    fn title(&self) -> String {
        "Input Share".into()
    }
    fn icon_name(&self) -> String {
        match (self.status.target, self.status.bluetooth.is_ready()) {
            (Target::Tablet, _) => "input-share-tablet",
            (_, true) => "input-share-connected",
            _ => "input-share-idle",
        }
        .into()
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Input Share".into(),
            description: self.status.summary(),
            ..Default::default()
        }
    }
    fn activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        open_window();
    }
    fn secondary_activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        self.request(Request::Switch { to: None });
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let ready = self.status.bluetooth.is_ready();
        let connected = self.status.bluetooth.host.is_some();
        vec![
            item(&self.status.summary(), false, |_| {}),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Controlar o tablet".into(),
                enabled: ready,
                checked: self.status.target == Target::Tablet,
                activate: Box::new(|tray: &mut Self, _| tray.request(Request::Switch { to: None })),
                ..Default::default()
            }
            .into(),
            if connected || self.status.bluetooth.advertising {
                item("Desconectar", true, |tray| tray.request(Request::Disconnect))
            } else {
                item("Conectar", true, |tray| tray.request(Request::Connect))
            },
            item("Abrir janela", true, |_| open_window()),
            MenuItem::Separator,
            item("Encerrar", true, |tray| tray.request(Request::Shutdown)),
        ]
    }
    /// A barra pode reiniciar; o ícone volta quando ela voltar.
    fn tray_unavailable(&self, _reason: ksni::Error) -> bool {
        true
    }
}

pub async fn spawn_tray(
    status: Arc<Status>,
    requests: UnboundedSender<Request>,
) -> Option<Handle<TrayIcon>> {
    // Na inicialização da sessão, a barra pode aparecer depois do serviço.
    match (TrayIcon { status, requests }).assume_sni_available(true).spawn().await {
        Ok(handle) => Some(handle),
        Err(e) => {
            warn!("ícone da bandeja indisponível: {e}");
            None
        }
    }
}

pub async fn update_tray(handle: &Handle<TrayIcon>, status: Arc<Status>) {
    handle.update(|tray| tray.status = status).await;
}
