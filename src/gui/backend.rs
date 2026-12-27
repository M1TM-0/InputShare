//! Conversa com o serviço sem bloquear a interface.

use std::{
    cell::{Cell, RefCell},
    process::{Command, Stdio},
    rc::Rc,
    time::Duration,
};

use gtk::{gio, glib, prelude::*};
use gtk4 as gtk;
use input_share::ipc::{Client, Request, Response, Status};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// `None` significa que o serviço não está em execução.
pub type Update = Option<Box<Status>>;

/// Acompanha o serviço em uma thread própria, reconectando quando ele reinicia.
pub fn watch() -> UnboundedReceiver<Update> {
    let (sender, receiver) = unbounded_channel();
    std::thread::spawn(move || {
        let mut announced = false;
        loop {
            if let Ok(updates) = Client::connect().and_then(|c| c.subscribe(true)) {
                announced = false;
                for status in updates.map_while(Result::ok) {
                    if sender.send(Some(Box::new(status))).is_err() {
                        return;
                    }
                }
            }
            if !announced && sender.send(None).is_err() {
                return;
            }
            announced = true;
            std::thread::sleep(Duration::from_millis(700));
        }
    });
    receiver
}

/// Inicia pelo systemd ou, sem a unidade instalada, diretamente.
pub fn start_service() {
    std::thread::spawn(|| {
        let unit = Command::new("systemctl")
            .args(["--user", "start", "input-share.service"])
            .stderr(Stdio::null())
            .status();
        if unit.is_ok_and(|status| status.success()) {
            return;
        }
        let program = std::env::current_exe()
            .map(|exe| exe.with_file_name("input-share"))
            .unwrap_or_else(|_| "input-share".into());
        if let Ok(mut child) = Command::new(program).arg("daemon").stdin(Stdio::null()).spawn() {
            let _ = child.wait();
        }
    });
}

/// O que as páginas compartilham.
pub struct Context {
    pub window: gtk::ApplicationWindow,
    /// Faixa de mensagens de erro.
    pub message: gtk::Label,
    pub status: RefCell<Option<Box<Status>>>,
    /// Verdadeiro enquanto a tela é atualizada: mudanças não são do usuário.
    pub updating: Cell<bool>,
    pub refresh: RefCell<Option<Box<dyn Fn()>>>,
}

impl Context {
    pub fn show_error(&self, text: &str) {
        self.message.set_text(text);
        self.message.set_visible(!text.is_empty());
    }

    pub fn send(self: &Rc<Self>, request: Request) {
        if self.updating.get() {
            return;
        }
        let context = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                match Client::connect().and_then(|mut client| client.call(&request)) {
                    Ok(Response::Error(e)) => Err(e),
                    Ok(_) => Ok(()),
                    Err(e) => Err(e.to_string()),
                }
            })
            .await
            .unwrap_or_else(|_| Err("falha interna".into()));
            context.show_error(result.as_ref().err().map_or("", |e| e));
            if result.is_err()
                && let Some(refresh) = &*context.refresh.borrow()
            {
                refresh(); // desfaz na tela o que o serviço recusou
            }
        });
    }
}
