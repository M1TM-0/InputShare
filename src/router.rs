//! Roteamento: transforma eventos de entrada em relatórios HID para o tablet.
//!
//! Lógica pura, sem E/S. Enquanto o destino é o computador, apenas os atalhos
//! são observados; nada é produzido para o tablet.

use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Instant,
};

use serde::{Deserialize, Serialize};

use crate::{
    config::Config,
    edge::ReturnTracker,
    hid::{
        keymap::{self, Usage},
        report::{ConsumerState, KeyboardState, MouseReport},
    },
    hotkey::KeySet,
    metrics::Metrics,
    outbox::{Outbox, QueueFull},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    #[default]
    Computer,
    Tablet,
}

/// Decisão que a camada de captura precisa executar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Toggle,
    Emergency,
    EdgeReturn,
    Congested,
}

impl From<QueueFull> for Signal {
    fn from(_: QueueFull) -> Self {
        Self::Congested
    }
}

/// Unidades de rolagem do libinput equivalentes a um passo de roda.
const SCROLL_STEP: f64 = 15.0;

pub struct Engine {
    config: Arc<Config>,
    outbox: Arc<Outbox>,
    metrics: Arc<Metrics>,
    target: Target,
    held: KeySet,
    keyboard: KeyboardState,
    consumer: ConsumerState,
    buttons: u8,
    /// Movimento bruto acumulado até o próximo SYN_REPORT.
    frame: MouseReport,
    /// Frações de contagem ainda não enviadas.
    remainder: (f64, f64),
    scroll: (f64, f64),
    last_motion: Option<Instant>,
    tracker: Option<ReturnTracker>,
}

impl Engine {
    pub fn new(config: Arc<Config>, outbox: Arc<Outbox>, metrics: Arc<Metrics>) -> Self {
        Self {
            config,
            outbox,
            metrics,
            target: Target::Computer,
            held: KeySet::default(),
            keyboard: KeyboardState::default(),
            consumer: ConsumerState::default(),
            buttons: 0,
            frame: MouseReport::default(),
            remainder: (0.0, 0.0),
            scroll: (0.0, 0.0),
            last_motion: None,
            tracker: None,
        }
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn set_config(&mut self, config: Arc<Config>) {
        // Trocar o mapeamento com teclas pressionadas as deixaria presas.
        if self.target == Target::Tablet && config.input.layout != self.config.input.layout {
            self.release_all(Instant::now());
        }
        self.config = config;
    }

    /// Passa a enviar eventos ao tablet. `by_edge` posiciona o cursor na borda vizinha.
    pub fn enter(&mut self, by_edge: bool, now: Instant) {
        self.reset();
        // Só se entra com tudo solto; um resto aqui seria de um periférico removido.
        self.held = KeySet::default();
        self.target = Target::Tablet;
        self.release_all(now);
        let tracker = ReturnTracker::new(&self.config.edge);
        if by_edge {
            let (dx, dy) = tracker.slam();
            let _ = self.outbox.push_motion(MouseReport { dx, dy, ..Default::default() }, now);
            self.tracker = self.config.edge.auto_return.then_some(tracker);
        }
    }

    /// Devolve o destino ao computador e solta tudo no tablet.
    pub fn leave(&mut self, now: Instant) {
        if self.target == Target::Tablet {
            self.release_all(now);
        }
        self.reset();
    }

    /// Mantém `held`: quem segura Ctrl+Alt pode alternar de novo sem soltá-los.
    fn reset(&mut self) {
        self.target = Target::Computer;
        self.keyboard = KeyboardState::default();
        self.consumer = ConsumerState::default();
        self.buttons = 0;
        self.frame = MouseReport::default();
        self.remainder = (0.0, 0.0);
        self.scroll = (0.0, 0.0);
        self.last_motion = None;
        self.tracker = None;
    }

    /// Esvazia a fila e envia o estado neutro. Relatórios HID são absolutos: um
    /// relatório zerado solta qualquer tecla, tenha ela sido entregue ou não.
    /// Solta tudo no tablet, inclusive o que uma execução anterior tenha deixado preso.
    pub fn release_all(&mut self, now: Instant) {
        self.keyboard = KeyboardState::default();
        self.consumer = ConsumerState::default();
        self.buttons = 0;
        self.outbox.clear();
        // A fila acabou de ser esvaziada; estes três sempre cabem.
        let _ = self.outbox.push_keyboard(self.keyboard.encode(), now);
        let _ = self.outbox.push_consumer(self.consumer.encode(), now);
        let _ = self.outbox.push_buttons(0, now);
    }

    /// Pressionamento ou liberação de tecla ou botão. Repetições do kernel não
    /// devem chegar aqui: o Android gera as suas.
    pub fn key(&mut self, code: u16, pressed: bool, at: Instant) -> Option<Signal> {
        self.held.set(code, pressed);
        if pressed {
            let hotkeys = &self.config.hotkeys;
            if hotkeys.emergency.matches(code, &self.held) {
                return Some(Signal::Emergency);
            }
            if hotkeys.toggle.matches(code, &self.held) {
                return Some(Signal::Toggle);
            }
        }
        if self.target == Target::Computer {
            return None;
        }
        self.metrics.events.fetch_add(1, Relaxed);
        let result = match keymap::lookup(code, self.config.input.layout)? {
            Usage::Modifier(bit) => {
                self.keyboard.set_modifier(bit, pressed).then(|| self.push_keyboard(at))
            }
            Usage::Key(usage) => {
                self.keyboard.set_key(usage, pressed).then(|| self.push_keyboard(at))
            }
            Usage::Consumer(usage) => self
                .consumer
                .set(usage, pressed)
                .then(|| self.outbox.push_consumer(self.consumer.encode(), at)),
            Usage::Button(bit) => {
                // O movimento do mesmo quadro aconteceu antes do clique.
                let flushed = self.sync(at);
                if flushed.is_some() {
                    return flushed;
                }
                let before = self.buttons;
                if pressed {
                    self.buttons |= 1 << bit;
                } else {
                    self.buttons &= !(1 << bit);
                }
                (self.buttons != before).then(|| self.outbox.push_buttons(self.buttons, at))
            }
        };
        result.and_then(Result::err).map(Into::into)
    }

    fn push_keyboard(&self, at: Instant) -> Result<(), QueueFull> {
        self.outbox.push_keyboard(self.keyboard.encode(), at)
    }

    /// Solta as teclas de um periférico que foi desconectado.
    pub fn device_lost(&mut self, held: &KeySet, at: Instant) -> Option<Signal> {
        let mut signal = None;
        for code in held.iter() {
            signal = signal.or(self.key(code, false, at));
        }
        signal
    }

    pub fn buttons_held(&self) -> bool {
        self.held.iter().any(|c| (keymap::BTN_LEFT..=keymap::BTN_TASK).contains(&c))
    }

    /// Movimento e roda brutos de um mouse; aplicados em [`Engine::sync`].
    pub fn relative(&mut self, dx: i32, dy: i32, wheel: i32, pan: i32) {
        self.frame.dx += dx;
        self.frame.dy += dy;
        self.frame.wheel += wheel;
        self.frame.pan += pan;
    }

    /// Fim de um quadro de eventos do mouse.
    pub fn sync(&mut self, at: Instant) -> Option<Signal> {
        let frame = std::mem::take(&mut self.frame);
        if self.target == Target::Computer || !frame.has_motion() {
            return None;
        }
        self.metrics.events.fetch_add(1, Relaxed);
        let (dx, dy) = (frame.dx as f64, frame.dy as f64);
        let mut gain = self.config.input.mouse_sensitivity;
        if frame.dx != 0 || frame.dy != 0 {
            gain *= self.acceleration(dx.hypot(dy), at);
        }
        let sign = if self.config.input.invert_scroll { -1 } else { 1 };
        self.emit_motion((dx, dy), gain, frame.wheel * sign, frame.pan * sign, at)
    }

    /// Movimento de touchpad, já acelerado pelo libinput.
    pub fn touchpad_motion(&mut self, dx: f64, dy: f64, at: Instant) -> Option<Signal> {
        if self.target == Target::Computer {
            return None;
        }
        self.metrics.events.fetch_add(1, Relaxed);
        self.emit_motion((dx, dy), self.config.input.touchpad_sensitivity, 0, 0, at)
    }

    /// Rolagem com dois dedos, em unidades do libinput.
    pub fn touchpad_scroll(&mut self, dx: f64, dy: f64, at: Instant) -> Option<Signal> {
        if self.target == Target::Computer {
            return None;
        }
        self.metrics.events.fetch_add(1, Relaxed);
        self.scroll.0 += dx;
        self.scroll.1 += dy;
        let pan = (self.scroll.0 / SCROLL_STEP).trunc();
        let down = (self.scroll.1 / SCROLL_STEP).trunc();
        self.scroll.0 -= pan * SCROLL_STEP;
        self.scroll.1 -= down * SCROLL_STEP;
        // No libinput, positivo é para baixo; na roda HID, positivo é para cima.
        self.emit_motion((0.0, 0.0), 1.0, -down as i32, pan as i32, at)
    }

    fn acceleration(&mut self, distance: f64, at: Instant) -> f64 {
        let last = self.last_motion.replace(at);
        let strength = self.config.input.mouse_acceleration;
        if strength == 0.0 {
            return 1.0;
        }
        // Abaixo de 0,5 contagem/ms não acelera; acima de 4,5 o ganho é máximo.
        let elapsed_ms = last
            .map_or(8.0, |t| at.saturating_duration_since(t).as_secs_f64() * 1000.0)
            .clamp(1.0, 50.0);
        1.0 + strength * ((distance / elapsed_ms - 0.5) / 4.0).clamp(0.0, 1.0)
    }

    fn emit_motion(
        &mut self,
        (dx, dy): (f64, f64),
        gain: f64,
        wheel: i32,
        pan: i32,
        at: Instant,
    ) -> Option<Signal> {
        let (x, y) = (dx * gain + self.remainder.0, dy * gain + self.remainder.1);
        self.remainder = (x.fract(), y.fract());
        let report = MouseReport { buttons: self.buttons, dx: x as i32, dy: y as i32, wheel, pan };
        if report.has_motion()
            && let Err(full) = self.outbox.push_motion(report, at)
        {
            return Some(full.into());
        }
        // Com um botão pressionado o usuário está arrastando algo no tablet.
        let returning = self.buttons == 0
            && self.tracker.as_mut().is_some_and(|t| t.on_motion(x.trunc(), y.trunc()));
        returning.then_some(Signal::EdgeReturn)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::outbox::{CAPACITY, Next, Report};

    struct Rig {
        engine: Engine,
        outbox: Arc<Outbox>,
        now: Instant,
    }

    impl Rig {
        fn new(edit: impl FnOnce(&mut Config)) -> Self {
            let mut config = Config::default();
            edit(&mut config);
            config.validate().unwrap();
            let metrics = Arc::<Metrics>::default();
            let outbox = Arc::new(Outbox::new(metrics.clone()));
            let engine = Engine::new(Arc::new(config), outbox.clone(), metrics);
            Self { engine, outbox, now: Instant::now() }
        }

        fn on_tablet(edit: impl FnOnce(&mut Config)) -> Self {
            let mut rig = Self::new(edit);
            rig.engine.enter(false, rig.now);
            assert_eq!(rig.drain().len(), 3, "estado neutro inicial");
            rig
        }

        fn key(&mut self, code: u16, pressed: bool) -> Option<Signal> {
            self.engine.key(code, pressed, self.now)
        }

        fn drain(&mut self) -> Vec<Report> {
            let mut out = Vec::new();
            loop {
                match self.outbox.next(self.now, Duration::ZERO) {
                    Next::Send { report, .. } => out.push(report),
                    _ => return out,
                }
            }
        }
    }

    fn keyboard(modifiers: u8, keys: &[u8]) -> Report {
        let mut bytes = [0; 13];
        bytes[0] = modifiers;
        bytes[1..=keys.len()].copy_from_slice(keys);
        Report::Keyboard(bytes)
    }

    #[test]
    fn nothing_reaches_the_tablet_while_the_computer_is_the_target() {
        let mut rig = Rig::new(|_| {});
        assert_eq!(rig.key(30, true), None);
        rig.engine.relative(10, 10, 1, 0);
        assert_eq!(rig.engine.sync(rig.now), None);
        rig.engine.touchpad_motion(5.0, 5.0, rig.now);
        rig.engine.touchpad_scroll(50.0, 50.0, rig.now);
        assert!(rig.outbox.is_empty());
    }

    #[test]
    fn combination_is_sent_in_order() {
        let mut rig = Rig::on_tablet(|_| {});
        for (code, pressed) in [(29, true), (46, true), (46, false), (29, false)] {
            assert_eq!(rig.key(code, pressed), None); // Ctrl+C
        }
        assert_eq!(
            rig.drain(),
            [keyboard(1, &[]), keyboard(1, &[0x06]), keyboard(1, &[]), keyboard(0, &[])]
        );
    }

    #[test]
    fn toggle_releases_what_was_held_on_the_tablet() {
        let mut rig = Rig::on_tablet(|_| {});
        rig.key(29, true);
        rig.key(56, true);
        assert_eq!(rig.key(57, true), Some(Signal::Toggle));
        rig.engine.leave(rig.now);
        let sent = rig.drain();
        // Os modificadores não enviados foram descartados; resta só o estado neutro.
        assert_eq!(sent, [keyboard(0, &[]), Report::Consumer([0; 4]), Report::Mouse([0; 7])]);
        assert_eq!(rig.engine.target(), Target::Computer);
        // Sem soltar Ctrl+Alt, um novo toque em espaço alterna outra vez.
        rig.key(57, false);
        assert_eq!(rig.key(57, true), Some(Signal::Toggle));
    }

    #[test]
    fn emergency_works_with_other_keys_stuck() {
        let mut rig = Rig::on_tablet(|_| {});
        for code in [30, 31, 32] {
            rig.key(code, true);
        }
        rig.key(97, true);
        rig.key(100, true);
        assert_eq!(rig.key(14, true), Some(Signal::Emergency));
    }

    #[test]
    fn unplugged_keyboard_does_not_leave_keys_stuck() {
        let mut rig = Rig::on_tablet(|_| {});
        let mut held = KeySet::default();
        for code in [42, 30, 0x110] {
            rig.key(code, true);
            held.set(code, true);
        }
        rig.drain();
        assert_eq!(rig.engine.device_lost(&held, rig.now), None);
        let sent = rig.drain();
        assert!(sent.contains(&keyboard(0, &[])));
        assert_eq!(sent.last(), Some(&Report::Mouse([0; 7])));
    }

    #[test]
    fn drag_keeps_the_button_during_motion() {
        let mut rig = Rig::on_tablet(|_| {});
        rig.key(0x110, true);
        rig.engine.relative(5, 6, 0, 0);
        rig.engine.sync(rig.now);
        rig.key(0x110, false);
        assert_eq!(
            rig.drain(),
            [
                Report::Mouse([1, 0, 0, 0, 0, 0, 0]),
                Report::Mouse([1, 5, 0, 6, 0, 0, 0]),
                Report::Mouse([0, 0, 0, 0, 0, 0, 0]),
            ]
        );
    }

    #[test]
    fn fractional_sensitivity_does_not_lose_slow_motion() {
        let mut rig = Rig::on_tablet(|c| c.input.mouse_sensitivity = 0.25);
        for _ in 0..100 {
            rig.engine.relative(1, -1, 0, 0);
            rig.engine.sync(rig.now);
        }
        let Report::Mouse(r) = rig.drain()[0] else { panic!() };
        assert_eq!(i16::from_le_bytes([r[1], r[2]]), 25);
        assert_eq!(i16::from_le_bytes([r[3], r[4]]), -25);
    }

    #[test]
    fn acceleration_only_affects_fast_motion() {
        let mut rig = Rig::on_tablet(|c| c.input.mouse_acceleration = 1.0);
        let step = |rig: &mut Rig, counts| {
            rig.now += Duration::from_millis(8);
            rig.engine.relative(counts, 0, 0, 0);
            rig.engine.sync(rig.now);
            let Report::Mouse(r) = rig.drain()[0] else { panic!() };
            i16::from_le_bytes([r[1], r[2]])
        };
        assert_eq!(step(&mut rig, 2), 2);
        assert_eq!(step(&mut rig, 400), 800);
    }

    #[test]
    fn scroll_directions() {
        let mut rig = Rig::on_tablet(|c| c.input.invert_scroll = true);
        rig.engine.relative(0, 0, 2, -1);
        rig.engine.sync(rig.now);
        assert_eq!(rig.drain(), [Report::Mouse([0, 0, 0, 0, 0, -2i8 as u8, 1])]);
        // Dois dedos: 40 unidades para baixo = 2 passos, com sobra preservada.
        rig.engine.touchpad_scroll(0.0, 40.0, rig.now);
        assert_eq!(rig.drain(), [Report::Mouse([0, 0, 0, 0, 0, -2i8 as u8, 0])]);
        rig.engine.touchpad_scroll(0.0, 5.0, rig.now);
        assert_eq!(rig.drain(), [Report::Mouse([0, 0, 0, 0, 0, -1i8 as u8, 0])]);
    }

    #[test]
    fn congestion_asks_for_local_control() {
        let mut rig = Rig::on_tablet(|_| {});
        let mut signal = None;
        for i in 0..CAPACITY + 1 {
            signal = rig.key(30, i % 2 == 0);
        }
        assert_eq!(signal, Some(Signal::Congested));
        rig.engine.leave(rig.now);
        assert_eq!(rig.drain()[0], keyboard(0, &[]));
    }

    #[test]
    fn edge_entry_slams_the_cursor_and_can_return() {
        let mut rig = Rig::new(|c| {
            c.edge.auto_return = true;
            c.edge.push = 20;
        });
        rig.engine.enter(true, rig.now);
        let Some(Report::Mouse(slam)) = rig.drain().pop() else { panic!() };
        assert_eq!(i16::from_le_bytes([slam[1], slam[2]]), -32767);
        rig.engine.relative(10, 0, 0, 0);
        assert_eq!(rig.engine.sync(rig.now), None);
        rig.engine.relative(-49, 0, 0, 0);
        assert_eq!(rig.engine.sync(rig.now), None);
        rig.engine.relative(-1, 0, 0, 0);
        assert_eq!(rig.engine.sync(rig.now), Some(Signal::EdgeReturn));
    }

    #[test]
    fn layout_change_with_keys_held_releases_them() {
        let mut rig = Rig::on_tablet(|_| {});
        rig.key(89, true);
        let mut config = Config::default();
        config.input.layout = crate::config::KeyboardLayout::Us;
        rig.engine.set_config(Arc::new(config));
        assert_eq!(rig.drain()[0], keyboard(0, &[]));
    }
}
