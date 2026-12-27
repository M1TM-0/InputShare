//! Página principal: quem está sendo controlado e o estado da conexão.

use std::rc::Rc;

use gtk::prelude::*;
use gtk4 as gtk;
use input_share::{
    ipc::{Request, Status, reason_text},
    metrics::{describe, milliseconds},
    router::Target,
};

use crate::{
    backend::{Context, start_service},
    i18n::tr,
    settings::pretty_chord,
    widgets::{button, label, page, section, value_row},
};

pub struct Home {
    pub root: gtk::Box,
    headline: gtk::Label,
    detail: gtk::Label,
    computer: gtk::Box,
    tablet: gtk::Box,
    tablet_name: gtk::Label,
    toggle: gtk::Button,
    hint: gtk::Label,
    start: gtk::Button,
    bluetooth: gtk::Label,
    device: gtk::Label,
    connect: gtk::Button,
    internal: gtk::Label,
    transport: gtk::Label,
}

fn panel(title: &str, detail: &gtk::Label) -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
    panel.add_css_class("target");
    panel.append(&label(title, "target-title"));
    panel.append(detail);
    panel
}

impl Home {
    pub fn new(context: &Rc<Context>) -> Self {
        let root = page();
        let headline = label("", "headline");
        let detail = label("", "muted");
        root.append(&headline);
        root.append(&detail);

        let targets = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        targets.set_homogeneous(true);
        targets.add_css_class("targets");
        let tablet_name = label("", "muted");
        let computer = panel(tr("Computador"), &label(tr("Este computador"), "muted"));
        let tablet = panel(tr("Tablet"), &tablet_name);
        targets.append(&computer);
        targets.append(&tablet);
        root.append(&targets);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let sender = context.clone();
        let toggle =
            button(tr("Alternar controle"), move || sender.send(Request::Switch { to: None }));
        toggle.add_css_class("primary");
        let hint = label("", "muted");
        hint.set_hexpand(true);
        let start = button(tr("Iniciar serviço"), start_service);
        start.add_css_class("primary");
        actions.append(&toggle);
        actions.append(&start);
        actions.append(&hint);
        root.append(&actions);

        let connection = section(&root, tr("Conexão"));
        let bluetooth = value_row(&connection, tr("Bluetooth"), "");
        let device = value_row(&connection, tr("Tablet"), "");
        let sender = context.clone();
        let connect = button(tr("Conectar"), move || {
            let active = sender
                .status
                .borrow()
                .as_ref()
                .is_some_and(|s| s.bluetooth.host.is_some() || s.bluetooth.advertising);
            sender.send(if active { Request::Disconnect } else { Request::Connect });
        });
        connect.set_halign(gtk::Align::End);
        connect.add_css_class("row-action");
        connection.append(&connect);

        let latency = section(&root, tr("Latência"));
        let internal =
            value_row(&latency, tr("Interna"), tr("Medida, da tecla até a entrega ao Bluetooth"));
        let transport =
            value_row(&latency, tr("Transporte"), tr("Estimada, do Bluetooth até o tablet"));
        value_row(
            &latency,
            tr("Ponta a ponta"),
            tr("Só pode ser medida filmando a tela do tablet"),
        )
        .set_text(tr("não medida"));

        Self {
            root,
            headline,
            detail,
            computer,
            tablet,
            tablet_name,
            toggle,
            hint,
            start,
            bluetooth,
            device,
            connect,
            internal,
            transport,
        }
    }

    pub fn update(&self, status: Option<&Status>) {
        self.start.set_visible(status.is_none());
        self.toggle.set_visible(status.is_some());
        self.connect.set_sensitive(status.is_some());
        let on_tablet = status.is_some_and(|s| s.target == Target::Tablet);
        for (panel, active) in [(&self.computer, !on_tablet), (&self.tablet, on_tablet)] {
            if active {
                panel.add_css_class("active");
            } else {
                panel.remove_css_class("active");
            }
        }
        let Some(status) = status else {
            self.headline.set_text(tr("Serviço parado"));
            self.detail.set_text(tr("O teclado e o mouse estão só neste computador."));
            self.hint.set_text("");
            for value in
                [&self.bluetooth, &self.device, &self.internal, &self.transport, &self.tablet_name]
            {
                value.set_text("—");
            }
            return;
        };
        let bluetooth = &status.bluetooth;
        self.headline.set_text(&status.summary());
        let detail = match (&bluetooth.host, status.reason) {
            (None, _) if status.config.bluetooth.authorized.is_empty() => {
                tr("Pareie um tablet na página Dispositivos.").to_owned()
            }
            (None, _) if bluetooth.advertising => {
                tr("Ligue o Bluetooth do tablet; se preciso, toque neste computador na lista dele.")
                    .to_owned()
            }
            (Some(host), _) if host.slow => {
                tr("O rádio Bluetooth está lento, e o cursor pode parecer travado. Aproxime o tablet, use Wi-Fi de 5 GHz ou reduza o intervalo de conexão.")
                    .to_owned()
            }
            (Some(_), Some(reason)) => {
                format!("{} {}.", tr("Última alternância:"), reason_text(reason))
            }
            _ => String::new(),
        };
        self.detail.set_text(&detail);
        self.detail.set_visible(!detail.is_empty());
        self.toggle.set_sensitive(bluetooth.is_ready());
        self.hint.set_text(&format!(
            "{} {}\n{} {}",
            pretty_chord(&status.config.hotkeys.toggle),
            tr("alterna de qualquer lugar."),
            pretty_chord(&status.config.hotkeys.emergency),
            tr("sempre devolve ao computador."),
        ));

        self.bluetooth.set_text(&match &bluetooth.adapter {
            Some(a) if a.powered => format!("{} ({})", tr("Ligado"), a.name),
            Some(_) => tr("Desligado").into(),
            None => tr("Indisponível").into(),
        });
        let known = status.config.bluetooth.authorized.first().map(|d| d.name.as_str());
        let name = bluetooth.host.as_ref().map(|h| h.name.as_str());
        self.tablet_name.set_text(name.or(known).unwrap_or(tr("Nenhum pareado")));
        self.device.set_text(&match name {
            Some(name) => format!("{name} ({})", tr("conectado")),
            None if bluetooth.advertising => tr("Aguardando conexão").into(),
            None => tr("Desconectado").into(),
        });
        let active = bluetooth.host.is_some() || bluetooth.advertising;
        self.connect.set_label(if active { tr("Desconectar") } else { tr("Conectar") });

        let metrics = status.metrics.as_ref();
        let internal = metrics.and_then(|m| Some((m.capture?, m.dispatch?)));
        self.internal.set_text(&internal.map_or(tr("sem dados").into(), |(capture, dispatch)| {
            format!(
                "{} {} · p99 {}",
                tr("mediana"),
                milliseconds(capture.p50_us + dispatch.p50_us),
                milliseconds(capture.p99_us + dispatch.p99_us)
            )
        }));
        self.internal.set_tooltip_text(metrics.map(|m| describe(m.dispatch)).as_deref());
        let transport = status.estimated_transport_us();
        self.transport.set_text(
            &transport.map_or(tr("sem dados").into(), |us| format!("≈ {}", milliseconds(us))),
        );
    }
}
