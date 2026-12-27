//! Protocolo local entre o serviço, a linha de comando e a janela.
//!
//! Um objeto JSON por linha em um socket Unix privado do usuário
//! (`$XDG_RUNTIME_DIR/input-share/control.sock`). Não há servidor de rede.

use std::{
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    bluetooth::BtStatus,
    capture::{Reason, device::DeviceInfo},
    config::Config,
    history::Entry,
    metrics::MetricsSnapshot,
    router::Target,
};

/// Maior pedido aceito, em bytes.
pub const MAX_REQUEST: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// Mantém a conexão aberta e envia o estado a cada mudança.
    Subscribe {
        /// Inclui as medições, atualizadas a cada segundo.
        metrics: bool,
    },
    /// Sem destino, alterna.
    Switch {
        to: Option<Target>,
    },
    Connect,
    Disconnect,
    Pair {
        active: bool,
    },
    ConfirmPairing {
        accept: bool,
    },
    Scan {
        seconds: u32,
    },
    /// Autoriza um dispositivo já pareado.
    Authorize {
        address: String,
    },
    /// Retira a autorização, mantendo o pareamento.
    Revoke {
        address: String,
    },
    /// Retira a autorização e apaga o pareamento.
    Forget {
        address: String,
    },
    /// Inclui ou exclui um teclado ou mouse do compartilhamento.
    SelectDevice {
        id: String,
        selected: bool,
    },
    /// Altera uma configuração, no formato `secao.chave`.
    Set {
        key: String,
        value: String,
    },
    ResetMetrics,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Done,
    Error(String),
    Status(Box<Status>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub target: Target,
    /// Motivo da última alternância.
    pub reason: Option<Reason>,
    pub bluetooth: BtStatus,
    /// Teclados e mouses deste computador.
    pub devices: Vec<DeviceInfo>,
    pub config: Config,
    pub history: Vec<Entry>,
    pub metrics: Option<MetricsSnapshot>,
}

impl Status {
    /// Estimativa do trecho de rádio, em µs: metade da ida e volta medida ou, sem
    /// ela, metade do intervalo de conexão. Não é uma medição.
    pub fn estimated_transport_us(&self) -> Option<f64> {
        let round_trip = self.metrics.as_ref().and_then(|m| m.round_trip);
        round_trip.map(|r| r.p50_us / 2.0).or_else(|| {
            let interval = self.bluetooth.host.as_ref()?.interval_us?;
            Some(interval as f64 / 2.0)
        })
    }

    /// Situação em uma frase curta.
    pub fn summary(&self) -> String {
        let bluetooth = &self.bluetooth;
        if let Some(host) = &bluetooth.host {
            return match (host.is_ready(), self.target) {
                (true, Target::Tablet) => format!("Controlando {}", host.name),
                (true, Target::Computer) => format!("{} conectado", host.name),
                (false, _) => format!("Preparando {}…", host.name),
            };
        }
        if bluetooth.pairing {
            return "Aguardando pareamento".into();
        }
        match &bluetooth.problem {
            Some(problem) => {
                let mut chars = problem.chars();
                chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
            }
            None if bluetooth.advertising => "Aguardando o tablet".into(),
            None if self.config.bluetooth.authorized.is_empty() => "Nenhum tablet pareado".into(),
            None => "Desconectado".into(),
        }
    }
}

pub fn reason_text(reason: Reason) -> &'static str {
    match reason {
        Reason::User => "a pedido",
        Reason::Edge => "pela borda da tela",
        Reason::Emergency => "atalho de emergência",
        Reason::Disconnected => "o tablet desconectou",
        Reason::LinkStalled => "o tablet parou de responder",
        Reason::Suspend => "o computador vai suspender",
        Reason::NoDevices => "nenhum teclado ou mouse disponível",
        Reason::Shutdown => "o serviço foi encerrado",
    }
}

/// Diretório privado do usuário; não há alternativa em `/tmp` de propósito.
pub fn runtime_dir() -> io::Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("input-share"))
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR não está definido"))
}

pub fn socket_path() -> io::Result<PathBuf> {
    Ok(runtime_dir()?.join("control.sock"))
}

/// Cliente síncrono, usado pela linha de comando e pela janela.
pub struct Client {
    stream: BufReader<UnixStream>,
}

impl Client {
    pub fn connect() -> io::Result<Self> {
        Self::connect_to(&socket_path()?)
    }

    pub fn connect_to(path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(Self { stream: BufReader::new(stream) })
    }

    fn send(&mut self, request: &Request) -> io::Result<()> {
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        self.stream.get_mut().write_all(&line)
    }

    fn receive(&mut self) -> io::Result<Response> {
        let mut line = String::new();
        if self.stream.read_line(&mut line)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "o serviço encerrou"));
        }
        Ok(serde_json::from_str(&line)?)
    }

    pub fn call(&mut self, request: &Request) -> io::Result<Response> {
        // Uma alternância pode esperar 5 s até que as teclas sejam soltas.
        self.stream.get_ref().set_read_timeout(Some(Duration::from_secs(15)))?;
        self.send(request)?;
        self.receive()
    }

    pub fn status(&mut self) -> io::Result<Status> {
        self.send(&Request::Status)?;
        self.next_status()
    }

    pub fn subscribe(mut self, metrics: bool) -> io::Result<Subscription> {
        self.send(&Request::Subscribe { metrics })?;
        self.stream.get_ref().set_read_timeout(None)?;
        Ok(Subscription(self))
    }

    fn next_status(&mut self) -> io::Result<Status> {
        match self.receive()? {
            Response::Status(status) => Ok(*status),
            Response::Error(e) => Err(io::Error::other(e)),
            Response::Done => Err(io::Error::other("resposta inesperada")),
        }
    }
}

pub struct Subscription(Client);

impl Iterator for Subscription {
    type Item = io::Result<Status>;
    /// Bloqueia até a próxima mudança; termina quando o serviço encerra.
    fn next(&mut self) -> Option<Self::Item> {
        match self.0.next_status() {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => None,
            other => Some(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bluetooth::Host,
        metrics::{MetricsSnapshot, Percentiles},
    };

    #[test]
    fn protocol_is_stable_json() {
        let text = serde_json::to_string(&Request::Switch { to: Some(Target::Tablet) }).unwrap();
        assert_eq!(text, r#"{"cmd":"switch","to":"tablet"}"#);
        let parsed: Request = serde_json::from_str(r#"{"cmd":"switch"}"#).unwrap();
        assert_eq!(parsed, Request::Switch { to: None });
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"apagar_tudo"}"#).is_err());
        let status = Response::Status(Box::default());
        let text = serde_json::to_string(&status).unwrap();
        assert_eq!(serde_json::from_str::<Response>(&text).unwrap(), status);
    }

    #[test]
    fn transport_estimate_prefers_the_measured_round_trip() {
        let mut status = Status::default();
        assert_eq!(status.estimated_transport_us(), None);
        status.bluetooth.host = Some(Host { interval_us: Some(15_000), ..Host::default() });
        assert_eq!(status.estimated_transport_us(), Some(7500.0));
        let round_trip = Percentiles { samples: 1, p50_us: 40e3, p99_us: 40e3, max_us: 40e3 };
        status.metrics =
            Some(MetricsSnapshot { round_trip: Some(round_trip), ..Default::default() });
        assert_eq!(status.estimated_transport_us(), Some(20_000.0));
    }
}
