use indicatif::{MultiProgress, ProgressBar, ProgressState, ProgressStyle};
use std::io::Write;
use std::time::Duration;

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
    pub fn bar(&self, len: u64, template: &str) -> ProgressBar {
        self.add(len, template, None)
    }

    /// A bar shown only at the detailed level, placed above `before`.
    pub fn detail_bar(&self, len: u64, template: &str, before: &ProgressBar) -> ProgressBar {
        if self.is_detailed() {
            self.add(len, template, Some(before))
        } else {
            ProgressBar::hidden()
        }
    }

    fn add(&self, len: u64, template: &str, before: Option<&ProgressBar>) -> ProgressBar {
        let Mode::Bars { multi, .. } = &self.mode else {
            return ProgressBar::hidden();
        };
        let bar = ProgressBar::new(len).with_style(style(template));
        let bar = match before {
            Some(before) => multi.insert_before(before, bar),
            None => multi.add(bar),
        };
        bar.enable_steady_tick(Duration::from_millis(120));
        bar
    }
}

fn style(template: &str) -> ProgressStyle {
    ProgressStyle::with_template(template)
        .expect("progress template is valid")
        .progress_chars("=> ")
        .with_key(
            "rate",
            |state: &ProgressState, w: &mut dyn std::fmt::Write| {
                let _ = write!(w, "{:.1}/s", state.per_sec());
            },
        )
        .with_key(
            "photo_rate",
            |state: &ProgressState, w: &mut dyn std::fmt::Write| {
                let per_sec = state.per_sec();
                let _ = if per_sec >= 1.0 || per_sec == 0.0 {
                    write!(w, "{per_sec:.1} photos/s")
                } else {
                    write!(w, "{:.1} s/photo", 1.0 / per_sec)
                };
            },
        )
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
}
