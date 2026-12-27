//! Blocos visuais repetidos entre as páginas.

use gtk::prelude::*;
use gtk4 as gtk;

pub fn label(text: &str, class: &str) -> gtk::Label {
    // Quebra só quando falta espaço, e não para parecer "equilibrado".
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .natural_wrap_mode(gtk::NaturalWrapMode::None)
        .build();
    if !class.is_empty() {
        label.add_css_class(class);
    }
    label
}

pub fn page() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.add_css_class("page");
    page
}

/// Cria um bloco com título e devolve a caixa onde entram as linhas.
pub fn section(page: &gtk::Box, title: &str) -> gtk::Box {
    page.append(&label(title, "section-title"));
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
    rows.add_css_class("rows");
    page.append(&rows);
    rows
}

pub fn row(title: &str, subtitle: &str, control: Option<&gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.add_css_class("row");
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    texts.set_hexpand(true);
    texts.set_valign(gtk::Align::Center);
    texts.append(&label(title, ""));
    if !subtitle.is_empty() {
        texts.append(&label(subtitle, "muted"));
    }
    row.append(&texts);
    if let Some(control) = control {
        control.set_valign(gtk::Align::Center);
        row.append(control);
    }
    row
}

/// Linha "nome — valor" cujo valor é atualizado depois.
pub fn value_row(rows: &gtk::Box, title: &str, subtitle: &str) -> gtk::Label {
    let value = label("—", "value");
    value.set_xalign(1.0);
    value.set_justify(gtk::Justification::Right);
    rows.append(&row(title, subtitle, Some(value.upcast_ref())));
    value
}

pub fn button(text: &str, activate: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.connect_clicked(move |_| activate());
    button
}

pub fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}
