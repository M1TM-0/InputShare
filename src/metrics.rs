//! Contadores e histogramas sem bloqueio, atualizados no caminho crítico.
//!
//! Só são registradas quantidades e tempos: nunca quais teclas foram usadas.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// Faixas logarítmicas (4 por oitava) de 1 µs a ~1 s.
const BUCKETS: usize = 80;

#[derive(Debug)]
pub struct Histogram {
    buckets: [AtomicU64; BUCKETS],
    max_us: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self { buckets: [const { AtomicU64::new(0) }; BUCKETS], max_us: AtomicU64::new(0) }
    }
}

fn bucket_of(us: u64) -> usize {
    let us = us.max(1);
    let octave = us.ilog2() as usize;
    // Dois bits logo abaixo do mais significativo dividem a oitava em quatro.
    let quarter = if octave >= 2 { (us >> (octave - 2)) & 3 } else { (us << (2 - octave)) & 3 };
    (octave * 4 + quarter as usize).min(BUCKETS - 1)
}

/// Limite superior da faixa, em µs.
fn bucket_limit(index: usize) -> f64 {
    2f64.powi((index / 4) as i32) * (1.0 + ((index % 4) + 1) as f64 / 4.0)
}

impl Histogram {
    pub fn record(&self, value: Duration) {
        let us = value.as_micros().min(u64::MAX as u128) as u64;
        self.buckets[bucket_of(us)].fetch_add(1, Relaxed);
        self.max_us.fetch_max(us, Relaxed);
    }

    pub fn summary(&self) -> Option<Percentiles> {
        let counts: Vec<u64> = self.buckets.iter().map(|b| b.load(Relaxed)).collect();
        let total: u64 = counts.iter().sum();
        if total == 0 {
            return None;
        }
        let max_us = self.max_us.load(Relaxed) as f64;
        let percentile = |p: f64| {
            let rank = (total as f64 * p).ceil().max(1.0) as u64;
            let mut seen = 0;
            for (i, count) in counts.iter().enumerate() {
                seen += count;
                if seen >= rank {
                    return bucket_limit(i).min(max_us.max(1.0));
                }
            }
            max_us
        };
        Some(Percentiles {
            samples: total,
            p50_us: percentile(0.50),
            p99_us: percentile(0.99),
            max_us,
        })
    }

    pub fn reset(&self) {
        self.buckets.iter().for_each(|b| b.store(0, Relaxed));
        self.max_us.store(0, Relaxed);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Percentiles {
    pub samples: u64,
    pub p50_us: f64,
    pub p99_us: f64,
    pub max_us: f64,
}

/// Tempo legível: `850 µs` ou `12.30 ms`.
pub fn milliseconds(us: f64) -> String {
    if us < 1000.0 { format!("{us:.0} µs") } else { format!("{:.2} ms", us / 1000.0) }
}

pub fn describe(percentiles: Option<Percentiles>) -> String {
    percentiles.map_or("sem amostras".into(), |p| {
        format!(
            "mediana {}, p99 {}, máximo {} ({} amostras)",
            milliseconds(p.p50_us),
            milliseconds(p.p99_us),
            milliseconds(p.max_us),
            p.samples
        )
    })
}

#[derive(Debug, Default)]
pub struct Metrics {
    /// Eventos de entrada destinados ao tablet.
    pub events: AtomicU64,
    /// Relatórios HID entregues ao BlueZ.
    pub reports: AtomicU64,
    /// Movimentos fundidos em um relatório ainda não enviado.
    pub coalesced: AtomicU64,
    /// Relatórios descartados por congestionamento ou desconexão.
    pub dropped: AtomicU64,
    /// Do carimbo do kernel até a fila de saída.
    pub capture: Histogram,
    /// Da fila até a entrega ao BlueZ, sem a espera proposital do agrupamento.
    pub dispatch: Histogram,
    /// Espera proposital de movimentos agrupados.
    pub pacing: Histogram,
    /// Ida e volta medida no rádio (leitura GATT no tablet).
    pub round_trip: Histogram,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricsSnapshot {
    pub events: u64,
    pub events_per_second: f64,
    pub reports: u64,
    pub pending: usize,
    pub coalesced: u64,
    pub dropped: u64,
    pub capture: Option<Percentiles>,
    pub dispatch: Option<Percentiles>,
    pub pacing: Option<Percentiles>,
    pub round_trip: Option<Percentiles>,
}

impl Metrics {
    pub fn snapshot(&self, pending: usize, events_per_second: f64) -> MetricsSnapshot {
        MetricsSnapshot {
            events: self.events.load(Relaxed),
            events_per_second,
            reports: self.reports.load(Relaxed),
            pending,
            coalesced: self.coalesced.load(Relaxed),
            dropped: self.dropped.load(Relaxed),
            capture: self.capture.summary(),
            dispatch: self.dispatch.summary(),
            pacing: self.pacing.summary(),
            round_trip: self.round_trip.summary(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_monotonic_and_bound_their_values() {
        let mut last = 0;
        for us in 1..200_000u64 {
            let b = bucket_of(us);
            assert!(b >= last);
            assert!(us as f64 <= bucket_limit(b), "{us} > {}", bucket_limit(b));
            assert!(bucket_limit(b) <= us as f64 * 1.25 + 1.0, "faixa larga demais em {us}");
            last = b;
        }
        assert_eq!(bucket_of(u64::MAX), BUCKETS - 1);
    }

    #[test]
    fn percentiles() {
        let h = Histogram::default();
        assert!(h.summary().is_none());
        for us in 1..=1000 {
            h.record(Duration::from_micros(us));
        }
        let s = h.summary().unwrap();
        assert_eq!(s.samples, 1000);
        assert!((500.0..=640.0).contains(&s.p50_us), "{}", s.p50_us);
        assert!((990.0..=1000.0).contains(&s.p99_us), "{}", s.p99_us);
        assert_eq!(s.max_us, 1000.0);
        h.reset();
        assert!(h.summary().is_none());
    }
}
