use indicatif::style::ProgressTracker;
use indicatif::{MultiProgress, ProgressBar, ProgressState, ProgressStyle};
use std::io::Write;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ProgressLevel {
    #[default]
    Detailed,
    Simple,
}

/// Where progress output goes: nowhere (`--quiet`), plain log lines (no terminal), or live bars.
#[derive(Clone)]
pub struct Progress {
    mode: Mode,
}

#[derive(Clone)]
enum Mode {
    Off,
    Lines,
    Bars {
        level: ProgressLevel,
        multi: MultiProgress,
    },
}

impl Progress {
    pub fn new(level: ProgressLevel, quiet: bool) -> Self {
        let multi = MultiProgress::new();
        // indicatif hides bars for non-terminals and TERM=dumb; fall back to lines there.
        let mode = if quiet {
            Mode::Off
        } else if multi.is_hidden() {
            Mode::Lines
        } else {
            Mode::Bars { level, multi }
        };
        Self { mode }
    }

    pub fn off() -> Self {
        Self { mode: Mode::Off }
    }

    pub fn is_detailed(&self) -> bool {
        matches!(
            self.mode,
            Mode::Bars {
                level: ProgressLevel::Detailed,
                ..
            }
        )
    }

    pub fn shows_lines_only(&self) -> bool {
        matches!(self.mode, Mode::Lines)
    }

    /// A log line printed above live bars, or on its own line without a terminal.
    pub fn log(&self, line: impl AsRef<str>) {
        match &self.mode {
            Mode::Off => {}
            Mode::Lines => {
                let _ = writeln!(std::io::stderr(), "{}", line.as_ref());
            }
            Mode::Bars { multi, .. } => {
                let _ = multi.println(line);
            }
        }
    }

    /// A bar shown in both levels; hidden without a terminal.
    pub fn bar(&self, len: u64, template: &str) -> Bar {
        self.add(len, template, None)
    }

    /// An indeterminate spinner shown in both levels; hidden without a terminal.
    pub fn spinner(&self, message: impl Into<String>) -> Bar {
        let Mode::Bars { multi, .. } = &self.mode else {
            return Bar::hidden();
        };
        let skipped = Arc::new(AtomicU64::new(0));
        let bar = ProgressBar::new_spinner()
            .with_style(style("{spinner} {msg}  {elapsed}", &skipped))
            .with_message(message.into());
        let bar = multi.add(bar);
        bar.enable_steady_tick(Duration::from_millis(120));
        Bar { bar, skipped }
    }

    /// A bar shown only at the detailed level, placed above `before`.
    pub fn detail_bar(&self, len: u64, template: &str, before: &ProgressBar) -> Bar {
        if self.is_detailed() {
            self.add(len, template, Some(before))
        } else {
            Bar::hidden()
        }
    }

    fn add(&self, len: u64, template: &str, before: Option<&ProgressBar>) -> Bar {
        let Mode::Bars { multi, .. } = &self.mode else {
            return Bar::hidden();
        };
        let skipped = Arc::new(AtomicU64::new(0));
        let bar = ProgressBar::new(len).with_style(style(template, &skipped));
        let bar = match before {
            Some(before) => multi.insert_before(before, bar),
            None => multi.add(bar),
        };
        bar.enable_steady_tick(Duration::from_millis(120));
        Bar { bar, skipped }
    }
}

/// A progress bar whose rate and ETA ignore work completed by `skip` (cached or resumed).
pub struct Bar {
    bar: ProgressBar,
    skipped: Arc<AtomicU64>,
}

impl Bar {
    fn hidden() -> Self {
        Self {
            bar: ProgressBar::hidden(),
            skipped: Arc::default(),
        }
    }

    /// Counts `n` items as done without letting them speed up the rate.
    pub fn skip(&self, n: u64) {
        self.skipped.fetch_add(n, Ordering::Relaxed);
        self.bar.inc(n);
    }
}

impl Deref for Bar {
    type Target = ProgressBar;

    fn deref(&self) -> &ProgressBar {
        &self.bar
    }
}

/// Mean rate since the bar was created. indicatif's own estimate decays to ~0 between
/// bursts of slow parallel encodes, which made the ETA read days.
#[derive(Clone)]
struct Average {
    skipped: Arc<AtomicU64>,
    skipped_seen: u64,
    unit: Option<&'static str>,
    started: Instant,
    now: Instant,
}

impl ProgressTracker for Average {
    fn clone_box(&self) -> Box<dyn ProgressTracker> {
        Box::new(self.clone())
    }

    fn tick(&mut self, state: &ProgressState, now: Instant) {
        // Skips before any real work (e.g. verifying resumed photos) must not count as working time.
        let skipped = self.skipped.load(Ordering::Relaxed);
        if skipped != self.skipped_seen && state.pos() <= skipped {
            self.started = now;
        }
        self.skipped_seen = skipped;
        self.now = now;
    }

    fn reset(&mut self, _: &ProgressState, now: Instant) {
        (self.started, self.now) = (now, now);
    }

    fn write(&self, state: &ProgressState, w: &mut dyn std::fmt::Write) {
        let done = state
            .pos()
            .saturating_sub(self.skipped.load(Ordering::Relaxed));
        let elapsed = self.now - self.started;
        let _ = match self.unit {
            Some(unit) => w.write_str(&format_rate(done, elapsed, unit)),
            None => {
                let remaining = state.len().unwrap_or(0).saturating_sub(state.pos());
                w.write_str(&format_eta(done, elapsed, remaining))
            }
        };
    }
}

fn style(template: &str, skipped: &Arc<AtomicU64>) -> ProgressStyle {
    let now = Instant::now();
    let average = |unit| Average {
        skipped: skipped.clone(),
        skipped_seen: 0,
        unit,
        started: now,
        now,
    };
    ProgressStyle::with_template(template)
        .expect("progress template is valid")
        .progress_chars("=> ")
        .with_key("encode_rate", average(Some("encode")))
        .with_key("photo_rate", average(Some("photo")))
        .with_key("avg_eta", average(None))
}

fn format_rate(done: u64, elapsed: Duration, unit: &str) -> String {
    if done == 0 || elapsed.is_zero() {
        return format!("-/{unit}");
    }
    let per_sec = done as f64 / elapsed.as_secs_f64();
    if per_sec >= 1.0 {
        format!("{per_sec:.1} {unit}s/s")
    } else {
        format!("{:.1}s/{unit}", 1.0 / per_sec)
    }
}

fn format_eta(done: u64, elapsed: Duration, remaining: u64) -> String {
    if done == 0 {
        return "-".to_string();
    }
    format_duration(elapsed.mul_f64(remaining as f64 / done as f64))
}

pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_compact() {
        assert_eq!(format_duration(Duration::from_secs(9)), "9s");
        assert_eq!(format_duration(Duration::from_secs(133)), "2m13s");
        assert_eq!(format_duration(Duration::from_secs(3720)), "1h02m");
    }

    #[test]
    fn rates_switch_to_seconds_per_item_when_slow() {
        let ten = Duration::from_secs(10);
        assert_eq!(format_rate(0, ten, "encode"), "-/encode");
        assert_eq!(format_rate(25, ten, "encode"), "2.5 encodes/s");
        assert_eq!(format_rate(4, ten, "photo"), "2.5s/photo");
    }

    #[test]
    fn eta_uses_mean_rate() {
        let ten = Duration::from_secs(10);
        assert_eq!(format_eta(0, ten, 5), "-");
        assert_eq!(format_eta(4, ten, 40), "1m40s");
    }
}
