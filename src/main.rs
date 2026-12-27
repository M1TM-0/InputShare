//! Linha de comando e ponto de entrada do serviço.

mod benchmark;
mod diagnose;

use std::{
    io::{self, IsTerminal, Write},
    process::{Command as Process, ExitCode},
    time::{Duration, Instant},
};

use clap::{Parser, Subcommand, ValueEnum};
use input_share::{
    bluetooth::{BtStatus, RemoteDevice},
    capture::{
        self,
        device::{self, DeviceInfo},
    },
    config::Config,
    daemon, history,
    ipc::{Client, Request, Response, Status, reason_text, runtime_dir},
    router::Target,
};

pub type Error = Box<dyn std::error::Error>;

const UNIT: &str = "input-share.service";
const HELP: &str = "\
{about}

Uso: {usage}

Comandos:
{subcommands}

Opções:
{options}
";

#[derive(Parser)]
#[command(name = "input-share", version, about = "Compartilha o teclado e o mouse deste computador com um tablet Android por Bluetooth.", help_template = HELP, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Mostra o estado atual
    Status {
        /// Estado completo em JSON
        #[arg(long)]
        json: bool,
        /// Formato para um módulo personalizado do Waybar
        #[arg(long, conflicts_with = "json")]
        waybar: bool,
        /// Continua mostrando a cada mudança
        #[arg(long)]
        follow: bool,
    },
    /// Lista tablets, teclados e mouses
    Devices,
    /// Busca dispositivos Bluetooth próximos
    Scan {
        /// Duração em segundos
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=120))]
        seconds: u32,
    },
    /// Pareia um tablet (o pedido parte do tablet)
    Pair,
    /// Fica disponível para o tablet autorizado se conectar
    Connect,
    /// Desconecta o tablet e deixa de aguardá-lo
    Disconnect,
    /// Alterna entre o computador e o tablet
    Switch {
        /// Destino; sem ele, alterna
        to: Option<Destination>,
    },
    /// Autoriza um dispositivo já pareado
    Authorize { address: String },
    /// Apaga o pareamento e a autorização de um dispositivo
    Forget { address: String },
    /// Inclui ou exclui um teclado ou mouse
    Input {
        /// Identificador mostrado por “devices”
        id: String,
        state: Toggle,
    },
    /// Mostra ou altera a configuração
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Verifica compatibilidade, permissões e erros
    Diagnose,
    /// Mede a latência interna com um mouse virtual
    Benchmark {
        /// Quantidade de amostras
        #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u32).range(100..=20_000))]
        samples: u32,
        /// Mostra as medições do uso real por alguns segundos, em vez do teste sintético
        #[arg(long)]
        live: bool,
    },
    /// Inicia o serviço
    Start,
    /// Encerra o serviço
    Stop,
    /// Liga ou desliga o início automático com a sessão
    Autostart { state: Toggle },
    /// Gera regras udev só para os teclados e mouses deste computador
    UdevRules,
    /// Executa o serviço em primeiro plano (usado pelo systemd)
    Daemon,
}

#[derive(Clone, Copy, ValueEnum)]
enum Destination {
    /// Computador
    #[value(alias = "computador", alias = "pc")]
    Computer,
    /// Tablet
    Tablet,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Toggle {
    On,
    Off,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Mostra toda a configuração
    Show,
    /// Mostra o caminho do arquivo
    Path,
    /// Altera um valor, por exemplo: edge.enabled true
    Set { key: String, value: String },
}

fn main() -> ExitCode {
    // Fechar o leitor ("| head") não é um erro a relatar.
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Error> {
    match command {
        Command::Daemon => run_daemon(),
        Command::Status { json, waybar, follow } => status(json, waybar, follow),
        Command::Devices => {
            match Client::connect().and_then(|mut c| c.status()) {
                Ok(status) => {
                    print_remote(&status.bluetooth);
                    print_inputs(&status.devices);
                }
                Err(_) => {
                    println!(
                        "O serviço não está em execução: mostrando só os periféricos locais.\n"
                    );
                    print_inputs(&device::scan().devices);
                }
            }
            Ok(())
        }
        Command::Scan { seconds } => scan(seconds),
        Command::Pair => pair(),
        Command::Connect => {
            request(Request::Connect)?;
            println!(
                "Aguardando o tablet. Se ele não conectar sozinho, abra o Bluetooth no tablet e toque neste computador."
            );
            Ok(())
        }
        Command::Disconnect => request(Request::Disconnect),
        Command::Switch { to } => request(Request::Switch {
            to: to.map(|d| match d {
                Destination::Computer => Target::Computer,
                Destination::Tablet => Target::Tablet,
            }),
        }),
        Command::Authorize { address } => request(Request::Authorize { address }),
        Command::Forget { address } => {
            request(Request::Forget { address })?;
            println!("Removido deste computador. No tablet, use “Esquecer” para este computador.");
            Ok(())
        }
        Command::Input { id, state } => {
            let mut client = connect()?;
            if !client.status()?.devices.iter().any(|d| d.id == id) {
                return Err(format!("nenhum periférico com o identificador {id}").into());
            }
            expect_done(client.call(&Request::SelectDevice { id, selected: state == Toggle::On })?)
        }
        Command::Config { action } => config(action.unwrap_or(ConfigAction::Show)),
        Command::Diagnose => diagnose::run(),
        Command::Benchmark { live: true, .. } => benchmark::live(connect()?),
        Command::Benchmark { samples, .. } => benchmark::synthetic(samples),
        Command::Start => start(),
        Command::Stop => match Client::connect() {
            Ok(mut client) => expect_done(client.call(&Request::Shutdown)?),
            Err(_) => {
                println!("O serviço já está parado.");
                Ok(())
            }
        },
        Command::Autostart { state } => {
            systemctl(if state == Toggle::On { "enable" } else { "disable" })
        }
        Command::UdevRules => {
            let scan = device::scan();
            if scan.devices.is_empty() {
                return Err("nenhum teclado ou mouse encontrado".into());
            }
            print!("{}", device::udev_rules(&scan.devices));
            Ok(())
        }
    }
}

fn run_daemon() -> Result<(), Error> {
    if rustix::process::geteuid().is_root() {
        return Err("não execute como root: o serviço pertence ao seu usuário".into());
    }
    // A memória passa pelo que é digitado: sem despejo em disco nem leitura por
    // outros programas do usuário.
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    let level = std::env::var("INPUT_SHARE_LOG").ok().and_then(|l| l.parse().ok());
    let history = history::init_logging(level.unwrap_or(tracing::Level::INFO));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let system = zbus::Connection::system().await?;
        daemon::run(daemon::Options {
            config_path: Config::default_path(),
            runtime_dir: runtime_dir()?,
            capture: capture::Options::default(),
            system,
            session: zbus::Connection::session().await.ok(),
            links: None,
            history,
        })
        .await?;
        Ok(())
    })
}

pub fn connect() -> Result<Client, Error> {
    Client::connect().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "o serviço não está em execução; use “input-share start”".into()
        }
        _ => e.into(),
    })
}

fn expect_done(response: Response) -> Result<(), Error> {
    match response {
        Response::Error(e) => Err(e.into()),
        _ => Ok(()),
    }
}

fn request(request: Request) -> Result<(), Error> {
    expect_done(connect()?.call(&request)?)
}

fn systemctl(action: &str) -> Result<(), Error> {
    let status = Process::new("systemctl").args(["--user", action, UNIT]).status()?;
    if status.success() {
        return Ok(());
    }
    Err(format!("“systemctl --user {action} {UNIT}” falhou; o pacote está instalado?").into())
}

fn start() -> Result<(), Error> {
    if Client::connect().is_ok() {
        println!("O serviço já está em execução.");
        return Ok(());
    }
    systemctl("start")
}

// --- Exibição --------------------------------------------------------------------------

fn status(json: bool, waybar: bool, follow: bool) -> Result<(), Error> {
    if !follow {
        let result = Client::connect().and_then(|mut c| c.status());
        return match result {
            Ok(status) => print_status(&status, json, waybar),
            Err(_) if waybar => print_waybar(None),
            Err(_) => connect()?.status().map(drop).map_err(Into::into),
        };
    }
    loop {
        match Client::connect().and_then(|c| c.subscribe(json)) {
            Ok(updates) => {
                for status in updates {
                    print_status(&status?, json, waybar)?;
                }
            }
            Err(_) if waybar => {}
            Err(_) => return connect().map(drop),
        }
        if !waybar {
            return Ok(());
        }
        // O módulo da barra sobrevive a reinícios do serviço.
        print_waybar(None)?;
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn print_status(status: &Status, json: bool, waybar: bool) -> Result<(), Error> {
    if waybar {
        return print_waybar(Some(status));
    }
    let mut out = io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::to_string(status)?)?;
        return Ok(());
    }
    let bluetooth = &status.bluetooth;
    writeln!(out, "{}", status.summary())?;
    let controlled = match status.target {
        Target::Computer => "computador",
        Target::Tablet => "tablet",
    };
    write!(out, "  Controle:   {controlled}")?;
    match status.reason {
        Some(reason) => writeln!(out, " ({})", reason_text(reason))?,
        None => writeln!(out)?,
    }
    match &bluetooth.adapter {
        Some(a) => writeln!(out, "  Bluetooth:  {} ({}), {}", a.name, a.id, on_off(a.powered))?,
        None => writeln!(out, "  Bluetooth:  indisponível")?,
    }
    if let Some(problem) = &bluetooth.problem {
        writeln!(out, "  Atenção:    {problem}")?;
    }
    writeln!(out, "  Alternar:   {}", status.config.hotkeys.toggle)?;
    writeln!(out, "  Emergência: {}", status.config.hotkeys.emergency)?;
    out.flush()?;
    Ok(())
}

fn on_off(on: bool) -> &'static str {
    if on { "ligado" } else { "desligado" }
}

fn print_waybar(status: Option<&Status>) -> Result<(), Error> {
    let (class, text, tooltip) = match status {
        None => ("stopped", "", "Input Share parado".to_owned()),
        Some(s) => match (s.target, s.bluetooth.is_ready()) {
            (Target::Tablet, _) => ("tablet", "TABLET", s.summary()),
            (_, true) => ("connected", "PC", s.summary()),
            _ => ("disconnected", "–", s.summary()),
        },
    };
    // O Waybar interpreta marcação Pango; o nome do tablet vem de fora.
    let tooltip = tooltip.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let line = serde_json::json!({
        "text": text, "alt": class, "class": class, "tooltip": tooltip,
    });
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()?;
    Ok(())
}

fn print_remote(bluetooth: &BtStatus) {
    let list = |title: &str, filter: &dyn Fn(&RemoteDevice) -> bool| {
        println!("{title}");
        let mut empty = true;
        for d in bluetooth.devices.iter().filter(|d| filter(d)) {
            empty = false;
            let signal = d.rssi.map_or(String::new(), |r| format!("  {r} dBm"));
            let connected = if d.connected { "  conectado" } else { "" };
            println!("  {}  {}{connected}{signal}", d.address, d.name);
        }
        if empty {
            println!("  nenhum");
        }
        println!();
    };
    list("Tablets autorizados", &|d| d.authorized);
    list("Outros dispositivos pareados", &|d| d.paired && !d.authorized);
    if bluetooth.devices.iter().any(|d| !d.paired && !d.authorized) {
        list("Encontrados por perto", &|d| !d.paired && !d.authorized);
    }
}

fn print_inputs(devices: &[DeviceInfo]) {
    println!("Teclados e mouses deste computador");
    if devices.is_empty() {
        println!("  nenhum (veja “input-share diagnose”)");
    }
    for d in devices {
        let mark = if d.selected { "x" } else { " " };
        println!("  [{mark}] {} — {}, {}", d.name, d.kind, d.bus);
        println!("      {}", d.id);
        if let Some(e) = &d.error {
            println!("      erro: {e}");
        }
    }
}

// --- Ações com espera ---------------------------------------------------------------------

fn scan(seconds: u32) -> Result<(), Error> {
    let mut client = connect()?;
    expect_done(client.call(&Request::Scan { seconds })?)?;
    println!("Buscando por {seconds} s…");
    std::thread::sleep(Duration::from_secs(seconds as u64));
    let status = client.status()?;
    print_remote(&status.bluetooth);
    Ok(())
}

fn pair() -> Result<(), Error> {
    if !io::stdin().is_terminal() {
        return Err("o pareamento exige confirmação em um terminal ou na janela".into());
    }
    let mut client = connect()?;
    let known: Vec<String> =
        client.status()?.config.bluetooth.authorized.into_iter().map(|d| d.address).collect();
    let updates = Client::connect()?.subscribe(false)?;
    expect_done(client.call(&Request::Pair { active: true })?)?;
    let started = Instant::now();
    let mut announced = false;
    let mut asked = None;
    for status in updates {
        let status = status?;
        let bluetooth = &status.bluetooth;
        let new = status.config.bluetooth.authorized.iter().find(|d| !known.contains(&d.address));
        if let Some(device) = new {
            println!("{} pareado e autorizado.", device.name);
            return Ok(());
        }
        if bluetooth.pairing && bluetooth.advertising && !announced {
            announced = true;
            let name = bluetooth.adapter.as_ref().map_or("este computador", |a| &a.name);
            println!(
                "No tablet: Configurações → Dispositivos conectados → Parear novo dispositivo → “{name}”."
            );
            println!("Aguardando por 3 minutos (Ctrl+C cancela)…");
        }
        if let Some(request) = &bluetooth.pairing_request {
            if asked.as_ref() != Some(request) {
                asked = Some(request.clone());
                print!("{}: o código no tablet é {}? [s/N] ", request.name, request.passkey);
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                let accept = matches!(answer.trim().to_lowercase().as_str(), "s" | "sim");
                expect_done(client.call(&Request::ConfirmPairing { accept })?)?;
            }
        } else if !bluetooth.pairing && (announced || started.elapsed() > Duration::from_secs(3)) {
            // O tablet pode já estar na lista: parear de novo não o torna “novo”.
            if asked.is_some() && bluetooth.host.is_some() {
                println!("Tablet pareado novamente.");
                return Ok(());
            }
            let reason = bluetooth.problem.clone();
            return Err(reason.unwrap_or_else(|| "o pareamento não foi concluído".into()).into());
        }
    }
    Err("o serviço encerrou".into())
}

fn config(action: ConfigAction) -> Result<(), Error> {
    let path = Config::default_path();
    match action {
        ConfigAction::Path => println!("{}", path.display()),
        ConfigAction::Show => print!("{}", toml::to_string_pretty(&Config::load(&path)?)?),
        ConfigAction::Set { key, value } => match Client::connect() {
            Ok(mut client) => expect_done(client.call(&Request::Set { key, value })?)?,
            Err(_) => Config::load(&path)?.with_value(&key, &value)?.save(&path)?,
        },
    }
    Ok(())
}
