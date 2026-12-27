//! Fila de saída limitada entre a captura e o Bluetooth.
//!
//! Regras:
//! * teclas e botões nunca são descartados nem reordenados;
//! * movimentos consecutivos se fundem quando o rádio não dá vazão, então o
//!   mouse não acumula atraso;
//! * se a fila de teclas encher, o enlace é considerado morto e quem chama
//!   devolve o controle ao computador ([`QueueFull`]).

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use tokio::sync::Notify;

use crate::{
    hid::report::{CONSUMER_LEN, KEYBOARD_LEN, MOUSE_LEN, MouseReport},
    metrics::Metrics,
};

/// Com 128 pressionamentos sem vazão o enlace já não é utilizável.
pub const CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    Keyboard([u8; KEYBOARD_LEN]),
    Mouse([u8; MOUSE_LEN]),
    Consumer([u8; CONSUMER_LEN]),
}

impl Report {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Keyboard(b) => b,
            Self::Mouse(b) => b,
            Self::Consumer(b) => b,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Item {
    Keyboard([u8; KEYBOARD_LEN]),
    Consumer([u8; CONSUMER_LEN]),
    /// Mudança de botões: posição na fila é significativa, não recebe movimento.
    Buttons(MouseReport),
    /// Movimento puro: pode absorver os próximos.
    Motion(MouseReport),
}

#[derive(Debug, Clone, Copy)]
struct Queued {
    item: Item,
    at: Instant,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("fila de saída cheia: o tablet não está recebendo os eventos")]
pub struct QueueFull;

/// Próxima ação de quem consome a fila.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Send {
        report: Report,
        /// Quando o evento mais antigo contido no relatório entrou na fila.
        queued_at: Instant,
        motion: bool,
    },
    /// Só há movimento, e ele ainda pode ser agrupado até este instante.
    WaitUntil(Instant),
    Empty,
}

#[derive(Debug, Default)]
struct Inner {
    queue: VecDeque<Queued>,
    last_motion: Option<Instant>,
}

#[derive(Debug)]
pub struct Outbox {
    inner: Mutex<Inner>,
    pub notify: Notify,
    metrics: Arc<Metrics>,
}

impl Outbox {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        let inner = Inner { queue: VecDeque::with_capacity(CAPACITY), last_motion: None };
        Self { inner: Mutex::new(inner), notify: Notify::new(), metrics }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // Nenhum trecho protegido entra em pânico; ainda assim, a fila continua
        // íntegra e não há motivo para propagar o envenenamento.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, item: Item, at: Instant) -> Result<(), QueueFull> {
        let mut inner = self.lock();
        if inner.queue.len() >= CAPACITY {
            return Err(QueueFull);
        }
        inner.queue.push_back(Queued { item, at });
        drop(inner);
        self.notify.notify_one();
        Ok(())
    }

    pub fn push_keyboard(&self, bytes: [u8; KEYBOARD_LEN], at: Instant) -> Result<(), QueueFull> {
        self.push(Item::Keyboard(bytes), at)
    }

    pub fn push_consumer(&self, bytes: [u8; CONSUMER_LEN], at: Instant) -> Result<(), QueueFull> {
        self.push(Item::Consumer(bytes), at)
    }

    pub fn push_buttons(&self, buttons: u8, at: Instant) -> Result<(), QueueFull> {
        self.push(Item::Buttons(MouseReport { buttons, ..Default::default() }), at)
    }

    pub fn push_motion(&self, motion: MouseReport, at: Instant) -> Result<(), QueueFull> {
        let mut inner = self.lock();
        if let Some(Queued { item: Item::Motion(tail), .. }) = inner.queue.back_mut() {
            tail.dx = tail.dx.saturating_add(motion.dx);
            tail.dy = tail.dy.saturating_add(motion.dy);
            tail.wheel = tail.wheel.saturating_add(motion.wheel);
            tail.pan = tail.pan.saturating_add(motion.pan);
            self.metrics.coalesced.fetch_add(1, Relaxed);
            return Ok(());
        }
        drop(inner);
        self.push(Item::Motion(motion), at)
    }

    /// Retira o próximo relatório. `gap` é o intervalo mínimo entre movimentos;
    /// teclas e botões nunca esperam, e o movimento que os antecede sai junto.
    pub fn next(&self, now: Instant, gap: Duration) -> Next {
        let mut inner = self.lock();
        let alone = inner.queue.len() == 1;
        let last_motion = inner.last_motion;
        let Some(head) = inner.queue.front_mut() else { return Next::Empty };
        let queued_at = head.at;
        let (report, motion, done) = match &mut head.item {
            Item::Keyboard(bytes) => (Report::Keyboard(*bytes), false, true),
            Item::Consumer(bytes) => (Report::Consumer(*bytes), false, true),
            Item::Buttons(mouse) => (Report::Mouse(mouse.take_chunk()), false, true),
            Item::Motion(mouse) => {
                if let Some(slot) = last_motion.map(|t| t + gap)
                    && alone
                    && slot > now
                {
                    return Next::WaitUntil(slot);
                }
                let report = Report::Mouse(mouse.take_chunk());
                (report, true, !mouse.has_motion())
            }
        };
        if done {
            inner.queue.pop_front();
        }
        if motion {
            inner.last_motion = Some(now);
        }
        Next::Send { report, queued_at, motion }
    }

    /// Descarta o que não foi enviado (troca de destino ou queda do enlace).
    pub fn clear(&self) {
        let mut inner = self.lock();
        self.metrics.dropped.fetch_add(inner.queue.len() as u64, Relaxed);
        inner.queue.clear();
        inner.last_motion = None;
    }

    pub fn len(&self) -> usize {
        self.lock().queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAP: Duration = Duration::from_millis(8);

    fn outbox() -> Outbox {
        Outbox::new(Arc::default())
    }

    fn motion(dx: i32, dy: i32) -> MouseReport {
        MouseReport { dx, dy, ..Default::default() }
    }

    fn drain(o: &Outbox, now: Instant) -> Vec<Report> {
        let mut out = Vec::new();
        while let Next::Send { report, .. } = o.next(now, GAP) {
            out.push(report);
        }
        out
    }

    #[test]
    fn first_motion_is_immediate_and_the_next_waits() {
        let (o, t) = (outbox(), Instant::now());
        o.push_motion(motion(1, 0), t).unwrap();
        assert!(matches!(o.next(t, GAP), Next::Send { motion: true, .. }));
        o.push_motion(motion(1, 0), t).unwrap();
        assert_eq!(o.next(t, GAP), Next::WaitUntil(t + GAP));
        assert!(matches!(o.next(t + GAP, GAP), Next::Send { .. }));
        assert_eq!(o.next(t + GAP, GAP), Next::Empty);
    }

    #[test]
    fn congestion_merges_motion_without_losing_distance() {
        let (o, t) = (outbox(), Instant::now());
        for _ in 0..10_000 {
            o.push_motion(motion(5, -3), t).unwrap();
        }
        assert_eq!(o.len(), 1);
        let (mut dx, mut dy) = (0, 0);
        let mut now = t;
        loop {
            match o.next(now, GAP) {
                Next::Send { report: Report::Mouse(r), .. } => {
                    dx += i16::from_le_bytes([r[1], r[2]]) as i32;
                    dy += i16::from_le_bytes([r[3], r[4]]) as i32;
                }
                Next::WaitUntil(slot) => now = slot,
                _ => break,
            }
        }
        assert_eq!((dx, dy), (50_000, -30_000));
        assert_eq!(o.metrics.coalesced.load(Relaxed), 9_999);
    }

    #[test]
    fn click_is_never_delayed_nor_reordered_by_motion() {
        let (o, t) = (outbox(), Instant::now());
        o.push_motion(motion(1, 0), t).unwrap();
        o.next(t, GAP); // ocupa a janela de movimento
        o.push_motion(motion(7, 0), t).unwrap();
        o.push_buttons(1, t).unwrap();
        o.push_motion(MouseReport { buttons: 1, dx: 9, ..Default::default() }, t).unwrap();
        o.push_buttons(0, t).unwrap();
        assert_eq!(
            drain(&o, t),
            [
                Report::Mouse([0, 7, 0, 0, 0, 0, 0]),
                Report::Mouse([1, 0, 0, 0, 0, 0, 0]),
                Report::Mouse([1, 9, 0, 0, 0, 0, 0]),
                Report::Mouse([0, 0, 0, 0, 0, 0, 0]),
            ]
        );
    }

    #[test]
    fn full_queue_is_reported_and_keeps_order() {
        let (o, t) = (outbox(), Instant::now());
        for i in 0..CAPACITY {
            let mut bytes = [0; KEYBOARD_LEN];
            bytes[1] = i as u8;
            o.push_keyboard(bytes, t).unwrap();
        }
        assert_eq!(o.push_keyboard([0; KEYBOARD_LEN], t), Err(QueueFull));
        assert_eq!(o.push_motion(motion(1, 1), t), Err(QueueFull));
        for (i, report) in drain(&o, t).iter().enumerate() {
            assert_eq!(report.bytes()[1], i as u8);
        }
    }

    #[test]
    fn clear_counts_what_was_dropped() {
        let (o, t) = (outbox(), Instant::now());
        o.push_buttons(1, t).unwrap();
        o.push_motion(motion(1, 1), t).unwrap();
        o.clear();
        assert!(o.is_empty());
        assert_eq!(o.metrics.dropped.load(Relaxed), 2);
    }
}
