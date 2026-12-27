//! Página de configurações. Cada controle grava uma chave assim que muda.

use std::{
    cell::{Cell, RefCell},
    process::Command,
    rc::Rc,
    time::Duration,
};

use gtk::{gdk, gio, glib, prelude::*};
use gtk4 as gtk;
use input_share::{
    config::{Config, KeyboardLayout, MinimizeAction, Side},
    hotkey::Chord,
    ipc::{Request, Status},
};

use crate::{
    backend::Context,
    i18n::tr,
    widgets::{page, row, section},
};

/// `ctrl+alt+space` → `Ctrl + Alt + Espaço`.
pub fn pretty_chord(chord: &Chord) -> String {
    let capitalize = |part: &str| {
        let mut chars = part.chars();
        chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
    };
    chord
        .to_string()
        .split('+')
        .map(|part| if part == "space" { tr("Espaço").to_owned() } else { capitalize(part) })
        .collect::<Vec<_>>()
        .join(" + ")
}

type Sync = Box<dyn Fn(&Config)>;

pub struct Settings {
    pub root: gtk::Box,
    syncs: Vec<Sync>,
    shown: RefCell<Option<Config>>,
}

struct Builder<'a> {
    context: &'a Rc<Context>,
    syncs: Vec<Sync>,
}

/// (mínimo, máximo, passo, casas decimais)
type Range = (f64, f64, f64, u32);

impl Builder<'_> {
    fn toggle(
        &mut self,
        rows: &gtk::Box,
        (title, subtitle): (&str, &str),
        key: &'static str,
        get: fn(&Config) -> bool,
    ) {
        let switch = gtk::Switch::new();
        let context = self.context.clone();
        switch.connect_active_notify(move |switch| {
            let value = switch.is_active().to_string();
            context.send(Request::Set { key: key.into(), value });
        });
        rows.append(&row(title, subtitle, Some(switch.upcast_ref())));
        self.syncs.push(Box::new(move |config| switch.set_active(get(config))));
    }

    fn choice(
        &mut self,
        rows: &gtk::Box,
        (title, subtitle): (&str, &str),
        key: &'static str,
        options: &'static [(&'static str, &'static str)],
        get: fn(&Config) -> usize,
    ) {
        let labels: Vec<&str> = options.iter().map(|(_, label)| tr(label)).collect();
        let dropdown = gtk::DropDown::from_strings(&labels);
        let context = self.context.clone();
        dropdown.connect_selected_notify(move |dropdown| {
            if let Some((value, _)) = options.get(dropdown.selected() as usize) {
                context.send(Request::Set { key: key.into(), value: (*value).into() });
            }
        });
        rows.append(&row(title, subtitle, Some(dropdown.upcast_ref())));
        self.syncs.push(Box::new(move |config| dropdown.set_selected(get(config) as u32)));
    }

    fn number(
        &mut self,
        rows: &gtk::Box,
        (title, subtitle): (&str, &str),
        key: &'static str,
        (min, max, step, digits): Range,
        get: fn(&Config) -> f64,
    ) {
        let spin = gtk::SpinButton::with_range(min, max, step);
        spin.set_digits(digits);
        // Agrupa cliques e digitação seguidos em uma única gravação.
        let pending: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
        let (context, waiting) = (self.context.clone(), pending.clone());
        spin.connect_value_changed(move |spin| {
            if context.updating.get() {
                return;
            }
            if let Some(source) = waiting.take() {
                source.remove();
            }
            let (context, done, spin) = (context.clone(), waiting.clone(), spin.clone());
            let source = glib::timeout_add_local_once(Duration::from_millis(400), move || {
                done.take();
                let value = format!("{:.*}", digits as usize, spin.value());
                context.send(Request::Set { key: key.into(), value });
            });
            waiting.set(Some(source));
        });
        rows.append(&row(title, subtitle, Some(spin.upcast_ref())));
        self.syncs.push(Box::new(move |config| {
            let source = pending.take();
            if source.is_none() {
                spin.set_value(get(config));
            }
            pending.set(source);
        }));
    }

    fn hotkey(
        &mut self,
        rows: &gtk::Box,
        (title, subtitle): (&str, &str),
        key: &'static str,
        get: fn(&Config) -> Chord,
    ) {
        let button = gtk::Button::new();
        let recording = Rc::new(Cell::new(false));
        let current = Rc::new(RefCell::new(String::new()));
        let restore = {
            let (button, recording, current) = (button.clone(), recording.clone(), current.clone());
            move || {
                recording.set(false);
                button.remove_css_class("recording");
                button.set_label(&current.borrow());
            }
        };
        let active = recording.clone();
        button.connect_clicked(move |button| {
            active.set(true);
            button.add_css_class("recording");
            button.set_label(tr("Pressione o atalho…"));
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (context, finish) = (self.context.clone(), restore.clone());
        keys.connect_key_pressed(move |_, value, code, state| {
            if !recording.get() {
                return glib::Propagation::Proceed;
            }
            let modifiers = [
                (gdk::ModifierType::CONTROL_MASK, 29),
                (gdk::ModifierType::ALT_MASK, 56),
                (gdk::ModifierType::SHIFT_MASK, 42),
                (gdk::ModifierType::SUPER_MASK, 125),
            ];
            let held: Vec<u16> =
                modifiers.iter().filter(|(m, _)| state.contains(*m)).map(|(_, c)| *c).collect();
            if value == gdk::Key::Escape && held.is_empty() {
                finish();
                return glib::Propagation::Stop;
            }
            // O XKB soma 8 aos códigos do kernel.
            match Chord::from_codes(&held, code.saturating_sub(8) as u16) {
                Ok(chord) => {
                    finish();
                    context.send(Request::Set { key: key.into(), value: chord.to_string() });
                }
                Err(input_share::hotkey::ChordError::MissingKey) => {} // ainda só modificadores
                Err(e) => context.show_error(&e.to_string()),
            }
            glib::Propagation::Stop
        });
        button.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let finish = restore.clone();
        focus.connect_leave(move |_| finish());
        button.add_controller(focus);
        rows.append(&row(title, subtitle, Some(button.upcast_ref())));
        self.syncs.push(Box::new(move |config| {
            current.replace(pretty_chord(&get(config)));
            restore();
        }));
    }
}

/// Início automático: estado pertencente ao systemd, não à configuração.
fn autostart_switch(context: &Rc<Context>) -> gtk::Switch {
    let switch = gtk::Switch::new();
    let systemctl = |action: &'static str| {
        gio::spawn_blocking(move || {
            Command::new("systemctl")
                .args(["--user", "--quiet", action, "input-share.service"])
                .status()
                .is_ok_and(|status| status.success())
        })
    };
    let ready = Rc::new(Cell::new(false));
    let (loaded, target) = (ready.clone(), switch.clone());
    glib::spawn_future_local(async move {
        target.set_active(systemctl("is-enabled").await.unwrap_or(false));
        loaded.set(true);
    });
    let context = context.clone();
    switch.connect_active_notify(move |switch| {
        if !ready.get() {
            return;
        }
        let (context, switch, ready) = (context.clone(), switch.clone(), ready.clone());
        glib::spawn_future_local(async move {
            let wanted = switch.is_active();
            let done = systemctl(if wanted { "enable" } else { "disable" }).await;
            if !done.unwrap_or(false) {
                context.show_error(tr("O systemd recusou a mudança; o pacote está instalado?"));
                ready.set(false);
                switch.set_active(!wanted);
                ready.set(true);
            }
        });
    });
    switch
}

impl Settings {
    pub fn new(context: &Rc<Context>) -> Self {
        let root = page();
        let mut b = Builder { context, syncs: Vec::new() };

        let rows = section(&root, tr("Atalhos"));
        b.hotkey(
            &rows,
            (tr("Alternar"), tr("Troca entre o computador e o tablet.")),
            "hotkeys.toggle",
            |c| c.hotkeys.toggle,
        );
        b.hotkey(
            &rows,
            (tr("Emergência"), tr("Devolve o controle ao computador em qualquer situação.")),
            "hotkeys.emergency",
            |c| c.hotkeys.emergency,
        );

        let rows = section(&root, tr("Alternância pela borda"));
        b.toggle(
            &rows,
            (
                tr("Alternar ao atingir a borda"),
                tr("Leve o mouse até a borda onde está o tablet. A volta é pelo atalho."),
            ),
            "edge.enabled",
            |c| c.edge.enabled,
        );
        b.choice(
            &rows,
            (tr("Posição do tablet"), tr("Em relação aos monitores deste computador.")),
            "edge.side",
            &[("left", "Esquerda"), ("right", "Direita"), ("top", "Acima"), ("bottom", "Abaixo")],
            |c| match c.edge.side {
                Side::Left => 0,
                Side::Right => 1,
                Side::Top => 2,
                Side::Bottom => 3,
            },
        );
        b.number(
            &rows,
            (tr("Início da região ativa (%)"), tr("Trecho da borda, de cima ou da esquerda.")),
            "edge.region_start",
            (0.0, 99.0, 5.0, 0),
            |c| c.edge.region_start as f64,
        );
        b.number(
            &rows,
            (tr("Fim da região ativa (%)"), ""),
            "edge.region_end",
            (1.0, 100.0, 5.0, 0),
            |c| c.edge.region_end as f64,
        );
        b.number(
            &rows,
            (tr("Tempo de permanência (ms)"), tr("Quanto empurrar a borda antes de alternar.")),
            "edge.dwell_ms",
            (0.0, 5000.0, 50.0, 0),
            |c| c.edge.dwell_ms as f64,
        );
        b.toggle(
            &rows,
            (
                tr("Voltar pela borda (experimental)"),
                tr("O Android não informa a posição do cursor; o retorno é estimado e exige um movimento longo."),
            ),
            "edge.auto_return",
            |c| c.edge.auto_return,
        );

        let rows = section(&root, tr("Mouse e touchpad"));
        let sensitivity = (0.05, 10.0, 0.05, 2);
        b.number(
            &rows,
            (tr("Sensibilidade do mouse"), tr("Só no tablet; não altera o computador.")),
            "input.mouse_sensitivity",
            sensitivity,
            |c| c.input.mouse_sensitivity,
        );
        b.number(
            &rows,
            (tr("Aceleração do mouse"), tr("0 desativa.")),
            "input.mouse_acceleration",
            (0.0, 5.0, 0.1, 1),
            |c| c.input.mouse_acceleration,
        );
        b.number(
            &rows,
            (tr("Sensibilidade do touchpad"), ""),
            "input.touchpad_sensitivity",
            sensitivity,
            |c| c.input.touchpad_sensitivity,
        );
        b.toggle(
            &rows,
            (tr("Tocar para clicar"), tr("No touchpad, ao controlar o tablet.")),
            "input.touchpad_tap",
            |c| c.input.touchpad_tap,
        );
        b.toggle(
            &rows,
            (tr("Rolagem natural no touchpad"), ""),
            "input.touchpad_natural_scroll",
            |c| c.input.touchpad_natural_scroll,
        );
        b.toggle(&rows, (tr("Inverter a roda do mouse"), ""), "input.invert_scroll", |c| {
            c.input.invert_scroll
        });

        let rows = section(&root, tr("Teclado"));
        b.choice(
            &rows,
            (tr("Modelo físico"), tr("Escolha o mesmo layout em Teclado físico, no Android.")),
            "input.layout",
            &[("abnt2", "Português (ABNT2)"), ("us", "Inglês (US)")],
            |c| match c.input.layout {
                KeyboardLayout::Abnt2 => 0,
                KeyboardLayout::Us => 1,
            },
        );

        let rows = section(&root, tr("Conexão"));
        b.toggle(
            &rows,
            (
                tr("Reconectar automaticamente"),
                tr("Fica disponível para o tablet autorizado sempre que estiver desconectado."),
            ),
            "bluetooth.auto_reconnect",
            |c| c.bluetooth.auto_reconnect,
        );
        b.number(
            &rows,
            (
                tr("Tempo limite sem resposta (ms)"),
                tr("Depois disso, o controle volta ao computador."),
            ),
            "bluetooth.link_timeout_ms",
            (1000.0, 30_000.0, 500.0, 0),
            |c| c.bluetooth.link_timeout_ms as f64,
        );

        let rows = section(&root, tr("Aplicativo"));
        rows.append(&row(
            tr("Iniciar com a sessão"),
            tr("Inicia o serviço em segundo plano ao entrar no sistema."),
            Some(autostart_switch(context).upcast_ref()),
        ));
        b.toggle(
            &rows,
            (
                tr("Continuar com a janela fechada"),
                tr("Desligado, fechar a janela encerra o compartilhamento."),
            ),
            "app.keep_running",
            |c| c.app.keep_running,
        );
        b.choice(
            &rows,
            (tr("Ao minimizar"), ""),
            "app.minimize_action",
            &[("tray", "Fechar para a bandeja"), ("minimize", "Minimizar a janela")],
            |c| match c.app.minimize_action {
                MinimizeAction::Tray => 0,
                MinimizeAction::Minimize => 1,
            },
        );
        b.toggle(&rows, (tr("Ícone na bandeja"), ""), "app.tray", |c| c.app.tray);
        b.toggle(
            &rows,
            (tr("Notificações"), tr("Ao conectar, desconectar e alternar.")),
            "app.notifications",
            |c| c.app.notifications,
        );
        Self { root, syncs: b.syncs, shown: RefCell::default() }
    }

    /// `force` desfaz na tela uma mudança recusada pelo serviço.
    pub fn update(&self, status: Option<&Status>, force: bool) {
        self.root.set_sensitive(status.is_some());
        let Some(status) = status else { return };
        if !force && self.shown.borrow().as_ref() == Some(&status.config) {
            return;
        }
        for sync in &self.syncs {
            sync(&status.config);
        }
        self.shown.replace(Some(status.config.clone()));
    }
}
