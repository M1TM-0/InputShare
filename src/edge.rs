//! Alternância pelas bordas da tela.
//!
//! **Ida** (computador → tablet): exata. A posição do cursor e a geometria dos
//! monitores vêm do Hyprland.
//!
//! **Volta** (tablet → computador): estimada. O HID só transporta deslocamentos
//! e o Android não informa onde está o cursor, portanto [`ReturnTracker`] usa um
//! limite conservador em vez de fingir conhecer a posição.

use std::time::{Duration, Instant};

use crate::config::{Edge, Side};

/// Retângulo de um monitor em coordenadas lógicas do compositor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Fonte da posição do cursor local (Hyprland na prática; simulada nos testes).
pub trait PointerSource {
    fn cursor(&mut self) -> Option<(f64, f64)>;
    fn monitors(&mut self) -> &[Monitor];
}

/// Componente do deslocamento na direção de `side` (positivo = em direção à borda).
fn towards(side: Side, dx: f64, dy: f64) -> f64 {
    match side {
        Side::Left => -dx,
        Side::Right => dx,
        Side::Top => -dy,
        Side::Bottom => dy,
    }
}

/// Posição ao longo da borda externa (0.0 a 1.0) se o cursor estiver encostado
/// nela; `None` se estiver longe ou se houver outro monitor adiante.
pub fn outer_edge_position(monitors: &[Monitor], (x, y): (f64, f64), side: Side) -> Option<f64> {
    // O cursor informado é inteiro e a última posição válida é `limite - 1`;
    // escalas fracionárias podem deixá-lo mais um pixel atrás.
    const SLACK: f64 = 2.0;
    let inside = |m: &Monitor, x: f64, y: f64| {
        x >= m.x && x < m.x + m.width && y >= m.y && y < m.y + m.height
    };
    let m = monitors.iter().find(|m| inside(m, x, y))?;
    let (touching, beyond, along) = match side {
        Side::Left => (x - m.x < SLACK, (m.x - SLACK, y), (y - m.y) / m.height),
        Side::Right => {
            (m.x + m.width - x <= SLACK, (m.x + m.width + SLACK, y), (y - m.y) / m.height)
        }
        Side::Top => (y - m.y < SLACK, (x, m.y - SLACK), (x - m.x) / m.width),
        Side::Bottom => {
            (m.y + m.height - y <= SLACK, (x, m.y + m.height + SLACK), (x - m.x) / m.width)
        }
    };
    let blocked = monitors.iter().any(|m| inside(m, beyond.0, beyond.1));
    (touching && !blocked).then_some(along)
}

/// Consultas ao compositor: no máximo uma a cada 8 ms, e só durante movimento
/// na direção do tablet.
const QUERY_INTERVAL: Duration = Duration::from_millis(8);
/// Uma pausa maior que esta reinicia a contagem de permanência.
const PUSH_PAUSE: Duration = Duration::from_millis(400);

#[derive(Debug, Default)]
pub struct EdgeDetector {
    last_query: Option<Instant>,
    last_push: Option<Instant>,
    touching_since: Option<Instant>,
    pushed: f64,
    /// Depois de uma volta, o cursor precisa sair da borda antes de rearmar.
    waiting_exit: bool,
}

impl EdgeDetector {
    /// Chamado quando o controle volta ao computador.
    pub fn disarm(&mut self) {
        *self = Self { waiting_exit: true, ..Self::default() };
    }

    fn release(&mut self) {
        self.touching_since = None;
        self.pushed = 0.0;
    }

    /// Processa um movimento local; `true` pede a alternância para o tablet.
    pub fn on_motion(
        &mut self,
        config: &Edge,
        (dx, dy): (f64, f64),
        now: Instant,
        source: &mut dyn PointerSource,
    ) -> bool {
        let push = towards(config.side, dx, dy);
        if push <= 0.0 {
            // Afastar-se da borda cancela a tentativa; movimentos paralelos não.
            if push < 0.0 {
                self.release();
            }
            // Para rearmar é preciso confirmar que o cursor de fato saiu.
            if !self.waiting_exit || push == 0.0 {
                return false;
            }
        }
        if self.last_push.is_some_and(|t| now.duration_since(t) > PUSH_PAUSE) {
            self.release();
        }
        self.last_push = Some(now);
        if self.touching_since.is_some() {
            self.pushed += push.max(0.0);
        }
        if self.last_query.is_some_and(|t| now.duration_since(t) < QUERY_INTERVAL) {
            return false;
        }
        self.last_query = Some(now);

        let Some(cursor) = source.cursor() else { return false };
        let region = config.region_start as f64 / 100.0..=config.region_end as f64 / 100.0;
        let touching = outer_edge_position(source.monitors(), cursor, config.side)
            .is_some_and(|along| region.contains(&along));
        if !touching {
            self.waiting_exit = false;
            self.release();
            return false;
        }
        if self.waiting_exit || push <= 0.0 {
            return false;
        }
        let since = *self.touching_since.get_or_insert(now);
        now.duration_since(since) >= Duration::from_millis(config.dwell_ms as u64)
            && self.pushed >= config.push as f64
    }
}

/// Estima quando o cursor do tablet encostou de volta na borda de entrada.
///
/// Ao entrar, o cursor é empurrado até a borda, o que dá uma origem conhecida.
/// Dali em diante, a distância até ela é superestimada: afastar-se conta
/// `AWAY_GAIN` vezes, aproximar-se conta uma. Com a aceleração do Android dentro
/// desse fator, só se volta depois que o cursor já encostou.
#[derive(Debug, Clone, PartialEq)]
pub struct ReturnTracker {
    side: Side,
    limit: f64,
    push: f64,
    distance: f64,
    pushed: f64,
}

const AWAY_GAIN: f64 = 3.0;

impl ReturnTracker {
    pub fn new(config: &Edge) -> Self {
        Self {
            side: config.side,
            limit: config.return_distance as f64,
            push: config.push as f64,
            distance: 0.0,
            pushed: 0.0,
        }
    }

    /// Deslocamento que leva o cursor do tablet até a borda vizinha ao computador.
    pub fn slam(&self) -> (i32, i32) {
        const FAR: i32 = 32767;
        match self.side {
            Side::Left => (FAR, 0),
            Side::Right => (-FAR, 0),
            Side::Top => (0, FAR),
            Side::Bottom => (0, -FAR),
        }
    }

    pub fn on_motion(&mut self, dx: f64, dy: f64) -> bool {
        let away = towards(self.side, dx, dy);
        if away > 0.0 {
            self.distance = (self.distance + away * AWAY_GAIN).min(self.limit);
            self.pushed = 0.0;
            return false;
        }
        let back = -away;
        let used = back.min(self.distance);
        self.distance -= used;
        self.pushed += back - used;
        self.distance <= 0.0 && self.pushed > 0.0 && self.pushed >= self.push
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Monitor = Monitor { x: 0.0, y: 0.0, width: 1600.0, height: 900.0 };
    const EXTERNAL: Monitor = Monitor { x: 1600.0, y: 0.0, width: 1920.0, height: 600.0 };

    struct Fake {
        cursor: (f64, f64),
        monitors: Vec<Monitor>,
        queries: usize,
    }

    impl PointerSource for Fake {
        fn cursor(&mut self) -> Option<(f64, f64)> {
            self.queries += 1;
            Some(self.cursor)
        }
        fn monitors(&mut self) -> &[Monitor] {
            &self.monitors
        }
    }

    fn fake(x: f64, y: f64) -> Fake {
        Fake { cursor: (x, y), monitors: vec![LAPTOP], queries: 0 }
    }

    fn config(dwell_ms: u32, push: u32) -> Edge {
        Edge { enabled: true, dwell_ms, push, ..Edge::default() }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn edges_of_a_single_monitor() {
        let m = [LAPTOP];
        assert_eq!(outer_edge_position(&m, (1599.0, 450.0), Side::Right), Some(0.5));
        assert_eq!(outer_edge_position(&m, (0.0, 0.0), Side::Left), Some(0.0));
        assert_eq!(outer_edge_position(&m, (800.0, 0.0), Side::Top), Some(0.5));
        assert_eq!(outer_edge_position(&m, (400.0, 899.0), Side::Bottom), Some(0.25));
        assert_eq!(outer_edge_position(&m, (1500.0, 450.0), Side::Right), None);
        assert_eq!(outer_edge_position(&m, (9999.0, 450.0), Side::Right), None);
        assert_eq!(outer_edge_position(&[], (0.0, 0.0), Side::Left), None);
    }

    #[test]
    fn inner_edges_between_monitors_do_not_count() {
        let m = [LAPTOP, EXTERNAL];
        assert_eq!(outer_edge_position(&m, (1599.0, 100.0), Side::Right), None);
        // Abaixo do monitor externo a borda do notebook continua sendo externa.
        assert!(outer_edge_position(&m, (1599.0, 800.0), Side::Right).is_some());
        assert!(outer_edge_position(&m, (3519.0, 100.0), Side::Right).is_some());
        assert_eq!(outer_edge_position(&m, (1600.0, 100.0), Side::Left), None);
    }

    #[test]
    fn requires_both_dwell_and_push() {
        let (cfg, t) = (config(100, 50), Instant::now());
        let (mut d, mut src) = (EdgeDetector::default(), fake(1599.0, 450.0));
        assert!(!d.on_motion(&cfg, (40.0, 0.0), t, &mut src));
        assert!(!d.on_motion(&cfg, (40.0, 0.0), t + ms(50), &mut src), "sem permanência");
        assert!(d.on_motion(&cfg, (40.0, 0.0), t + ms(100), &mut src));

        let mut d = EdgeDetector::default();
        assert!(!d.on_motion(&cfg, (1.0, 0.0), t, &mut src));
        assert!(!d.on_motion(&cfg, (1.0, 0.0), t + ms(200), &mut src), "sem empurrão");
    }

    #[test]
    fn pulling_back_or_pausing_restarts() {
        let (cfg, t) = (config(100, 10), Instant::now());
        let (mut d, mut src) = (EdgeDetector::default(), fake(1599.0, 450.0));
        d.on_motion(&cfg, (20.0, 0.0), t, &mut src);
        d.on_motion(&cfg, (-1.0, 0.0), t + ms(50), &mut src);
        assert!(!d.on_motion(&cfg, (20.0, 0.0), t + ms(110), &mut src));
        assert!(!d.on_motion(&cfg, (20.0, 0.0), t + ms(1000), &mut src));
    }

    #[test]
    fn region_limits_the_active_part_of_the_edge() {
        let cfg = Edge { region_start: 25, region_end: 75, ..config(0, 0) };
        let t = Instant::now();
        assert!(EdgeDetector::default().on_motion(&cfg, (5.0, 0.0), t, &mut fake(1599.0, 450.0)));
        assert!(!EdgeDetector::default().on_motion(&cfg, (5.0, 0.0), t, &mut fake(1599.0, 50.0)));
    }

    #[test]
    fn rearms_only_after_leaving_the_edge() {
        let (cfg, t) = (config(0, 0), Instant::now());
        let (mut d, mut src) = (EdgeDetector::default(), fake(1599.0, 450.0));
        d.disarm();
        assert!(!d.on_motion(&cfg, (5.0, 0.0), t, &mut src));
        src.cursor.0 = 1200.0;
        assert!(!d.on_motion(&cfg, (-9.0, 0.0), t + ms(20), &mut src));
        src.cursor.0 = 1599.0;
        assert!(d.on_motion(&cfg, (5.0, 0.0), t + ms(40), &mut src));
    }

    #[test]
    fn compositor_is_queried_sparingly() {
        let (cfg, t) = (config(10_000, 0), Instant::now());
        let (mut d, mut src) = (EdgeDetector::default(), fake(100.0, 100.0));
        for i in 0..1000 {
            d.on_motion(&cfg, (1.0, 0.0), t + ms(i), &mut src);
        }
        assert!(src.queries <= 126, "{} consultas em 1 s", src.queries);
        let before = src.queries;
        for i in 1000..2000 {
            d.on_motion(&cfg, (-1.0, 0.0), t + ms(i), &mut src);
        }
        assert_eq!(src.queries, before, "movimento contrário não consulta");
    }

    #[test]
    fn return_needs_more_travel_than_was_spent_leaving() {
        let cfg = Edge { push: 50, return_distance: 2000, ..Edge::default() };
        let mut r = ReturnTracker::new(&cfg);
        assert_eq!(r.slam(), (-32767, 0));
        assert!(!r.on_motion(100.0, 0.0)); // distância estimada: 300
        assert!(!r.on_motion(-100.0, 0.0));
        assert!(!r.on_motion(-200.0, 0.0));
        assert!(r.on_motion(-50.0, 0.0));
    }

    #[test]
    fn return_distance_is_capped_by_the_screen() {
        let cfg = Edge { push: 50, return_distance: 2000, ..Edge::default() };
        let mut r = ReturnTracker::new(&cfg);
        for _ in 0..1000 {
            r.on_motion(500.0, 0.0);
        }
        assert!(!r.on_motion(-2000.0, 0.0));
        assert!(!r.on_motion(0.0, 30.0), "movimento paralelo não conta");
        assert!(r.on_motion(-50.0, 0.0));
    }
}
