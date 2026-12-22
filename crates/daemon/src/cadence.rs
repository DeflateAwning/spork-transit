//! Decides when to poll a file that is republished at some unknown, roughly
//! regular rate, so that new versions are noticed soon after they appear.
//!
//! This is adaptive polling with a phase-locked loop. We poll quickly at first
//! to learn the period and offset of the refreshes, then sleep until just
//! before the next one is due and poll quickly until it arrives. Random probes
//! and short bursts notice when the pattern changes; without them, polling in
//! step with a wrong guess could look right forever.
//!
//! Times are seconds on any steady clock. No I/O, so it can be simulated.

use std::collections::VecDeque;

/// How many refreshes the rhythm is fitted to.
const HISTORY: usize = 20;
const MIN_HISTORY: usize = 5;
/// A refresh seen only to within more than this says little about the timing.
const MAX_WINDOW: f64 = 12.0;
/// Longest pause in step with a rhythm, in case the rhythm is wrong.
const MAX_PAUSE: f64 = 25.0;

const BURST_INTERVAL: f64 = 6.0;
const LEARN_MIN: f64 = 120.0;
const LEARN_MAX: f64 = 300.0;
const RESYNC_EVERY: f64 = 1800.0;
/// After learning finds no rhythm, or a rhythm is lost, wait before retrying.
const RELEARN_AFTER: f64 = 900.0;
const RESYNC_LENGTH: f64 = 60.0;
const PROBE_CHANCE: f64 = 0.1;
/// Misses or surprises in a row that mean the rhythm has changed.
const MAX_MISSES: u32 = 3;
const MAX_SURPRISES: u32 = 4;

/// Outside bursts, polls average at most one per this many seconds.
const SECS_PER_POLL: f64 = 10.0;
const MAX_SAVED_POLLS: f64 = 6.0;

const FIRST_RETRY: f64 = 15.0;
/// Longer pauses would count as gaps in the uptime statistics.
const MAX_RETRY: f64 = 60.0;
const MAX_RETRY_AFTER: f64 = 900.0;

pub enum Poll {
    New,
    Unchanged,
    Failed { retry_after: Option<f64> },
}

/// The new version appeared after `after` and no later than `by`.
#[derive(Clone, Copy)]
struct Refresh {
    after: f64,
    by: f64,
}

impl Refresh {
    fn precise(&self) -> bool {
        self.by - self.after <= MAX_WINDOW
    }

    fn middle(&self) -> f64 {
        (self.after + self.by) / 2.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Rhythm {
    pub period: f64,
    /// The time of one beat.
    beat: f64,
    /// How long before a beat to start looking.
    lead: f64,
    /// How long after a beat most refreshes have arrived.
    tail: f64,
}

impl Rhythm {
    /// How far `t` is from the nearest beat; negative if before it.
    fn offset(&self, t: f64) -> f64 {
        let x = t - self.beat;
        x - (x / self.period).round() * self.period
    }
}

pub struct Cadence {
    rng: fastrand::Rng,
    /// Interval when there is no rhythm to follow.
    fallback: f64,
    /// Never poll faster than this.
    fastest: f64,
    refreshes: VecDeque<Refresh>,
    rhythm: Option<Rhythm>,
    /// Last time we know which version was current.
    last_ok: Option<f64>,
    /// When the next refresh is expected.
    due: f64,
    /// Whether we have polled in the run-up to `due`.
    looking: bool,
    misses: u32,
    surprises: u32,
    failures: i32,
    learning_since: Option<f64>,
    last_learned: f64,
    burst_until: f64,
    next_resync: f64,
    saved_polls: f64,
    saved_at: f64,
}

impl Cadence {
    pub fn new(now: f64, fallback: f64, fastest: f64, seed: u64) -> Self {
        Cadence {
            rng: fastrand::Rng::with_seed(seed),
            fallback,
            fastest,
            refreshes: VecDeque::new(),
            rhythm: None,
            last_ok: None,
            due: now,
            looking: false,
            misses: 0,
            surprises: 0,
            failures: 0,
            learning_since: Some(now),
            last_learned: now,
            burst_until: now,
            next_resync: now + RESYNC_EVERY,
            saved_polls: MAX_SAVED_POLLS,
            saved_at: now,
        }
    }

    pub fn rhythm(&self) -> Option<Rhythm> {
        self.rhythm
    }

    /// Upper bound on how long the latest version was out before we saw it.
    pub fn last_window(&self) -> Option<f64> {
        self.refreshes.back().map(|r| r.by - r.after)
    }

    /// Record a poll made at `now` and return when to make the next.
    pub fn after_poll(&mut self, now: f64, poll: Poll) -> f64 {
        // Bursts may overspend, but leave no debt.
        let earned = (now - self.saved_at) / SECS_PER_POLL;
        self.saved_polls = ((self.saved_polls + earned).min(MAX_SAVED_POLLS) - 1.0).max(0.0);
        self.saved_at = now;
        match poll {
            Poll::Failed { retry_after } => {
                let wait = (FIRST_RETRY * 2f64.powi(self.failures.min(8))).min(MAX_RETRY);
                self.failures += 1;
                let wait = wait * self.between(0.8, 1.0);
                return now + wait.max(retry_after.unwrap_or(0.0).min(MAX_RETRY_AFTER));
            }
            Poll::New => self.refreshed(now),
            Poll::Unchanged => {}
        }
        self.failures = 0;
        self.last_ok = Some(now);
        self.next(now).max(now + self.fastest)
    }

    fn refreshed(&mut self, now: f64) {
        let Some(after) = self.last_ok else { return };
        // Back after an outage, or on a new timetable: start afresh.
        if self.misses >= MAX_MISSES || self.surprises >= MAX_SURPRISES {
            self.relearn(now);
        }
        let refresh = Refresh { after, by: now };
        self.surprises = if self.rhythm.is_none() || self.looking { 0 } else { self.surprises + 1 };
        self.misses = 0;
        self.looking = false;
        self.refreshes.push_back(refresh);
        if self.refreshes.len() > HISTORY {
            self.refreshes.pop_front();
        }
        // Too few good sightings to judge by is no reason to drop a rhythm.
        if self.refreshes.iter().filter(|r| r.precise()).count() >= MIN_HISTORY {
            self.rhythm = fit(&self.refreshes, self.rhythm.is_some());
        }
        if let Some(rhythm) = self.rhythm {
            let seen = if refresh.precise() { refresh.middle() } else { now };
            self.due = seen - rhythm.offset(seen) + rhythm.period;
        }
    }

    fn relearn(&mut self, now: f64) {
        self.refreshes.clear();
        self.rhythm = None;
        self.surprises = 0;
        self.learning_since = Some(now);
    }

    fn next(&mut self, now: f64) -> f64 {
        if let Some(since) = self.learning_since {
            let learned = self.rhythm.is_some() && now - since >= LEARN_MIN;
            if learned || now - since >= LEARN_MAX {
                self.learning_since = None;
                self.last_learned = now;
                self.next_resync = now + if learned { RESYNC_EVERY } else { RELEARN_AFTER };
            }
        } else if self.rhythm.is_none() && now >= self.next_resync.min(self.last_learned + RELEARN_AFTER) {
            self.relearn(now);
        } else if now >= self.next_resync {
            self.burst_until = now + RESYNC_LENGTH;
            self.next_resync = now + RESYNC_EVERY;
        }
        let burst = self.learning_since.is_some() || now < self.burst_until;

        let mut aim = None;
        if let Some(rhythm) = self.rhythm {
            if now > self.due + rhythm.period / 2.0 {
                self.misses += 1;
                self.due += rhythm.period * ((now - self.due) / rhythm.period).round().max(1.0);
                self.looking = false;
            }
            let mut start = self.due - rhythm.lead;
            self.looking |= now >= start;
            // Short of polls: make one count, once the refresh has probably come.
            if now < start && self.saved_polls + (start - now) / SECS_PER_POLL < 2.0 {
                start = self.due + rhythm.tail;
            }
            if self.misses < MAX_MISSES {
                aim = Some(start);
            }
        }

        if burst {
            return now + BURST_INTERVAL * self.between(0.7, 1.3);
        }
        let Some(start) = aim else { return now + self.fallback * self.between(0.8, 1.2) };
        if now >= start {
            // Out of saved polls: wait for one.
            return now + self.fastest.max((1.0 - self.saved_polls) * SECS_PER_POLL);
        }
        if self.rng.f64() < PROBE_CHANCE {
            return self.between(now, start.min(now + MAX_PAUSE));
        }
        // Not always at the same point before the beat.
        (start + self.between(0.0, self.fastest / 2.0)).min(now + MAX_PAUSE)
    }

    fn between(&mut self, low: f64, high: f64) -> f64 {
        low + self.rng.f64() * (high - low)
    }
}

/// Find the period and offset that best explain the refreshes, if any do.
fn fit(refreshes: &VecDeque<Refresh>, following: bool) -> Option<Rhythm> {
    let seen: Vec<f64> = refreshes.iter().filter(|r| r.precise()).map(Refresh::middle).collect();
    // A refresh we were late for still rules out beats that come after it.
    let error = |rhythm: &Rhythm, r: &Refresh| {
        if r.precise() {
            return rhythm.offset(r.middle()).abs();
        }
        let first_beat = rhythm.beat + ((r.after - rhythm.beat) / rhythm.period).ceil() * rhythm.period;
        (first_beat - r.by).max(0.0)
    };
    // The typical gap is close, but over many cycles a small error adds up.
    let mut gaps: Vec<f64> =
        refreshes.iter().zip(refreshes.iter().skip(1)).map(|(a, b)| b.by - a.by).collect();
    gaps.sort_by(f64::total_cmp);
    let typical = gaps[gaps.len() / 2];

    let mut best: Option<(f64, Rhythm)> = None;
    for step in -50..=50 {
        let period = typical * (1.0 + f64::from(step) * 0.002);
        for &beat in &seen {
            let rhythm = Rhythm { period, beat, lead: 0.0, tail: 0.0 };
            let spread =
                refreshes.iter().map(|r| error(&rhythm, r)).sum::<f64>() / seen.len() as f64 / period;
            if best.is_none_or(|(least, _)| spread < least) {
                best = Some((spread, rhythm));
            }
        }
    }
    let (spread, mut rhythm) = best?;
    // Refreshes at random are up to 0.25 periods off a beat on average, but a
    // few of them always fit something, so ask for a closer fit from fewer.
    // Once following a rhythm, don't give it up over a few stragglers.
    let limit = 0.06 + 0.006 * (seen.len() - MIN_HISTORY) as f64;
    if spread > if following { limit * 1.5 } else { limit } {
        return None;
    }
    // Start early enough for most refreshes, but not for the odd outlier.
    let mut offsets: Vec<f64> =
        refreshes.iter().map(|r| rhythm.offset(if r.precise() { r.middle() } else { r.by })).collect();
    offsets.sort_by(f64::total_cmp);
    rhythm.lead = (1.0 - offsets[offsets.len() / 5]).clamp(1.0, rhythm.period / 3.0);
    let mut late: Vec<f64> = seen.iter().map(|&t| rhythm.offset(t)).collect();
    late.sort_by(f64::total_cmp);
    rhythm.tail = (1.0 + late[late.len() * 3 / 5]).clamp(1.0, rhythm.period / 3.0);
    Some(rhythm)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Run {
        lag: f64,
        per_minute: f64,
        closest: f64,
        longest: f64,
        cadence: Cadence,
    }

    /// Poll a file refreshed at `times`, measuring from `from` onwards.
    fn simulate(times: &[f64], from: f64, seed: u64) -> Run {
        let mut cadence = Cadence::new(0.0, 15.0, 3.0, seed);
        let (mut now, mut seen, mut polls, mut closest) = (0.0, 0, 0, f64::MAX);
        let (mut lag, mut found, mut longest) = (0.0, 0, 0.0);
        let end = *times.last().unwrap();
        while now < end {
            let current = times.partition_point(|&t| t <= now);
            if now >= from {
                polls += 1;
                for t in &times[seen..current] {
                    lag += now - t;
                    found += 1;
                }
            }
            let poll = if current > seen { Poll::New } else { Poll::Unchanged };
            seen = current;
            let next = cadence.after_poll(now, poll);
            closest = f64::min(closest, next - now);
            longest = f64::max(longest, next - now);
            now = next;
        }
        Run {
            lag: lag / f64::from(found),
            per_minute: f64::from(polls) / (end - from) * 60.0,
            closest,
            longest,
            cadence,
        }
    }

    /// Mean lag of polling every `interval` seconds.
    fn fixed(times: &[f64], from: f64, interval: f64) -> f64 {
        let lags: Vec<f64> =
            times.iter().filter(|&&t| t >= from).map(|t| (t / interval).ceil() * interval - t).collect();
        lags.iter().sum::<f64>() / lags.len() as f64
    }

    /// Beats from `start` to `end`, a share of them off by up to `jitter`.
    fn beats(start: f64, end: f64, period: f64, jitter: f64, share: f64) -> Vec<f64> {
        let mut rng = fastrand::Rng::with_seed(7);
        let mut times: Vec<f64> = (0..((end - start) / period) as i32)
            .map(|i| {
                let off = if rng.f64() < share { (rng.f64() * 2.0 - 1.0) * jitter } else { 0.0 };
                start + f64::from(i) * period + off
            })
            .collect();
        times.sort_by(f64::total_cmp);
        times
    }

    const HOURS: f64 = 3600.0;

    #[test]
    fn follows_a_rhythm_sooner_than_fixed_polling() {
        for (name, period, jitter, share, limit) in [
            ("steady 30 s", 30.07, 0.0, 0.0, 2.5),
            ("like Calgary", 30.05, 10.0, 0.4, 5.5),
            ("20 s", 20.0, 1.0, 1.0, 4.5),
            ("60 s", 60.0, 2.0, 1.0, 2.5),
        ] {
            let times = beats(11.3, 4.0 * HOURS, period, jitter, share);
            for seed in 0..3 {
                let run = simulate(&times, 600.0, seed);
                let (at15, at10) = (fixed(&times, 600.0, 15.0), fixed(&times, 600.0, 10.0));
                println!(
                    "{name}: lag {:.1} s at {:.1}/min; fixed 15 s {at15:.1}, 10 s {at10:.1}; {:?}",
                    run.lag, run.per_minute, run.cadence.rhythm
                );
                assert!(run.lag < limit, "{name}: {}", run.lag);
                assert!(run.per_minute < 6.7, "{name}: {}", run.per_minute);
                assert!(run.closest >= 3.0 - 1e-6, "{name}: {}", run.closest);
                assert!(run.longest <= MAX_PAUSE + 1e-6, "{name}: {}", run.longest);
                assert!(run.cadence.rhythm.is_none_or(|r| (r.period - period).abs() < 1.0), "{name}");
            }
        }
    }

    #[test]
    fn adapts_when_the_period_changes_or_the_feed_returns() {
        for (name, gap, period) in
            [("faster", 0.0, 20.0), ("slower", 0.0, 60.0), ("shifted", 13.0, 30.0), ("outage", HOURS, 30.0)]
        {
            let mut times = beats(5.0, 2.0 * HOURS, 30.0, 1.0, 1.0);
            times.extend(beats(2.0 * HOURS + gap, 4.0 * HOURS, period, 1.0, 1.0));
            for seed in 0..3 {
                let run = simulate(&times, 2.0 * HOURS + gap + 1200.0, seed);
                println!(
                    "{name}: lag {:.1} s at {:.1}/min; {:?}",
                    run.lag, run.per_minute, run.cadence.rhythm
                );
                assert!(run.cadence.rhythm.is_none_or(|r| (r.period - period).abs() < 1.0), "{name}");
                assert!(run.lag < 4.5, "{name}: {}", run.lag);
            }
        }
    }

    #[test]
    fn irregular_feeds_cost_no_more_than_the_budget() {
        let mut rng = fastrand::Rng::with_seed(3);
        let mut t = 0.0;
        let times: Vec<f64> = std::iter::repeat_with(|| {
            t += -(1.0 - rng.f64()).ln() * 40.0;
            t
        })
        .take(500)
        .collect();
        for seed in 0..3 {
            let run = simulate(&times, 600.0, seed);
            println!("irregular: lag {:.1} s at {:.1}/min", run.lag, run.per_minute);
            assert!(run.lag < 8.0 && run.per_minute < 6.3, "{} {}", run.lag, run.per_minute);
        }
    }

    #[test]
    fn backs_off_after_failures() {
        let mut cadence = Cadence::new(0.0, 15.0, 3.0, 1);
        let fail = |retry_after| Poll::Failed { retry_after };
        let waits: Vec<f64> = (0..6).map(|_| cadence.after_poll(0.0, fail(None))).collect();
        assert!((12.0..=15.0).contains(&waits[0]) && (48.0..=60.0).contains(&waits[5]), "{waits:?}");
        assert_eq!(cadence.after_poll(0.0, fail(Some(120.0))), 120.0);
        assert_eq!(cadence.after_poll(0.0, fail(Some(1e9))), MAX_RETRY_AFTER);
        assert!(cadence.after_poll(0.0, Poll::Unchanged) < 10.0);
    }
}
