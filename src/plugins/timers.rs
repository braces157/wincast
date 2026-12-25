//! Countdown timers, reminders and a stopwatch.
//!
//! One thread serves every timer. It starts with the first one and ends with the last, so
//! nothing runs while no timer is set.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};

use super::datetime::{self, DAY, duration_text};
use super::{Ask, Row, Run, lock};
use crate::core::now_epoch_secs;
use crate::core::types::ExecOutcome;

const MAX_TIMERS: usize = 20;
pub(super) const MAX_SECONDS: i64 = 7 * DAY;
/// Waits are relative and do not count time asleep, so the clock is read again this often.
const RECHECK: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Timer {
    id: u64,
    ends_at: i64,
    label: String,
}

struct State {
    timers: Vec<Timer>,
    awake_until: Option<i64>,
    next_id: u64,
    running: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    timers: Vec::new(),
    awake_until: None,
    next_id: 1,
    running: false,
});
static CHANGED: Condvar = Condvar::new();

fn start(seconds: i64, label: &str) -> Result<()> {
    let mut state = lock(&STATE);
    if state.timers.len() >= MAX_TIMERS {
        return Err(anyhow!("{MAX_TIMERS} timers are already running"));
    }
    ensure_running(&mut state)?;
    let id = state.next_id;
    state.next_id += 1;
    state.timers.push(Timer {
        id,
        ends_at: now_epoch_secs() + seconds,
        label: label.to_owned(),
    });
    CHANGED.notify_one();
    Ok(())
}

/// Keep Awake has a single replaceable deadline outside the user's timer quota.
pub(super) fn set_awake_until(until: Option<i64>) -> Result<()> {
    let mut state = lock(&STATE);
    if until.is_some() {
        ensure_running(&mut state)?;
    }
    state.awake_until = until;
    CHANGED.notify_one();
    Ok(())
}

fn ensure_running(state: &mut State) -> Result<()> {
    if !state.running {
        std::thread::Builder::new()
            .name("wincast-timers".into())
            .stack_size(128 * 1024)
            .spawn(serve)?;
        state.running = true;
    }
    Ok(())
}

fn serve() {
    let mut state = lock(&STATE);
    loop {
        let now = now_epoch_secs();
        let due: Vec<Timer> = state
            .timers
            .extract_if(.., |timer| timer.ends_at <= now)
            .collect();
        let expired = state.awake_until.take_if(|until| *until <= now);
        if !due.is_empty() || expired.is_some() {
            drop(state);
            if let Some(until) = expired {
                super::power::awake_timer_ended(until);
            }
            let labels: Vec<&str> = due.iter().map(|timer| timer.label.as_str()).collect();
            if !labels.is_empty() {
                crate::platform::notice::alarm(&labels.join(" · "), "Time is up");
            }
            state = lock(&STATE);
            continue;
        }
        let Some(next) = state
            .timers
            .iter()
            .map(|timer| timer.ends_at)
            .chain(state.awake_until)
            .min()
        else {
            state.running = false;
            return;
        };
        let wait = Duration::from_secs((next - now).max(1) as u64).min(RECHECK);
        state = CHANGED
            .wait_timeout(state, wait)
            .unwrap_or_else(|err| err.into_inner())
            .0;
    }
}

/// `90`, `10m`, `1h30m`, `1 h 30 min`, `45 sec`. A bare number is minutes.
pub(super) fn take_duration(text: &str) -> Option<(i64, &str)> {
    let mut rest = text.trim_start();
    let mut total = 0i64;
    let mut found = false;
    loop {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 {
            break;
        }
        let number: i64 = rest[..digits].parse().ok()?;
        let after = rest[digits..].trim_start();
        let letters = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let unit = match after[..letters].to_ascii_lowercase().as_str() {
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            // `10 tea`: a bare number of minutes and then the label.
            _ if !found => return (number > 0).then_some((number.checked_mul(60)?, after)),
            _ => break,
        };
        total = total.checked_add(number.checked_mul(unit)?)?;
        found = true;
        rest = after[letters..].trim_start();
    }
    (found && total > 0).then_some((total, rest))
}

fn push_running(out: &mut Vec<Row>) {
    let now = now_epoch_secs();
    let mut timers = lock(&STATE).timers.clone();
    timers.sort_by_key(|timer| timer.ends_at);
    for timer in timers {
        let ends = datetime::to_local(timer.ends_at, None);
        out.push(
            Row::call(
                format!(
                    "{} left · {}",
                    duration_text((timer.ends_at - now).max(0)),
                    timer.label
                ),
                format!("Rings at {}", datetime::clock(ends)),
                "stop",
                "Stop Timer",
                timer.id.to_string(),
            )
            .action("refresh", "Refresh", "Ctrl+R"),
        );
    }
}

fn push_start(seconds: i64, label: &str, out: &mut Vec<Row>) {
    if !(1..=MAX_SECONDS).contains(&seconds) {
        return;
    }
    let ends = datetime::to_local(now_epoch_secs() + seconds, None);
    let label = label.trim();
    let name = if label.is_empty() {
        "Timer".to_owned()
    } else {
        label.to_owned()
    };
    out.push(Row::call(
        format!("Start {} · {name}", duration_text(seconds)),
        format!(
            "Rings at {}, while Wincast is running",
            datetime::clock(ends)
        ),
        "start",
        "Start Timer",
        format!("{seconds} {name}"),
    ));
}

/// `timer 10m tea`
pub(super) fn timer_rows(ask: &Ask, out: &mut Vec<Row>) {
    if ask.text.is_empty() {
        push_running(out);
        for (minutes, label) in [
            (5, "Short break"),
            (10, "Tea"),
            (25, "Focus"),
            (60, "One hour"),
        ] {
            push_start(minutes * 60, label, out);
        }
        return;
    }
    if let Some((seconds, label)) = take_duration(ask.text) {
        push_start(seconds, label, out);
    }
}

/// `remind 17:30 call mom` or `remind 20m check the oven`
pub(super) fn remind_rows(ask: &Ask, out: &mut Vec<Row>) {
    if ask.text.is_empty() {
        push_running(out);
        if out.is_empty() {
            out.push(Row::hint(
                "Remind me at a time or after a while",
                "remind 17:30 call mom, or remind 20m check the oven",
                "remind ",
            ));
        }
        return;
    }
    let text = ask
        .text
        .strip_prefix("me ")
        .unwrap_or(ask.text)
        .trim_start_matches("at ")
        .trim_start_matches("in ");
    // A clock time may contain a space, as in `5 pm`, so two words are tried before one.
    let cuts = text
        .match_indices(' ')
        .map(|(index, _)| index)
        .chain([text.len()]);
    let clock = cuts
        .take(2)
        .filter(|cut| {
            text[..*cut].contains(':') || text[..*cut].to_ascii_lowercase().ends_with('m')
        })
        .filter_map(|cut| Some((super::zones::parse_clock(&text[..cut])?, &text[cut..])))
        .last();
    if let Some((clock, label)) = clock {
        let now = datetime::to_local(now_epoch_secs(), None);
        let wait = (clock - now.rem_euclid(DAY)).rem_euclid(DAY);
        push_start(if wait == 0 { DAY } else { wait }, label, out);
    } else if let Some((seconds, label)) = take_duration(text) {
        push_start(seconds, label, out);
    }
}

pub(super) fn run_timer(run: &Run) -> Result<ExecOutcome> {
    match run.action {
        "start" => {
            let (seconds, label) = run
                .payload
                .split_once(' ')
                .ok_or_else(|| anyhow!("Unknown timer"))?;
            let seconds: i64 = seconds.parse()?;
            start(seconds, label)?;
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Timer set for {}",
                duration_text(seconds)
            )))
        }
        "stop" => {
            let id: u64 = run.payload.parse()?;
            lock(&STATE).timers.retain(|timer| timer.id != id);
            CHANGED.notify_one();
            Ok(ExecOutcome::RefreshAndToast("Timer stopped".into()))
        }
        "refresh" => Ok(ExecOutcome::RefreshResults),
        other => Err(anyhow!("Unknown action {other}")),
    }
}

// ---- Stopwatch ----

/// When the stopwatch started, and the time collected before the last pause.
struct Stopwatch {
    started: Option<std::time::Instant>,
    kept: Duration,
}

static STOPWATCH: Mutex<Stopwatch> = Mutex::new(Stopwatch {
    started: None,
    kept: Duration::ZERO,
});

impl Stopwatch {
    fn elapsed(&self) -> Duration {
        self.kept
            + self
                .started
                .map_or(Duration::ZERO, |started| started.elapsed())
    }
}

fn precise(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        elapsed.subsec_millis() / 100
    )
}

pub(super) fn stopwatch_rows(_: &Ask, out: &mut Vec<Row>) {
    let watch = lock(&STOPWATCH);
    let elapsed = watch.elapsed();
    let (note, label) = match (watch.started, elapsed.is_zero()) {
        (Some(_), _) => ("Running", "Pause"),
        (None, true) => ("Ready", "Start"),
        (None, false) => ("Paused", "Continue"),
    };
    out.push(
        Row::call(precise(elapsed), note, "toggle", label, precise(elapsed))
            .action("refresh", "Refresh", "Ctrl+R")
            .action("copy", "Copy Time", "Ctrl+Shift+C")
            .action("reset", "Reset", "Ctrl+Del"),
    );
}

pub(super) fn run_stopwatch(run: &Run) -> Result<ExecOutcome> {
    let mut watch = lock(&STOPWATCH);
    match run.action {
        "toggle" => {
            if watch.started.is_some() {
                watch.kept = watch.elapsed();
                watch.started = None;
            } else {
                watch.started = Some(std::time::Instant::now());
            }
        }
        "reset" => {
            watch.kept = Duration::ZERO;
            watch.started = None;
        }
        "refresh" => {}
        other => return Err(anyhow!("Unknown action {other}")),
    }
    Ok(ExecOutcome::RefreshResults)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_read_with_their_label() {
        for (text, expected) in [
            ("10", (600, "")),
            ("10m tea", (600, "tea")),
            ("10 tea", (600, "tea")),
            ("1h30m", (5_400, "")),
            ("1 h 30 min walk the dog", (5_400, "walk the dog")),
            ("45 sec", (45, "")),
            ("5m 2 eggs", (300, "2 eggs")),
        ] {
            assert_eq!(take_duration(text), Some(expected), "{text}");
        }
        for bad in ["", "tea", "0", "0m", "99999999999999999999m"] {
            assert_eq!(take_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn keep_awake_is_replaceable_at_capacity_and_the_worker_exits_after_cancellation() {
        for _ in 0..MAX_TIMERS {
            start(3_600, "test").unwrap();
        }
        assert!(start(3_600, "extra").is_err());
        let end = now_epoch_secs() + 3600;
        set_awake_until(Some(end)).unwrap();
        set_awake_until(Some(end + 60)).unwrap();
        assert_eq!(lock(&STATE).awake_until, Some(end + 60));
        assert!(lock(&STATE).running);
        lock(&STATE).timers.clear();
        set_awake_until(None).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while lock(&STATE).running && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!lock(&STATE).running);
    }

    #[test]
    fn elapsed_time_shows_tenths() {
        assert_eq!(precise(Duration::from_millis(3_723_450)), "01:02:03.4");
    }
}
