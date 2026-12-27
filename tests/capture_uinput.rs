//! Integração com o kernel usando periféricos virtuais (uinput).
//!
//! Exige acesso a /dev/uinput e /dev/input; por isso são ignorados por padrão:
//! `cargo test --test capture_uinput -- --ignored --test-threads=1`
//!
//! A captura é restrita aos nós criados aqui: os periféricos reais da máquina
//! nunca são tocados. Antes da captura só são emitidas teclas sem efeito (F20-F24).

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

use evdev::{AttributeSet, Device, InputEvent, KeyCode, RelativeAxisCode, uinput::VirtualDevice};
use input_share::{
    capture::{Capture, Command, Event, Options, Reason, SwitchError, device::probe},
    config::Config,
    edge::{Monitor, PointerSource},
    metrics::Metrics,
    outbox::{Next, Outbox, Report},
    router::Target,
};
use tokio::sync::mpsc::UnboundedReceiver;

const F20: u16 = 190;
const F21: u16 = 191;
const F22: u16 = 192;
const KEY_A: u16 = 30;

struct FakePointer(Arc<Mutex<(f64, f64)>>);

impl PointerSource for FakePointer {
    fn cursor(&mut self) -> Option<(f64, f64)> {
        Some(*self.0.lock().unwrap())
    }
    fn monitors(&mut self) -> &[Monitor] {
        &[Monitor { x: 0.0, y: 0.0, width: 1600.0, height: 900.0 }]
    }
}

struct Virtual {
    device: VirtualDevice,
    path: PathBuf,
}

impl Virtual {
    fn emit(&mut self, events: &[(u16, u16, i32)]) {
        let events: Vec<_> = events.iter().map(|&(t, c, v)| InputEvent::new(t, c, v)).collect();
        self.device.emit(&events).unwrap();
    }
    fn key(&mut self, code: u16, pressed: bool) {
        self.emit(&[(1, code, pressed as i32)]);
    }
    fn is_grabbed(&self) -> bool {
        // Uma segunda captura falha com EBUSY enquanto a primeira existir.
        Device::open(&self.path).unwrap().grab().is_err()
    }
}

fn wait_node(device: &mut VirtualDevice) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(Ok(path)) = device.enumerate_dev_nodes_blocking().unwrap().next()
            && Device::open(&path).is_ok()
        {
            return path;
        }
        assert!(Instant::now() < deadline, "nó do uinput não apareceu");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn keyboard() -> Virtual {
    let keys: AttributeSet<KeyCode> = (1..=248).map(KeyCode::new).collect();
    let mut device = VirtualDevice::builder()
        .unwrap()
        .name("InputShare teste teclado")
        .with_keys(&keys)
        .unwrap()
        .build()
        .unwrap();
    let path = wait_node(&mut device);
    Virtual { device, path }
}

fn mouse() -> Virtual {
    let buttons: AttributeSet<KeyCode> = (0x110..=0x114).map(KeyCode::new).collect();
    let axes: AttributeSet<RelativeAxisCode> =
        [0, 1, 6, 8].into_iter().map(RelativeAxisCode).collect();
    let mut device = VirtualDevice::builder()
        .unwrap()
        .name("InputShare teste mouse")
        .with_keys(&buttons)
        .unwrap()
        .with_relative_axes(&axes)
        .unwrap()
        .build()
        .unwrap();
    let path = wait_node(&mut device);
    Virtual { device, path }
}

struct Rig {
    keyboard: Virtual,
    mouse: Virtual,
    capture: Capture,
    events: UnboundedReceiver<Event>,
    outbox: Arc<Outbox>,
    metrics: Arc<Metrics>,
    cursor: Arc<Mutex<(f64, f64)>>,
}

impl Rig {
    fn new(edit: impl FnOnce(&mut Config)) -> Self {
        let (keyboard, mouse) = (keyboard(), mouse());
        let mut config = Config::default();
        config.hotkeys.toggle = "f21".parse().unwrap();
        config.hotkeys.emergency = "f22".parse().unwrap();
        edit(&mut config);
        let metrics = Arc::<Metrics>::default();
        let outbox = Arc::new(Outbox::new(metrics.clone()));
        let cursor = Arc::new(Mutex::new((800.0, 450.0)));
        let options = Options {
            allow_virtual: true,
            only: Some(vec![keyboard.path.clone(), mouse.path.clone()]),
            pointer: Box::new(FakePointer(cursor.clone())),
            ..Options::default()
        };
        let (capture, events) =
            Capture::spawn(options, Arc::new(config), outbox.clone(), metrics.clone()).unwrap();
        Self { keyboard, mouse, capture, events, outbox, metrics, cursor }
    }

    fn ready(edit: impl FnOnce(&mut Config)) -> Self {
        let mut rig = Self::new(edit);
        rig.capture.send(Command::RemoteReady(true));
        rig.sync();
        rig
    }

    /// Espera a thread processar tudo o que já foi enviado; devolve os eventos.
    fn sync(&mut self) -> Vec<Event> {
        std::thread::sleep(Duration::from_millis(15));
        self.capture.send(Command::Ping);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut seen = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(Event::Pong) => return seen,
                Ok(Event::Devices(_)) => {}
                Ok(event) => seen.push(event),
                Err(_) => {
                    assert!(Instant::now() < deadline, "a thread de captura travou");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    fn reports(&self) -> Vec<Report> {
        let mut out = Vec::new();
        while let Next::Send { report, .. } = self.outbox.next(Instant::now(), Duration::ZERO) {
            out.push(report);
        }
        out
    }

    fn go_to_tablet(&mut self) {
        self.capture.send(Command::Switch(Target::Tablet, Reason::User));
        assert_eq!(self.sync(), [Event::Target(Target::Tablet, Reason::User)]);
        self.reports();
    }
}

fn is_neutral(reports: &[Report]) -> bool {
    reports.len() >= 3
        && reports[reports.len() - 3..].iter().all(|r| r.bytes().iter().all(|&b| b == 0))
}

#[test]
#[ignore = "exige uinput"]
fn grabs_only_while_controlling_the_tablet() {
    let mut rig = Rig::ready(|_| {});
    assert!(!rig.keyboard.is_grabbed() && !rig.mouse.is_grabbed());
    rig.go_to_tablet();
    assert!(rig.keyboard.is_grabbed() && rig.mouse.is_grabbed());

    rig.keyboard.key(KEY_A, true);
    rig.keyboard.key(KEY_A, false);
    rig.mouse.emit(&[(2, 0, 7), (2, 1, -3), (2, 8, 1)]);
    rig.sync();
    let reports = rig.reports();
    assert_eq!(reports.len(), 3);
    assert_eq!(reports[0].bytes()[1], 0x04);
    assert_eq!(reports[1].bytes()[1], 0);
    assert_eq!(reports[2].bytes(), [0, 7, 0, 0xfd, 0xff, 1, 0]);

    rig.capture.send(Command::Switch(Target::Computer, Reason::User));
    assert_eq!(rig.sync(), [Event::Target(Target::Computer, Reason::User)]);
    assert!(!rig.keyboard.is_grabbed() && !rig.mouse.is_grabbed());
    assert!(is_neutral(&rig.reports()));
}

#[test]
#[ignore = "exige uinput"]
fn hotkey_waits_for_release_then_toggles_back() {
    let mut rig = Rig::ready(|_| {});
    rig.keyboard.key(F21, true);
    assert_eq!(rig.sync(), []);
    assert!(!rig.keyboard.is_grabbed(), "capturou com a tecla pressionada");
    // Desistir enquanto espera precisa responder a quem pediu.
    rig.capture.send(Command::Switch(Target::Computer, Reason::User));
    assert_eq!(rig.sync(), [Event::SwitchFailed(SwitchError::Cancelled)]);
    rig.keyboard.key(F21, false);
    assert_eq!(rig.sync(), [], "a alternância cancelada não pode acontecer depois");
    rig.keyboard.key(F21, true);
    rig.keyboard.key(F21, false);
    assert_eq!(rig.sync(), [Event::Target(Target::Tablet, Reason::User)]);
    assert!(rig.keyboard.is_grabbed());
    rig.keyboard.key(F21, true);
    assert_eq!(rig.sync(), [Event::Target(Target::Computer, Reason::User)]);
    rig.keyboard.key(F21, false);
}

#[test]
#[ignore = "exige uinput"]
fn emergency_and_disconnection_release_everything() {
    let mut rig = Rig::ready(|_| {});
    rig.go_to_tablet();
    rig.keyboard.key(KEY_A, true);
    rig.keyboard.key(F22, true);
    assert_eq!(rig.sync(), [Event::Target(Target::Computer, Reason::Emergency)]);
    assert!(!rig.keyboard.is_grabbed() && !rig.mouse.is_grabbed());
    assert!(is_neutral(&rig.reports()));
    rig.keyboard.key(KEY_A, false);
    rig.keyboard.key(F22, false);
    rig.sync();

    rig.go_to_tablet();
    rig.capture.send(Command::RemoteReady(false));
    assert_eq!(rig.sync(), [Event::Target(Target::Computer, Reason::Disconnected)]);
    assert!(!rig.keyboard.is_grabbed() && !rig.mouse.is_grabbed());
    rig.capture.send(Command::Toggle);
    assert_eq!(rig.sync(), [Event::SwitchFailed(SwitchError::NotReady)]);
}

#[test]
#[ignore = "exige uinput"]
fn congestion_returns_control() {
    let mut rig = Rig::ready(|_| {});
    rig.go_to_tablet();
    for i in 0..300 {
        rig.keyboard.key(KEY_A, i % 2 == 0);
        // Mais rápido que isto, o próprio evdev descarta eventos (SYN_DROPPED).
        std::thread::sleep(Duration::from_micros(300));
    }
    assert_eq!(rig.sync(), [Event::Target(Target::Computer, Reason::LinkStalled)]);
    assert!(!rig.keyboard.is_grabbed());
    assert!(is_neutral(&rig.reports()));
}

#[test]
#[ignore = "exige uinput"]
fn unplugging_releases_keys_and_the_last_device_returns_control() {
    let mut rig = Rig::ready(|_| {});
    rig.go_to_tablet();
    rig.keyboard.key(KEY_A, true);
    rig.sync();
    assert_eq!(rig.reports().last().unwrap().bytes()[1], 0x04);
    // Criados antes, para que não reutilizem os nós removidos.
    let (spare_a, spare_b) = (mouse(), mouse());
    drop(std::mem::replace(&mut rig.keyboard, spare_a));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.sync(), []);
    assert!(rig.reports().last().unwrap().bytes().iter().all(|&b| b == 0), "tecla presa");
    drop(std::mem::replace(&mut rig.mouse, spare_b));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.sync(), [Event::Target(Target::Computer, Reason::NoDevices)]);
}

#[test]
#[ignore = "exige uinput"]
fn excluded_device_stays_with_the_computer() {
    let mut rig = Rig::ready(|_| {});
    let id = probe(&rig.mouse.path, true).unwrap().unwrap().id;
    let mut config = Config::default();
    config.input.excluded.push(id);
    rig.capture.send(Command::Config(Arc::new(config)));
    rig.go_to_tablet();
    assert!(rig.keyboard.is_grabbed());
    assert!(!rig.mouse.is_grabbed());
}

#[test]
#[ignore = "exige uinput"]
fn edge_switches_and_shutdown_releases() {
    let mut rig = Rig::ready(|c| {
        c.edge.enabled = true;
        c.edge.dwell_ms = 30;
        c.edge.push = 1;
    });
    // O cursor real também recebe estes pixels: um para lá, um para cá.
    rig.mouse.emit(&[(2, 0, 1)]);
    assert_eq!(rig.sync(), [], "longe da borda");
    *rig.cursor.lock().unwrap() = (1599.0, 450.0);
    for _ in 0..4 {
        rig.mouse.emit(&[(2, 0, 1)]);
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(rig.sync(), [Event::Target(Target::Tablet, Reason::Edge)]);
    assert!(rig.mouse.is_grabbed());
    rig.capture.shutdown();
    assert!(!rig.mouse.is_grabbed() && !rig.keyboard.is_grabbed());
    rig.mouse.emit(&[(2, 0, -5)]);
}

#[test]
#[ignore = "exige uinput"]
fn idle_thread_reads_nothing_until_a_tablet_is_ready() {
    let mut rig = Rig::new(|_| {});
    rig.keyboard.key(F20, true);
    rig.keyboard.key(F21, true);
    rig.keyboard.key(F21, false);
    rig.keyboard.key(F20, false);
    assert_eq!(rig.sync(), []);
    assert_eq!(rig.metrics.events.load(Ordering::Relaxed), 0);
}

#[test]
#[ignore = "exige uinput"]
fn touchpad_motion_and_scroll_reach_the_tablet() {
    use evdev::{AbsInfo, AbsoluteAxisCode, PropType, UinputAbsSetup};
    let keys: AttributeSet<KeyCode> =
        [0x110, 0x145, 0x14a, 0x14d].into_iter().map(KeyCode::new).collect();
    let props: AttributeSet<PropType> =
        [PropType::POINTER, PropType::BUTTONPAD].into_iter().collect();
    let mut builder = VirtualDevice::builder()
        .unwrap()
        .name("InputShare teste touchpad")
        .with_keys(&keys)
        .unwrap()
        .with_properties(&props)
        .unwrap();
    for (code, max, resolution) in [
        (0x00, 3000, 30),
        (0x01, 2000, 30),
        (0x2f, 4, 0),
        (0x35, 3000, 30),
        (0x36, 2000, 30),
        (0x39, 65535, 0),
    ] {
        let info = AbsInfo::new(0, 0, max, 0, 0, resolution);
        builder =
            builder.with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode(code), info)).unwrap();
    }
    let mut device = builder.build().unwrap();
    let path = wait_node(&mut device);
    let mut pad = Virtual { device, path };

    let mut rig = Rig::ready(|_| {});
    // Uma segunda captura, restrita ao touchpad.
    let options = Options {
        allow_virtual: true,
        only: Some(vec![pad.path.clone()]),
        pointer: Box::new(FakePointer(rig.cursor.clone())),
        ..Options::default()
    };
    let (capture, events) = Capture::spawn(
        options,
        Arc::new(Config::default()),
        rig.outbox.clone(),
        rig.metrics.clone(),
    )
    .unwrap();
    rig.capture = capture;
    rig.events = events;
    rig.capture.send(Command::RemoteReady(true));
    rig.go_to_tablet();
    assert!(pad.is_grabbed());

    let sum = |rig: &Rig| {
        rig.reports().iter().fold((0i32, 0i32), |acc, r| {
            let b = r.bytes();
            (acc.0 + i16::from_le_bytes([b[1], b[2]]) as i32, acc.1 + b[5] as i8 as i32)
        })
    };
    // Um dedo para a direita.
    pad.emit(&[
        (3, 0x2f, 0),
        (3, 0x39, 1),
        (3, 0x35, 800),
        (3, 0x36, 1000),
        (1, 0x14a, 1),
        (1, 0x145, 1),
        (3, 0, 800),
        (3, 1, 1000),
    ]);
    for i in 1..40 {
        std::thread::sleep(Duration::from_millis(8));
        pad.emit(&[(3, 0x35, 800 + i * 25), (3, 0, 800 + i * 25)]);
    }
    pad.emit(&[(3, 0x39, -1), (1, 0x14a, 0), (1, 0x145, 0)]);
    rig.sync();
    let (dx, _) = sum(&rig);
    assert!(dx > 50, "movimento do touchpad não chegou: {dx}");

    // Dois dedos para baixo: rolagem.
    std::thread::sleep(Duration::from_millis(300));
    pad.emit(&[
        (3, 0x2f, 0),
        (3, 0x39, 2),
        (3, 0x35, 1000),
        (3, 0x36, 500),
        (3, 0x2f, 1),
        (3, 0x39, 3),
        (3, 0x35, 1700),
        (3, 0x36, 500),
        (1, 0x14a, 1),
        (1, 0x14d, 1),
        (3, 0, 1000),
        (3, 1, 500),
    ]);
    for i in 1..40 {
        std::thread::sleep(Duration::from_millis(8));
        let y = 500 + i * 30;
        pad.emit(&[(3, 0x2f, 0), (3, 0x36, y), (3, 0x2f, 1), (3, 0x36, y), (3, 1, y)]);
    }
    rig.sync();
    let (_, wheel) = sum(&rig);
    assert!(wheel < 0, "rolagem do touchpad não chegou: {wheel}");
    rig.capture.send(Command::Switch(Target::Computer, Reason::User));
    rig.sync();
    assert!(!pad.is_grabbed());
}

#[test]
#[ignore = "exige uinput"]
fn capture_latency_is_below_one_millisecond() {
    let mut rig = Rig::ready(|_| {});
    rig.go_to_tablet();
    for i in 0..2000 {
        rig.mouse.emit(&[(2, 0, 1 + i % 3)]);
        std::thread::sleep(Duration::from_micros(500));
    }
    rig.sync();
    let summary = rig.metrics.capture.summary().unwrap();
    println!("captura (kernel → fila): {summary:?}");
    assert!(summary.samples >= 1900);
    assert!(summary.p50_us < 1000.0 && summary.p99_us < 2000.0, "{summary:?}");
}
