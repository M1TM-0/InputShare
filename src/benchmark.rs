//! Medição da latência interna.
//!
//! O teste sintético percorre o caminho real — kernel, captura, fila e barramento
//! D-Bus do sistema — com um mouse virtual, e termina em uma segunda conexão que
//! faz o papel do BlueZ. O rádio e o tablet ficam de fora, e isso é dito na saída.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use evdev::{
    AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode, uinput::VirtualDevice,
};
use futures_util::StreamExt;
use input_share::{
    bluetooth::{self, Link},
    capture::{self, Capture, Reason},
    config::Config,
    edge::{Monitor, PointerSource},
    ipc::{Client, Request},
    metrics::{Histogram, Metrics, describe},
    outbox::Outbox,
    router::Target,
};
use tokio::time::timeout;
use zbus::{Connection, MessageStream};

use crate::{Error, diagnose};

struct NoPointer;

impl PointerSource for NoPointer {
    fn cursor(&mut self) -> Option<(f64, f64)> {
        None
    }
    fn monitors(&mut self) -> &[Monitor] {
        &[]
    }
}

fn virtual_mouse() -> Result<(VirtualDevice, PathBuf), Error> {
    let buttons =
        AttributeSet::from_iter([KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_SIDE]);
    let axes = AttributeSet::from_iter([RelativeAxisCode::REL_X, RelativeAxisCode::REL_Y]);
    let mut mouse = VirtualDevice::builder()?
        .name("Input Share benchmark")
        .with_keys(&buttons)?
        .with_relative_axes(&axes)?
        .build()?;
    let node =
        mouse.enumerate_dev_nodes_blocking()?.next().ok_or("nó virtual não encontrado")??;
    // Aguarda o udev aplicar as permissões.
    let deadline = Instant::now() + Duration::from_secs(3);
    while evdev::Device::open(&node).is_err() {
        if Instant::now() > deadline {
            return Err(format!("sem permissão para ler {}", node.display()).into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok((mouse, node))
}

pub fn synthetic(samples: u32) -> Result<(), Error> {
    let (mut mouse, node) = virtual_mouse()
        .map_err(|e| format!("não foi possível criar o mouse virtual em /dev/uinput: {e}"))?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async move {
        let receiver = Connection::system().await?;
        let destination: &'static str =
            receiver.unique_name().ok_or("sem nome no barramento")?.to_string().leak();
        let mut signals = MessageStream::from(&receiver);

        let metrics = Arc::<Metrics>::default();
        let outbox = Arc::new(Outbox::new(metrics.clone()));
        let options = capture::Options {
            allow_virtual: true,
            only: Some(vec![node]),
            pointer: Box::new(NoPointer),
            ..capture::Options::default()
        };
        let config = Arc::new(Config::default());
        let (mut capture, mut events) =
            Capture::spawn(options, config, outbox.clone(), metrics.clone())?;
        let (stalls, _stalled) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(bluetooth::pump(
            Connection::system().await?,
            destination,
            outbox,
            Arc::new(Link::opened()),
            metrics.clone(),
            stalls,
        ));
        capture.send(capture::Command::RemoteReady(true));
        capture.send(capture::Command::Switch(Target::Tablet, Reason::User));
        loop {
            match timeout(Duration::from_secs(5), events.recv()).await?.ok_or("captura encerrou")? {
                capture::Event::Target(Target::Tablet, _) => break,
                capture::Event::SwitchFailed(e) => return Err(e.into()),
                _ => {}
            }
        }

        println!("Medindo {samples} cliques e {samples} movimentos com um mouse virtual…\n");
        let mut expect = async |mouse: &mut VirtualDevice, event: InputEvent, value: [u8; 7]| {
            let started = Instant::now();
            mouse.emit(&[event])?;
            loop {
                let message = timeout(Duration::from_secs(2), signals.next())
                    .await?
                    .ok_or("barramento encerrou")??;
                let body = message.body();
                type Changed = (String, HashMap<String, zbus::OwnedVariant>, Vec<String>);
                let Ok((_, changed, _)) = body.deserialize::<Changed>() else { continue };
                let received = changed.get("Value").cloned().and_then(|v| Vec::try_from(v).ok());
                if received.is_some_and(|bytes: Vec<u8>| bytes == value) {
                    return Ok::<_, Error>(started.elapsed());
                }
            }
        };
        let (clicks, motions) = (Histogram::default(), Histogram::default());
        for i in 0..samples {
            let pressed = i % 2 == 0;
            let click = InputEvent::new(EventType::KEY.0, KeyCode::BTN_SIDE.0, pressed as i32);
            let report = [if pressed { 8 } else { 0 }, 0, 0, 0, 0, 0, 0];
            clicks.record(expect(&mut mouse, click, report).await?);
            tokio::time::sleep(Duration::from_micros(500)).await;
        }
        for i in 0..samples {
            // Além do intervalo de agrupamento, para medir só o processamento.
            tokio::time::sleep(Duration::from_millis(9)).await;
            let step = 1 + (i % 100) as u8;
            let motion = InputEvent::new(EventType::RELATIVE.0, 0, step as i32);
            motions.record(expect(&mut mouse, motion, [0, step, 0, 0, 0, 0, 0]).await?);
        }
        capture.shutdown();

        println!("Interna, medida (kernel → captura → fila → D-Bus → processo destinatário)");
        println!("  cliques:    {}", describe(clicks.summary()));
        println!("  movimentos: {}", describe(motions.summary()));
        println!("\nPor etapa");
        println!("  captura → fila: {}", describe(metrics.capture.summary()));
        println!("  fila → D-Bus:   {}", describe(metrics.dispatch.summary()));
        println!(
            "\nNão inclui o rádio nem o tablet. Com um tablet conectado, use “benchmark --live”."
        );
        Ok(())
    })
}

pub fn live(mut client: Client) -> Result<(), Error> {
    if !client.status()?.bluetooth.is_ready() {
        return Err("conecte um tablet antes de medir o uso real".into());
    }
    client.call(&Request::ResetMetrics)?;
    let seconds = diagnose::LIVE_WINDOW.as_secs();
    println!("Controle o tablet durante {seconds} s: digite, clique e mova o mouse…\n");
    std::thread::sleep(diagnose::LIVE_WINDOW);
    let status = client.status()?;
    let metrics = status.metrics.ok_or("o serviço não informou as medições")?;
    if metrics.events == 0 {
        return Err("nenhum evento foi enviado ao tablet durante a medição".into());
    }
    diagnose::performance(&status, &metrics);
    Ok(())
}
