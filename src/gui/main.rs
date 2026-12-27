//! Janela do Input Share. Toda a lógica fica no serviço; fechar a janela não o afeta.

mod backend;
mod devices;
mod diagnostics;
mod home;
mod i18n;
mod settings;
mod widgets;

use std::{cell::Cell, cell::RefCell, rc::Rc};

use gtk::{gdk, glib, prelude::*};
use gtk4 as gtk;
use input_share::{
    config::MinimizeAction,
    ipc::{Client, Request},
};

use backend::Context;
use i18n::tr;

const APP_ID: &str = "io.github.inputshare";

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_style());
    app.connect_activate(|app| match app.active_window() {
        Some(window) => window.present(),
        None => build(app),
    });
    app.run()
}

fn load_style() {
    let Some(display) = gdk::Display::default() else { return };
    let settings = gtk::Settings::for_display(&display);
    settings.set_gtk_theme_name(Some("Default"));
    // Desde o GTK 4.20 há uma propriedade nova para o tema escuro.
    if settings.find_property("gtk-interface-color-scheme").is_some() {
        set_enum(&settings, "gtk-interface-color-scheme", "dark");
    } else {
        settings.set_gtk_application_prefer_dark_theme(true);
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    // Acima do tema do usuário, para manter o visual monocromático.
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );
}

/// Define uma propriedade enumerada pelo nome do valor, sem exigir a versão do GTK
/// que a introduziu.
fn set_enum(object: &impl IsA<glib::Object>, property: &str, nick: &str) {
    let value = object
        .find_property(property)
        .and_then(|spec| glib::EnumClass::with_type(spec.value_type()))
        .and_then(|class| class.to_value_by_nick(nick));
    if let Some(value) = value {
        object.set_property_from_value(property, &value);
    }
}

fn build(app: &gtk::Application) {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Input Share")
        .icon_name("input-share")
        .default_width(860)
        .default_height(680)
        .build();
    let message = widgets::label("", "message");
    message.set_visible(false);
    let context = Rc::new(Context {
        window: window.clone(),
        message: message.clone(),
        status: RefCell::default(),
        updating: Cell::new(false),
        refresh: RefCell::default(),
    });
    window.set_titlebar(Some(&header(&context)));

    let home = home::Home::new(&context);
    let devices = devices::Devices::new(&context);
    let settings = settings::Settings::new(&context);
    let diagnostics = diagnostics::Diagnostics::new(&context);
    let stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
    let sidebar = gtk::ListBox::builder().width_request(170).build();
    sidebar.add_css_class("sidebar");
    let shortcuts = gtk::ShortcutController::new();
    shortcuts.set_scope(gtk::ShortcutScope::Global);
    for (index, (name, title, page)) in [
        ("home", tr("Principal"), &home.root),
        ("devices", tr("Dispositivos"), &devices.root),
        ("settings", tr("Configurações"), &settings.root),
        ("diagnostics", tr("Diagnóstico"), &diagnostics.root),
    ]
    .into_iter()
    .enumerate()
    {
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(page)
            .build();
        stack.add_named(&scroll, Some(name));
        sidebar.append(&widgets::label(title, ""));
        let list = sidebar.clone();
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string(&format!("<Alt>{}", index + 1)),
            Some(gtk::CallbackAction::new(move |_, _| {
                list.select_row(list.row_at_index(index as i32).as_ref());
                glib::Propagation::Stop
            })),
        ));
    }
    window.add_controller(shortcuts);
    let pages = stack.clone();
    sidebar.connect_row_selected(move |_, row| {
        let names = ["home", "devices", "settings", "diagnostics"];
        if let Some(name) = row.and_then(|r| names.get(r.index() as usize)) {
            pages.set_visible_child_name(name);
        }
    });
    sidebar.select_row(sidebar.row_at_index(0).as_ref());

    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.append(&sidebar);
    body.append(&stack);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&message);
    content.append(&body);
    window.set_child(Some(&content));

    let settings = Rc::new(settings);
    let (weak, page) = (Rc::downgrade(&context), settings.clone());
    context.refresh.replace(Some(Box::new(move || {
        let Some(context) = weak.upgrade() else { return };
        context.updating.set(true);
        page.update(context.status.borrow().as_deref(), true);
        context.updating.set(false);
    })));

    let mut updates = backend::watch();
    let shared = context.clone();
    glib::spawn_future_local(async move {
        let context = shared;
        let mut tried_to_start = false;
        let mut asking = false;
        while let Some(status) = updates.recv().await {
            if status.is_none() && !tried_to_start {
                backend::start_service();
            }
            tried_to_start = true;
            let request = status.as_ref().is_some_and(|s| s.bluetooth.pairing_request.is_some());
            if request && !asking {
                sidebar.select_row(sidebar.row_at_index(1).as_ref());
                context.window.present();
            }
            asking = request;
            context.updating.set(true);
            home.update(status.as_deref());
            devices.update(status.as_deref());
            settings.update(status.as_deref(), false);
            diagnostics.update(status.as_deref());
            context.updating.set(false);
            context.status.replace(status);
        }
    });

    window.connect_close_request(move |_| {
        let keep = context.status.borrow().as_ref().is_none_or(|s| s.config.app.keep_running);
        if !keep && let Ok(mut client) = Client::connect() {
            let _ = client.call(&Request::Shutdown);
        }
        glib::Propagation::Proceed
    });
    window.present();
}

fn header(context: &Rc<Context>) -> gtk::HeaderBar {
    let header = gtk::HeaderBar::new();
    header.set_show_title_buttons(false);
    let title = widgets::label("Input Share", "muted");
    header.set_title_widget(Some(&title));
    let icon_button = |icon: &str, tooltip: &str| {
        let button = gtk::Button::from_icon_name(icon);
        button.set_tooltip_text(Some(tooltip));
        button
    };
    let close = icon_button("window-close-symbolic", tr("Fechar"));
    let shared = context.clone();
    close.connect_clicked(move |_| shared.window.close());
    let minimize = icon_button("window-minimize-symbolic", tr("Minimizar"));
    let shared = context.clone();
    minimize.connect_clicked(move |_| {
        let to_tray = shared.status.borrow().as_ref().is_some_and(|s| {
            s.config.app.tray && s.config.app.minimize_action == MinimizeAction::Tray
        });
        if to_tray {
            shared.window.destroy(); // o serviço continua; a bandeja reabre a janela
        } else {
            shared.window.minimize();
        }
    });
    header.pack_end(&close);
    header.pack_end(&minimize);
    header
}
