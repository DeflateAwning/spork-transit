//! When will the bus really arrive?
//!
//! Each past trip on the same line and direction is treated as one draw of how
//! delay evolves. For a vehicle already moving, a draw is "delay now plus the
//! delay that trip gained or lost over the same stretch"; before departure it is
//! simply that trip's delay at the stop. Draws are weighted by similarity
//! (time of day, kind of day, recency, and current delay, because late vehicles
//! tend to catch up) and the interval is read off the weighted quantiles.
//!
//! With little history those quantiles would be overconfident, so a prior is
//! mixed in as a handful of pseudo-draws. It is centred on the agency's estimate
//! and widens with the time still to travel. Real trips outweigh it as they
//! accumulate.

use std::collections::HashMap;

use serde::Serialize;

/// Total weight of the prior, in units of perfectly similar past trips.
const PRIOR_WEIGHT: f64 = 4.0;
const TIME_OF_DAY_SD: f64 = 45.0 * 60.0;
const RECENCY_HALF_LIFE_DAYS: f64 = 21.0;
const DELAY_SD: f64 = 150.0;
/// Weight of a weekday trip when predicting a Sunday, and so on.
const OTHER_DAY_KIND: f64 = 0.15;
/// Standard normal quantiles at 5%, 15%, ... 95%.
const NORMAL_DRAWS: [f64; 10] =
    [-1.645, -1.036, -0.674, -0.385, -0.126, 0.126, 0.385, 0.674, 1.036, 1.645];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayKind {
    Weekday,
    Saturday,
    Sunday,
}

impl DayKind {
    pub fn of(date: jiff::civil::Date) -> Self {
        match date.weekday() {
            jiff::civil::Weekday::Saturday => DayKind::Saturday,
            jiff::civil::Weekday::Sunday => DayKind::Sunday,
            _ => DayKind::Weekday,
        }
    }
}

/// One completed or ongoing trip with observed delays in seconds by stop.
#[derive(Debug, Clone)]
pub struct PastTrip {
    pub days_ago: f64,
    pub day_kind: DayKind,
    pub start_secs: i32,
    pub delays: HashMap<String, i32>,
}

/// What is known about the vehicle right now.
#[derive(Debug, Clone, Copy)]
pub struct Anchor<'a> {
    /// Nearest stop already served, where past trips are compared.
    pub stop_id: &'a str,
    pub delay: i32,
    /// Age of the last position report.
    pub age_secs: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Query<'a> {
    pub stop_id: &'a str,
    pub day_kind: DayKind,
    pub start_secs: i32,
    /// None if the trip hasn't started or its position is unknown.
    pub anchor: Option<Anchor<'a>>,
    pub agency_delay: Option<i32>,
    /// Seconds until the scheduled arrival plus current delay.
    pub horizon_secs: f64,
}

/// Delay relative to schedule: the median and an 80% interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Estimate {
    pub p10: i32,
    pub p50: i32,
    pub p90: i32,
    /// How many past trips' worth of evidence this rests on.
    pub evidence: f64,
}

pub fn estimate(q: &Query, history: &[PastTrip]) -> Estimate {
    let mut draws: Vec<(f64, f64)> = Vec::with_capacity(history.len() + NORMAL_DRAWS.len());
    for trip in history {
        let Some(&at_target) = trip.delays.get(q.stop_id) else { continue };
        let gauss = |x: f64, sd: f64| (-0.5 * (x / sd).powi(2)).exp();
        let mut weight = gauss((trip.start_secs - q.start_secs) as f64, TIME_OF_DAY_SD)
            * 0.5f64.powf(trip.days_ago / RECENCY_HALF_LIFE_DAYS);
        if trip.day_kind != q.day_kind {
            weight *= OTHER_DAY_KIND;
        }
        let delay = match q.anchor {
            None => at_target,
            Some(anchor) => {
                let Some(&then) = trip.delays.get(anchor.stop_id) else { continue };
                weight *= gauss((then - anchor.delay) as f64, DELAY_SD);
                anchor.delay + at_target - then
            }
        };
        if weight > 1e-4 {
            draws.push((delay as f64, weight));
        }
    }
    let total: f64 = draws.iter().map(|d| d.1).sum();
    let squares: f64 = draws.iter().map(|d| d.1 * d.1).sum();
    // Kish's effective sample size, capped by similarity to this trip.
    let evidence = if squares > 0.0 { (total * total / squares).min(total) } else { 0.0 };

    let horizon = q.horizon_secs.max(0.0);
    let (center, sd) = match q.anchor {
        Some(a) => {
            (q.agency_delay.unwrap_or(a.delay), 20.0 + 3.0 * (horizon + a.age_secs).sqrt())
        }
        None => (q.agency_delay.unwrap_or(0), (90.0 + 3.0 * horizon.sqrt()).min(300.0)),
    };
    let each = PRIOR_WEIGHT / NORMAL_DRAWS.len() as f64;
    draws.extend(NORMAL_DRAWS.iter().map(|z| (center as f64 + z * sd, each)));

    draws.sort_by(|a, b| a.0.total_cmp(&b.0));
    let [p10, p50, p90] = [0.1, 0.5, 0.9].map(|q| weighted_quantile(&draws, q).round() as i32);
    Estimate { p10, p50, p90, evidence }
}

/// Quantile of sorted (value, weight) pairs, interpolating between midpoints.
fn weighted_quantile(sorted: &[(f64, f64)], q: f64) -> f64 {
    let total: f64 = sorted.iter().map(|d| d.1).sum();
    let target = q * total;
    let mut before = 0.0;
    let mut prev: Option<(f64, f64)> = None;
    for &(value, weight) in sorted {
        let mid = before + weight / 2.0;
        if mid >= target {
            return match prev {
                Some((pv, pm)) => pv + (value - pv) * (target - pm) / (mid - pm),
                None => value,
            };
        }
        prev = Some((value, mid));
        before += weight;
    }
    prev.map_or(0.0, |p| p.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic noise, roughly normal with unit variance.
    struct Rng(u64);
    impl Rng {
        fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as f64 / (1u64 << 31) as f64
        }
        fn normal(&mut self) -> f64 {
            (0..12).map(|_| self.uniform()).sum::<f64>() - 6.0
        }
    }

    /// Trips that start with a random delay, then gain `drift` ± `noise`.
    fn trips(n: usize, drift: f64, noise: f64, rng: &mut Rng) -> Vec<PastTrip> {
        (0..n)
            .map(|i| {
                let a = 60.0 + 60.0 * rng.normal();
                let b = a + drift + noise * rng.normal();
                PastTrip {
                    days_ago: 1.0 + (i % 20) as f64,
                    day_kind: DayKind::Weekday,
                    start_secs: 36_000,
                    delays: HashMap::from([("a".into(), a as i32), ("b".into(), b as i32)]),
                }
            })
            .collect()
    }

    fn query(anchor: Option<Anchor>) -> Query {
        Query {
            stop_id: "b",
            day_kind: DayKind::Weekday,
            start_secs: 36_000,
            anchor,
            agency_delay: None,
            horizon_secs: 600.0,
        }
    }

    #[test]
    fn without_history_the_prior_is_centred_and_widens() {
        let anchor = Some(Anchor { stop_id: "a", delay: 120, age_secs: 0.0 });
        let near = estimate(&Query { horizon_secs: 60.0, ..query(anchor) }, &[]);
        let far = estimate(&Query { horizon_secs: 1800.0, ..query(anchor) }, &[]);
        assert_eq!((near.p50, near.evidence), (120, 0.0));
        assert!(near.p90 - near.p10 < far.p90 - far.p10);
        let agency = estimate(&Query { agency_delay: Some(300), ..query(anchor) }, &[]);
        assert_eq!(agency.p50, 300);
    }

    #[test]
    fn learns_drift_from_past_trips() {
        let history = trips(200, 90.0, 15.0, &mut Rng(1));
        let e = estimate(&query(Some(Anchor { stop_id: "a", delay: 30, age_secs: 0.0 })), &history);
        assert!((e.p50 - 120).abs() < 12, "{e:?}");
        assert!(e.evidence > 20.0);
    }

    #[test]
    fn other_day_kinds_count_for_less() {
        let mut history = trips(50, 0.0, 10.0, &mut Rng(2));
        let same = estimate(&query(None), &history).evidence;
        history.iter_mut().for_each(|t| t.day_kind = DayKind::Sunday);
        assert!(estimate(&query(None), &history).evidence < same * 0.3);
    }

    /// The 80% interval should contain about 80% of outcomes.
    #[test]
    fn interval_is_calibrated() {
        let mut rng = Rng(3);
        let (mut hits, n) = (0, 500);
        for _ in 0..n {
            let history = trips(120, 60.0, 60.0, &mut rng);
            let truth = &trips(1, 60.0, 60.0, &mut rng)[0].delays;
            let anchor = Anchor { stop_id: "a", delay: truth["a"], age_secs: 0.0 };
            let e = estimate(&query(Some(anchor)), &history);
            hits += (e.p10..=e.p90).contains(&truth["b"]) as i32;
        }
        let coverage = hits as f64 / n as f64;
        assert!((0.74..0.88).contains(&coverage), "coverage {coverage}");
    }
}
