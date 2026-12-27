//! O serviço completo em um diretório isolado, sem BlueZ e sem periféricos reais.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use input_share::{
    config::Config,
    ipc::{Client, Request, Response},
    router::Target,
};
use tempfile::TempDir;

/// Barramento D-Bus privado: nada do sistema real é tocado.
struct Rig {
    dir: TempDir,
    bus: Child,
    address: String,
    daemon: Option<Child>,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut bus = Command::new("dbus-daemon")
            .args([
                concat!("--config-file=", env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bus.conf"),
                "--nofork",
                "--print-address",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon é necessário para este teste");
        let mut address = String::new();
        BufReader::new(bus.stdout.take().unwrap()).read_line(&mut address).unwrap();
        let mut rig = Self { dir, bus, address: address.trim().to_owned(), daemon: None };
        rig.start();
        rig
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_input-share"));
        command
            .args(args)
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("DBUS_SYSTEM_BUS_ADDRESS", &self.address)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.address)
            .env_remove("NOTIFY_SOCKET")
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        command
    }

    fn start(&mut self) {
        self.daemon = Some(self.command(&["daemon"]).stderr(Stdio::null()).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Client::connect_to(&self.socket()).is_err() {
            assert!(Instant::now() < deadline, "o serviço não iniciou");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("input-share/control.sock")
    }

    fn config_path(&self) -> PathBuf {
        self.dir.path().join("config/input-share/config.toml")
    }

    fn client(&self) -> Client {
        Client::connect_to(&self.socket()).unwrap()
    }

    fn signal(&self, name: &str) {
        let pid = self.daemon.as_ref().unwrap().id().to_string();
        assert!(Command::new("kill").args(["-s", name, &pid]).status().unwrap().success());
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let daemon = self.daemon.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(status) = daemon.try_wait().unwrap() {
                self.daemon = None;
                return status;
            }
            assert!(Instant::now() < deadline, "o serviço não encerrou");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for child in self.daemon.iter_mut().chain([&mut self.bus]) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn socket_is_private_and_only_one_instance_runs() {
    let rig = Rig::new();
    assert_eq!(mode(&rig.socket()), 0o600);
    assert_eq!(mode(rig.socket().parent().unwrap()), 0o700);
    let second = rig.command(&["daemon"]).output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("já está em execução"));
    assert!(rig.client().status().is_ok(), "a primeira instância continua atendendo");
}

#[test]
fn settings_are_validated_saved_and_published() {
    let mut rig = Rig::new();
    let mut updates = rig.client().subscribe(false).unwrap();
    assert_eq!(updates.next().unwrap().unwrap().config, Config::default());

    let set = |key: &str, value: &str| {
        rig.client().call(&Request::Set { key: key.into(), value: value.into() }).unwrap()
    };
    assert_eq!(set("edge.enabled", "true"), Response::Done);
    // Outras mudanças, como o estado do Bluetooth, podem chegar antes.
    let mut next = updates.by_ref().take(5).map(Result::unwrap);
    assert!(next.any(|status| status.config.edge.enabled), "assinantes são avisados");
    assert_eq!(set("input.mouse_sensitivity", "1.5"), Response::Done);
    assert!(matches!(set("input.mouse_sensitivity", "999"), Response::Error(_)));
    assert!(matches!(set("hotkeys.toggle", "a"), Response::Error(_)));
    assert!(matches!(set("bluetooth.authorized", "[]"), Response::Error(_)));

    let saved = Config::load(&rig.config_path()).unwrap();
    assert!(saved.edge.enabled);
    assert_eq!(saved.input.mouse_sensitivity, 1.5);

    // Continua valendo depois de reiniciar.
    rig.signal("TERM");
    assert!(rig.wait_exit().success());
    rig.start();
    assert_eq!(rig.client().status().unwrap().config, saved);
}

#[test]
fn nothing_is_shared_without_an_authorized_tablet() {
    let rig = Rig::new();
    let mut client = rig.client();
    let error = |response| match response {
        Response::Error(e) => e,
        other => panic!("deveria falhar: {other:?}"),
    };
    let switch = Request::Switch { to: Some(Target::Tablet) };
    assert!(error(client.call(&switch).unwrap()).contains("nenhum tablet"));
    assert!(error(client.call(&Request::Connect).unwrap()).contains("pareie"));
    let address = "AA:BB:CC:DD:EE:FF".to_owned();
    assert!(error(client.call(&Request::Authorize { address }).unwrap()).contains("já pareado"));
    let status = client.status().unwrap();
    assert_eq!(status.target, Target::Computer);
    assert!(status.devices.iter().all(|d| !d.grabbed));
    assert!(status.bluetooth.problem.unwrap().contains("Bluetooth"));
    assert!(!status.history.is_empty(), "a falha fica no histórico");
}

#[test]
fn malformed_and_oversized_requests_do_not_disturb_the_service() {
    let rig = Rig::new();
    let mut stream = UnixStream::connect(rig.socket()).unwrap();
    stream.write_all(b"isto nao e json\n").unwrap();
    let mut line = String::new();
    BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
    assert!(line.contains("inválido"), "{line}");

    let mut stream = UnixStream::connect(rig.socket()).unwrap();
    let _ = stream.write_all(&vec![b'x'; 200 * 1024]);
    let mut line = String::new();
    // A conexão é fechada com dados não lidos; o importante é o serviço seguir vivo.
    let _ = BufReader::new(stream).read_line(&mut line);
    assert!(rig.client().status().is_ok());
}

#[test]
fn shutdown_paths_are_clean() {
    let mut rig = Rig::new();
    for signal in ["INT", "TERM", "HUP"] {
        rig.signal(signal);
        assert!(rig.wait_exit().success(), "SIG{signal}");
        assert!(!rig.socket().exists(), "SIG{signal} deixou o socket");
        rig.start();
    }
    assert_eq!(rig.client().call(&Request::Shutdown).unwrap(), Response::Done);
    assert!(rig.wait_exit().success());

    // Encerramento abrupto: a trava some com o processo e o socket velho não atrapalha.
    rig.start();
    rig.signal("KILL");
    assert!(!rig.wait_exit().success());
    assert!(rig.socket().exists());
    rig.start();
    assert!(rig.client().status().is_ok());
}

#[test]
fn invalid_configuration_is_never_overwritten() {
    let mut rig = Rig::new();
    rig.signal("TERM");
    rig.wait_exit();
    std::fs::create_dir_all(rig.config_path().parent().unwrap()).unwrap();
    std::fs::write(rig.config_path(), "[edge]\nenabled = talvez\n").unwrap();
    let output = rig.command(&["daemon"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("configuração inválida"));
    let text = std::fs::read_to_string(rig.config_path()).unwrap();
    assert_eq!(text, "[edge]\nenabled = talvez\n");
}

#[test]
fn command_line_talks_to_the_service() {
    let mut rig = Rig::new();
    let run = |args: &[&str]| {
        let output = rig.command(args).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        (output.status.success(), text)
    };
    let (ok, text) = run(&["status"]);
    assert!(ok && text.contains("computador") && text.contains("ctrl+alt+space"), "{text}");
    let (ok, text) = run(&["status", "--waybar"]);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(ok && json["class"] == "disconnected", "{text}");
    let (ok, text) = run(&["switch", "tablet"]);
    assert!(!ok && text.contains("nenhum tablet"), "{text}");
    assert!(run(&["config", "set", "edge.side", "left"]).0);
    assert!(run(&["config", "show"]).1.contains("side = \"left\""));
    assert!(run(&["stop"]).0);
    let (ok, text) = run(&["status"]);
    assert!(!ok && text.contains("não está em execução"), "{text}");
    assert!(run(&["status", "--waybar"]).0, "a barra não pode falhar com o serviço parado");
    rig.wait_exit();
}
