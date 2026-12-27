//! Histórico em memória dos avisos e erros técnicos.
//!
//! É uma camada do `tracing`: tudo o que o programa registra como aviso ou erro
//! aparece também no diagnóstico, sem outro mecanismo paralelo.

use std::{
    collections::VecDeque,
    fmt::{Debug, Write},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    Layer, filter::Targets, layer::Context, layer::SubscriberExt, util::SubscriberInitExt,
};

const CAPACITY: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Segundos desde 1970 (UTC).
    pub time: u64,
    pub message: String,
    /// Ocorrências seguidas da mesma mensagem.
    pub count: u32,
}

fn unix_time() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Entry {
    /// Tempo decorrido, como `5 min`.
    pub fn age(&self) -> String {
        let seconds = unix_time().saturating_sub(self.time);
        match seconds {
            0..60 => format!("{seconds} s"),
            60..3600 => format!("{} min", seconds / 60),
            3600..86_400 => format!("{} h", seconds / 3600),
            _ => format!("{} dias", seconds / 86_400),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct History(Arc<Mutex<VecDeque<Entry>>>);

impl History {
    pub fn push(&self, message: String) {
        let time = unix_time();
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = entries.back_mut()
            && last.message == message
        {
            last.count += 1;
            last.time = time;
            return;
        }
        if entries.len() == CAPACITY {
            entries.pop_front();
        }
        entries.push_back(Entry { time, message, count: 1 });
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = if field.name() == "message" {
            write!(self.0, "{value:?}")
        } else {
            write!(self.0, " [{}: {value:?}]", field.name())
        };
    }
}

impl<S: Subscriber> Layer<S> for History {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if *event.metadata().level() <= Level::WARN {
            let mut message = Message::default();
            event.record(&mut message);
            self.push(message.0.trim().to_owned());
        }
    }
}

/// Inicia os registros. Apenas mensagens deste programa são aceitas: bibliotecas
/// de D-Bus em modo detalhado escreveriam o conteúdo dos relatórios de teclado.
pub fn init_logging(level: Level) -> History {
    let history = History::default();
    let on_journal = std::env::var_os("JOURNAL_STREAM").is_some();
    let output = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(!on_journal)
        .with_target(false)
        .without_time();
    let _ = tracing_subscriber::registry()
        .with(Targets::new().with_target("input_share", level))
        .with(output)
        .with(history.clone())
        .try_init();
    history
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_latest_and_groups_repetitions() {
        let history = History::default();
        history.push("a".into());
        history.push("a".into());
        assert_eq!(history.entries().len(), 1);
        assert_eq!(history.entries()[0].count, 2);
        for i in 0..CAPACITY * 2 {
            history.push(format!("erro {i}"));
        }
        let entries = history.entries();
        assert_eq!(entries.len(), CAPACITY);
        assert_eq!(entries.last().unwrap().message, format!("erro {}", CAPACITY * 2 - 1));
    }

    #[test]
    fn only_warnings_of_this_program_are_recorded() {
        let history = History::default();
        let subscriber = tracing_subscriber::registry()
            .with(Targets::new().with_target("input_share", Level::INFO))
            .with(history.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("informação");
            tracing::warn!(nome = "x", "aviso");
            tracing::error!(target: "zbus::connection", "conteúdo alheio");
        });
        let messages: Vec<_> = history.entries().into_iter().map(|e| e.message).collect();
        assert_eq!(messages, ["aviso [nome: \"x\"]"]);
    }
}
