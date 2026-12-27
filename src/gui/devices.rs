//! Página de dispositivos: tablets, pareamento, teclados e mouses.

use std::{cell::RefCell, rc::Rc};

use gtk::{gio, prelude::*};
use gtk4 as gtk;
use input_share::{
    bluetooth::{AdapterInfo, PairingRequest, RemoteDevice},
    capture::device::DeviceInfo,
    ipc::{Request, Status},
};

use crate::{
    backend::Context,
    i18n::tr,
    widgets::{button, clear, label, page, row, section},
};

/// Só o que esta página mostra; ela é refeita apenas quando isso muda.
#[derive(Default, PartialEq, Clone)]
struct Shown {
    adapters: Vec<AdapterInfo>,
    adapter: Option<String>,
    remote: Vec<RemoteDevice>,
    inputs: Vec<DeviceInfo>,
    pairing: bool,
    scanning: bool,
    request: Option<PairingRequest>,
    name: String,
}

pub struct Devices {
    pub root: gtk::Box,
    context: Rc<Context>,
    pairing: gtk::Box,
    adapters: gtk::Box,
    authorized: gtk::Box,
    paired: gtk::Box,
    nearby: gtk::Box,
    scan: gtk::Button,
    inputs: gtk::Box,
    shown: RefCell<Option<Shown>>,
}

impl Devices {
    pub fn new(context: &Rc<Context>) -> Self {
        let root = page();
        let pairing = section(&root, tr("Parear tablet"));
        let authorized = section(&root, tr("Tablets autorizados"));
        let paired = section(&root, tr("Outros dispositivos pareados"));
        let inputs = section(&root, tr("Teclados e mouses compartilhados"));
        let nearby = section(&root, tr("Encontrados por perto"));
        let sender = context.clone();
        let scan = button(tr("Buscar"), move || sender.send(Request::Scan { seconds: 20 }));
        scan.set_halign(gtk::Align::Start);
        scan.add_css_class("section-action");
        root.append(&scan);
        let adapters = section(&root, tr("Adaptador Bluetooth"));
        Self {
            root,
            context: context.clone(),
            pairing,
            adapters,
            authorized,
            paired,
            nearby,
            scan,
            inputs,
            shown: RefCell::default(),
        }
    }

    pub fn update(&self, status: Option<&Status>) {
        self.root.set_sensitive(status.is_some());
        let Some(status) = status else { return };
        let bluetooth = &status.bluetooth;
        let adapter = bluetooth.adapter.as_ref();
        let shown = Shown {
            adapters: bluetooth.adapters.clone(),
            adapter: adapter.map(|a| a.id.clone()),
            remote: bluetooth.devices.clone(),
            inputs: status.devices.clone(),
            pairing: bluetooth.pairing,
            scanning: bluetooth.scanning,
            request: bluetooth.pairing_request.clone(),
            name: adapter.map(|a| a.name.clone()).unwrap_or_default(),
        };
        if self.shown.borrow().as_ref() == Some(&shown) {
            return;
        }
        self.show_pairing(&shown);
        self.show_remote(&shown);
        self.show_inputs(&shown.inputs);
        self.show_adapters(&shown);
        self.scan.set_sensitive(!shown.scanning);
        self.scan.set_label(if shown.scanning { tr("Buscando…") } else { tr("Buscar") });
        self.shown.replace(Some(shown));
    }

    fn action(&self, text: &str, request: Request) -> gtk::Button {
        let context = self.context.clone();
        button(text, move || context.send(request.clone()))
    }

    fn show_pairing(&self, shown: &Shown) {
        clear(&self.pairing);
        if let Some(request) = &shown.request {
            let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
            content.add_css_class("row");
            let question = tr("Confirme se o código abaixo é o mesmo mostrado por");
            content.append(&label(&format!("{question} {}:", request.name), ""));
            content.append(&label(&request.passkey, "passkey"));
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let confirm =
                self.action(tr("É o mesmo código"), Request::ConfirmPairing { accept: true });
            confirm.add_css_class("primary");
            actions.append(&confirm);
            actions.append(&self.action(tr("Recusar"), Request::ConfirmPairing { accept: false }));
            content.append(&actions);
            self.pairing.append(&content);
        } else if shown.pairing {
            let steps = format!(
                "{} “{}”.",
                tr(
                    "No tablet, abra Configurações → Dispositivos conectados → Parear novo dispositivo e toque em"
                ),
                shown.name
            );
            let cancel = self.action(tr("Cancelar"), Request::Pair { active: false });
            self.pairing.append(&row(
                tr("Aguardando o tablet…"),
                &steps,
                Some(cancel.upcast_ref()),
            ));
        } else {
            let start = self.action(tr("Parear tablet"), Request::Pair { active: true });
            start.add_css_class("primary");
            self.pairing.append(&row(
                tr("Novo tablet"),
                tr("Este computador fica visível por 3 minutos como um teclado Bluetooth."),
                Some(start.upcast_ref()),
            ));
        }
    }

    fn show_remote(&self, shown: &Shown) {
        let fill = |rows: &gtk::Box,
                    empty: &str,
                    filter: &dyn Fn(&RemoteDevice) -> bool,
                    actions: &dyn Fn(&RemoteDevice) -> gtk::Box| {
            clear(rows);
            for device in shown.remote.iter().filter(|d| filter(d)) {
                let mut detail = device.address.clone();
                if device.connected {
                    detail += &format!(" · {}", tr("conectado"));
                }
                if let Some(rssi) = device.rssi {
                    detail += &format!(" · {rssi} dBm");
                }
                rows.append(&row(&device.name, &detail, Some(actions(device).upcast_ref())));
            }
            if rows.first_child().is_none() {
                rows.append(&row(empty, "", None));
            }
        };
        let buttons = || gtk::Box::new(gtk::Orientation::Horizontal, 8);
        fill(&self.authorized, tr("Nenhum"), &|d| d.authorized, &|d| {
            let actions = buttons();
            let address = d.address.clone();
            if d.paired {
                actions.append(&self.action(tr("Desautorizar"), Request::Revoke { address }));
            }
            actions.append(&self.forget(d));
            actions
        });
        fill(&self.paired, tr("Nenhum"), &|d| d.paired && !d.authorized, &|d| {
            let actions = buttons();
            let address = d.address.clone();
            actions.append(&self.action(tr("Autorizar"), Request::Authorize { address }));
            actions
        });
        fill(
            &self.nearby,
            tr("Use Buscar para listar aparelhos visíveis. O pareamento parte do tablet."),
            &|d| !d.paired && !d.authorized,
            &|_| buttons(),
        );
    }

    fn forget(&self, device: &RemoteDevice) -> gtk::Button {
        let context = self.context.clone();
        let (name, address) = (device.name.clone(), device.address.clone());
        button(tr("Remover"), move || {
            let dialog = gtk::AlertDialog::builder()
                .message(format!("{} {name}?", tr("Remover")))
                .detail(tr("O pareamento será apagado. Para usar de novo, será preciso parear nos dois aparelhos."))
                .buttons([tr("Cancelar"), tr("Remover")])
                .cancel_button(0)
                .default_button(0)
                .modal(true)
                .build();
            let (sender, address) = (context.clone(), address.clone());
            dialog.choose(Some(&context.window), gio::Cancellable::NONE, move |choice| {
                if choice == Ok(1) {
                    sender.send(Request::Forget { address });
                }
            });
        })
    }

    fn show_inputs(&self, inputs: &[DeviceInfo]) {
        clear(&self.inputs);
        for device in inputs {
            let switch = gtk::Switch::builder().active(device.selected).build();
            let (context, id) = (self.context.clone(), device.id.clone());
            switch.connect_active_notify(move |switch| {
                context
                    .send(Request::SelectDevice { id: id.clone(), selected: switch.is_active() });
            });
            let mut detail = format!("{} · {}", device.kind, device.bus);
            if let Some(e) = &device.error {
                detail += &format!(" · {e}");
            }
            self.inputs.append(&row(&device.name, &detail, Some(switch.upcast_ref())));
        }
        if inputs.is_empty() {
            self.inputs.append(&row(
                tr("Nenhum teclado ou mouse acessível"),
                tr("Execute “input-share diagnose” para ver como liberar o acesso."),
                None,
            ));
        }
    }

    fn show_adapters(&self, shown: &Shown) {
        clear(&self.adapters);
        for adapter in &shown.adapters {
            let selected = shown.adapter.as_ref() == Some(&adapter.id);
            let mut detail = format!("{} · {}", adapter.id, adapter.address);
            detail += " · ";
            detail += match &adapter.problem {
                Some(problem) => problem,
                None if !adapter.powered => tr("desligado"),
                None if selected => tr("em uso"),
                None => tr("compatível"),
            };
            let choose = (!selected).then(|| {
                let (key, value) = ("bluetooth.adapter".into(), adapter.id.clone());
                self.action(tr("Usar"), Request::Set { key, value })
            });
            let choose = choose.as_ref().map(|b| b.upcast_ref());
            self.adapters.append(&row(&adapter.name, &detail, choose));
        }
        if shown.adapters.is_empty() {
            self.adapters.append(&row(tr("Nenhum adaptador encontrado"), "", None));
        }
    }
}
