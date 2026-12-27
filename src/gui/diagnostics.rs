//! Página de diagnóstico: medições, contadores e histórico de erros.

use std::{cell::RefCell, rc::Rc};

use gtk::prelude::*;
use gtk4 as gtk;
use input_share::{
    history::Entry,
    ipc::{Request, Status},
    metrics::{describe, milliseconds},
};

use crate::{
    backend::Context,
    i18n::tr,
    widgets::{button, clear, page, row, section, value_row},
};

pub struct Diagnostics {
    pub root: gtk::Box,
    bluetooth: gtk::Label,
    link: gtk::Label,
    interval: gtk::Label,
    inputs: gtk::Label,
    rate: gtk::Label,
    pending: gtk::Label,
    reports: gtk::Label,
    coalesced: gtk::Label,
    dropped: gtk::Label,
    capture: gtk::Label,
    dispatch: gtk::Label,
    pacing: gtk::Label,
    round_trip: gtk::Label,
    transport: gtk::Label,
    history: gtk::Box,
    shown: RefCell<Option<Vec<Entry>>>,
}

impl Diagnostics {
    pub fn new(context: &Rc<Context>) -> Self {
        let root = page();
        let rows = section(&root, tr("Conexão"));
        let bluetooth = value_row(&rows, tr("Bluetooth"), "");
        let link = value_row(&rows, tr("Enlace"), "");
        let interval = value_row(&rows, tr("Intervalo de conexão"), tr("Negociado com o tablet"));
        let inputs = value_row(&rows, tr("Teclados e mouses"), "");

        let rows = section(&root, tr("Latência medida"));
        let capture = value_row(&rows, tr("Captura"), tr("Do kernel até a fila"));
        let dispatch = value_row(&rows, tr("Envio"), tr("Da fila até o BlueZ"));
        let pacing = value_row(&rows, tr("Agrupamento"), tr("Espera proposital, só de movimentos"));
        let round_trip =
            value_row(&rows, tr("Ida e volta no rádio"), tr("Uma leitura respondida pelo tablet"));

        let rows = section(&root, tr("Latência estimada"));
        let transport = value_row(
            &rows,
            tr("Transporte até o tablet"),
            tr("Metade da ida e volta; não é uma medição direta"),
        );

        let rows = section(&root, tr("Eventos"));
        let rate = value_row(&rows, tr("Eventos por segundo"), "");
        let pending = value_row(&rows, tr("Pendentes na fila"), "");
        let reports = value_row(&rows, tr("Relatórios enviados"), "");
        let coalesced =
            value_row(&rows, tr("Movimentos fundidos"), tr("Somados ao seguinte, sem perda"));
        let dropped = value_row(&rows, tr("Descartados"), tr("Sem enlace ou com a fila cheia"));
        let sender = context.clone();
        let reset = button(tr("Zerar medições"), move || sender.send(Request::ResetMetrics));
        reset.set_halign(gtk::Align::Start);
        reset.add_css_class("section-action");
        root.append(&reset);

        let history = section(&root, tr("Erros recentes"));
        Self {
            root,
            bluetooth,
            link,
            interval,
            inputs,
            rate,
            pending,
            reports,
            coalesced,
            dropped,
            capture,
            dispatch,
            pacing,
            round_trip,
            transport,
            history,
            shown: RefCell::default(),
        }
    }

    pub fn update(&self, status: Option<&Status>) {
        self.root.set_sensitive(status.is_some());
        let Some(status) = status else { return };
        let bluetooth = &status.bluetooth;
        self.bluetooth.set_text(&match (&bluetooth.problem, &bluetooth.adapter) {
            (Some(problem), _) => problem.clone(),
            (None, Some(adapter)) => format!("{} ({})", adapter.name, adapter.id),
            (None, None) => tr("indisponível").into(),
        });
        let host = bluetooth.host.as_ref();
        self.link.set_text(match host {
            None => tr("sem tablet"),
            Some(h) if h.is_ready() && h.slow => tr("criptografado e pronto, mas lento"),
            Some(h) if h.is_ready() => tr("criptografado e pronto"),
            Some(h) if h.encrypted => tr("criptografado, teclado inativo"),
            Some(_) => tr("ainda sem criptografia"),
        });
        let interval = host.and_then(|h| h.interval_us);
        self.interval.set_text(&interval.map_or("—".into(), |us| milliseconds(us as f64)));
        let selected = status.devices.iter().filter(|d| d.selected).count();
        let failing = status.devices.iter().filter(|d| d.error.is_some()).count();
        let mut inputs = format!("{selected} {} {}", tr("de"), status.devices.len());
        if failing > 0 {
            inputs += &format!(" · {failing} {}", tr("com erro"));
        }
        self.inputs.set_text(&inputs);
        if let Some(m) = &status.metrics {
            self.rate.set_text(&format!("{:.0}", m.events_per_second));
            self.pending.set_text(&m.pending.to_string());
            self.reports.set_text(&m.reports.to_string());
            self.coalesced.set_text(&m.coalesced.to_string());
            self.dropped.set_text(&m.dropped.to_string());
            self.capture.set_text(&describe(m.capture));
            self.dispatch.set_text(&describe(m.dispatch));
            self.pacing.set_text(&describe(m.pacing));
            self.round_trip.set_text(&describe(m.round_trip));
        }
        let transport = status.estimated_transport_us();
        self.transport.set_text(
            &transport.map_or(tr("sem dados").into(), |us| format!("≈ {}", milliseconds(us))),
        );

        if self.shown.borrow().as_ref() != Some(&status.history) {
            clear(&self.history);
            for entry in status.history.iter().rev().take(50) {
                let mut detail = format!("{} {}", tr("há"), entry.age());
                if entry.count > 1 {
                    detail += &format!(" · {}×", entry.count);
                }
                self.history.append(&row(&entry.message, &detail, None));
            }
            if status.history.is_empty() {
                self.history.append(&row(tr("Nenhum"), "", None));
            }
            self.shown.replace(Some(status.history.clone()));
        }
    }
}
