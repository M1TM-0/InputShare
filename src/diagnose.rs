//! `input-share diagnose`: o que pode impedir o funcionamento, e como resolver.

use std::time::Duration;

use input_share::{
    bluetooth::{self, BtStatus},
    capture::device,
    hyprland,
    ipc::{Client, Status},
    metrics::{MetricsSnapshot, describe, milliseconds},
};

use crate::Error;

struct Report {
    failures: u32,
}

impl Report {
    fn ok(&self, text: impl AsRef<str>) {
        println!("  [ok]    {}", text.as_ref());
    }
    fn warn(&self, text: impl AsRef<str>) {
        println!("  [aviso] {}", text.as_ref());
    }
    fn fail(&mut self, text: impl AsRef<str>, hint: &str) {
        println!("  [falha] {}\n          → {hint}", text.as_ref());
        self.failures += 1;
    }
}

pub fn run() -> Result<(), Error> {
    let status = Client::connect().and_then(|mut client| client.status()).ok();
    let mut report = Report { failures: 0 };

    println!("Sistema");
    match hyprland::version() {
        Some(version) => report.ok(format!("Hyprland {version}")),
        None => report.warn("Hyprland não encontrado: a alternância pela borda não funcionará"),
    }
    match &status {
        Some(s) => report.ok(format!("serviço em execução, versão {}", s.version)),
        None => report.warn("serviço parado (“input-share start” inicia)"),
    }

    println!("\nTeclados e mouses");
    inputs(&mut report);

    println!("\nBluetooth");
    let bluetooth = match &status {
        Some(status) => status.bluetooth.clone(),
        None => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(bluetooth::inspect()),
    };
    adapters(&mut report, &bluetooth);

    if let Some(status) = &status {
        link(&mut report, status);
        if let Some(metrics) = &status.metrics {
            println!("\nDesempenho desde o início");
            performance(status, metrics);
        }
        println!("\nErros recentes");
        if status.history.is_empty() {
            println!("  nenhum");
        }
        for entry in status.history.iter().rev().take(15) {
            let repeated =
                if entry.count > 1 { format!(" ({}×)", entry.count) } else { String::new() };
            println!("  há {}: {}{repeated}", entry.age(), entry.message);
        }
    }
    println!();
    match report.failures {
        0 => {
            println!("Nenhum impedimento encontrado.");
            Ok(())
        }
        n => Err(format!("{n} impedimento(s) encontrado(s)").into()),
    }
}

fn inputs(report: &mut Report) {
    let scan = device::scan();
    const HINT: &str =
        "gere regras só para os seus periféricos: “input-share udev-rules” (ver README)";
    for d in &scan.devices {
        report.ok(format!("{} ({}, {})", d.name, d.kind, d.bus));
    }
    if scan.devices.is_empty() {
        report.fail("nenhum teclado ou mouse acessível", HINT);
    } else if !scan.denied.is_empty() {
        // Botões de energia e sensores também aparecem aqui; por isso é só um aviso.
        report.warn(format!(
            "{} dispositivo(s) de entrada sem permissão de leitura",
            scan.denied.len()
        ));
    }
}

fn adapters(report: &mut Report, bluetooth: &BtStatus) {
    if !bluetooth.service_available {
        report.fail("o serviço bluetoothd não responde", "sudo systemctl enable --now bluetooth");
        return;
    }
    if bluetooth.adapters.is_empty() {
        report.fail("nenhum adaptador encontrado", "conecte um adaptador ou verifique “rfkill”");
    }
    for a in &bluetooth.adapters {
        match (&a.problem, a.powered) {
            (Some(problem), _) => report.fail(
                format!("{} ({}): {problem}", a.name, a.id),
                "use um adaptador Bluetooth 4.0 ou mais novo, com papel de periférico",
            ),
            (None, false) => report
                .fail(format!("{} ({}) está desligado", a.name, a.id), "bluetoothctl power on"),
            (None, true) => {
                report.ok(format!("{} ({}): periférico BLE e servidor GATT", a.name, a.id));
            }
        }
    }
}

fn link(report: &mut Report, status: &Status) {
    let Some(host) = &status.bluetooth.host else {
        report.warn("nenhum tablet conectado");
        return;
    };
    if host.is_ready() {
        report.ok(format!("{} conectado com enlace criptografado", host.name));
    } else {
        report.warn(format!("{} conectado, mas ainda não ativou o teclado", host.name));
    }
    let round_trip = status.metrics.as_ref().and_then(|m| m.round_trip);
    if let Some(r) = round_trip.filter(|_| host.slow) {
        report.warn(format!(
            "rádio lento: ida e volta de {} (mediana); veja docs/DESEMPENHO.md",
            milliseconds(r.p50_us)
        ));
    }
    if let Some(us) = host.interval_us {
        let text = format!("intervalo de conexão: {}", milliseconds(us as f64));
        if us > 15_000 {
            report.warn(format!("{text}; reduzi-lo diminui a latência (ver docs/DESEMPENHO.md)"));
        } else {
            report.ok(text);
        }
    }
}

pub fn performance(status: &Status, metrics: &MetricsSnapshot) {
    println!("  Interna, medida");
    println!("    captura → fila:      {}", describe(metrics.capture));
    println!("    fila → BlueZ:        {}", describe(metrics.dispatch));
    println!("    agrupamento (movimento): {}", describe(metrics.pacing));
    println!("  Rádio, medida");
    println!("    ida e volta:         {}", describe(metrics.round_trip));
    println!("  Transporte até o tablet, estimado");
    let estimate = status.estimated_transport_us();
    println!("    {}", estimate.map_or("sem dados".into(), milliseconds));
    println!("  Ponta a ponta: não medida (exige filmar a tela do tablet)");
    println!(
        "  Eventos: {}   relatórios: {}   pendentes: {}   fundidos: {}   descartados: {}",
        metrics.events, metrics.reports, metrics.pending, metrics.coalesced, metrics.dropped
    );
}

/// Amostra do uso real durante alguns segundos.
pub const LIVE_WINDOW: Duration = Duration::from_secs(15);
