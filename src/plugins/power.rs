//! Battery, keep-awake, power plans and the shutdown timer.

use std::sync::Mutex;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::System::Power::{
    ACCESS_SCHEME, GetSystemPowerStatus, POWER_REQUEST_TYPE, PowerClearRequest, PowerCreateRequest,
    PowerEnumerate, PowerGetActiveScheme, PowerReadFriendlyName, PowerRequestDisplayRequired,
    PowerRequestSystemRequired, PowerSetActiveScheme, PowerSetRequest, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};
use windows::core::{GUID, PWSTR, w};

use super::datetime::{self, duration_text};
use super::{Ask, Row, Run, lock, timers};
use crate::core::now_epoch_secs;
use crate::core::types::ExecOutcome;

// ---- Battery ----

fn power_status() -> Option<SYSTEM_POWER_STATUS> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid out pointer.
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    Some(status)
}

pub(super) fn on_battery() -> bool {
    power_status().is_some_and(|status| status.ACLineStatus == 0)
}

pub(super) fn battery_rows(_: &Ask, out: &mut Vec<Row>) {
    const NO_BATTERY: u8 = 128;
    const UNKNOWN: u8 = 255;
    const CHARGING: u8 = 8;
    let Some(status) = power_status() else {
        return;
    };
    if status.BatteryFlag == UNKNOWN || status.BatteryFlag & NO_BATTERY != 0 {
        out.push(Row::hint(
            "No battery",
            "This PC runs on mains power",
            "battery",
        ));
        return;
    }
    let percent = status.BatteryLifePercent;
    let state = match (status.ACLineStatus, status.BatteryFlag & CHARGING != 0) {
        (1, true) => "Charging",
        (1, false) => "Plugged in, not charging",
        _ => "On battery",
    };
    let left = i64::from(status.BatteryLifeTime);
    let note = if status.ACLineStatus == 0 && left > 0 && status.BatteryLifeTime != u32::MAX {
        format!("{state}, about {} left", duration_text(left))
    } else {
        state.to_owned()
    };
    out.push(
        Row::call(
            format!("Battery {percent}%"),
            note,
            "battery_report",
            "Open Battery Report",
            "",
        )
        .meta("Charge", format!("{percent}%"))
        .meta("State", state)
        .meta(
            "Saver",
            if status.SystemStatusFlag == 1 {
                "On"
            } else {
                "Off"
            },
        ),
    );
    out.push(Row::open(
        "Battery Settings",
        "Usage by app and battery saver",
        "ms-settings:batterysaver",
    ));
}

/// Windows writes the health report itself: capacity when new, capacity now, and usage.
fn battery_report(run: &Run) -> Result<ExecOutcome> {
    let path = run.env.data_dir.join("battery-report.html");
    let done = hidden_command("powercfg.exe")
        .args(["/batteryreport", "/output"])
        .arg(&path)
        .status()?;
    if !done.success() {
        return Err(anyhow!("Windows could not create the battery report"));
    }
    crate::platform::launch::open_on_monitor(&path.to_string_lossy(), run.env.target_monitor)?;
    Ok(ExecOutcome::Hide)
}

/// A console program started from System32 without a window.
pub(super) fn hidden_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command =
        std::process::Command::new(std::path::Path::new(&root).join("System32").join(program));
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

// ---- Keep awake ----

struct Awake {
    /// An open power request, as an address so it can live in a static.
    request: Option<isize>,
    until: Option<i64>,
}

static AWAKE: Mutex<Awake> = Mutex::new(Awake {
    request: None,
    until: None,
});
const REQUESTS: [POWER_REQUEST_TYPE; 2] = [PowerRequestDisplayRequired, PowerRequestSystemRequired];

fn keep_awake(seconds: Option<i64>) -> Result<()> {
    let mut awake = lock(&AWAKE);
    if awake.request.is_none() {
        // `powercfg /requests` shows this text next to the program name.
        let reason = w!("Keep Awake was turned on in Wincast");
        let context = REASON_CONTEXT {
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.0.cast_mut()),
            },
        };
        // SAFETY: Windows copies the reason text. The handle is closed by `let_sleep`, or by
        // Windows when the process ends, which also drops the request.
        unsafe {
            let request = PowerCreateRequest(&context)?;
            for kind in REQUESTS {
                if let Err(err) = PowerSetRequest(request, kind) {
                    let _ = CloseHandle(request);
                    return Err(err.into());
                }
            }
            awake.request = Some(request.0 as isize);
        }
    }
    let until = seconds.map(|seconds| now_epoch_secs() + seconds);
    if until != awake.until
        && let Err(err) = timers::set_awake_until(until)
    {
        release_request(&mut awake);
        return Err(err);
    }
    awake.until = until;
    Ok(())
}

fn let_sleep() {
    let mut awake = lock(&AWAKE);
    let _ = timers::set_awake_until(None);
    release_request(&mut awake);
}

fn release_request(awake: &mut Awake) {
    awake.until = None;
    if let Some(request) = awake.request.take() {
        let request = HANDLE(request as *mut _);
        // SAFETY: The handle was created by `keep_awake` and was taken out of the state.
        unsafe {
            for kind in REQUESTS {
                let _ = PowerClearRequest(request, kind);
            }
            let _ = CloseHandle(request);
        }
    }
}

/// Called when a timed keep-awake ends. A later, longer request keeps running.
pub(super) fn awake_timer_ended(expired: i64) {
    let mut awake = lock(&AWAKE);
    if awake.until == Some(expired) {
        release_request(&mut awake);
    }
}

pub(super) fn awake_rows(ask: &Ask, out: &mut Vec<Row>) {
    let (on, until) = {
        let awake = lock(&AWAKE);
        (awake.request.is_some(), awake.until)
    };
    if let Some((seconds, _)) = timers::take_duration(ask.text) {
        if seconds > timers::MAX_SECONDS {
            return;
        }
        let ends = datetime::to_local(now_epoch_secs() + seconds, None);
        out.push(Row::call(
            format!("Keep Awake for {}", duration_text(seconds)),
            format!("Until {}", datetime::clock(ends)),
            "awake",
            "Keep Awake",
            seconds.to_string(),
        ));
        return;
    }
    if on {
        let note = match until {
            Some(until) => format!(
                "On until {}",
                datetime::clock(datetime::to_local(until, None))
            ),
            None => "On until you turn it off".into(),
        };
        out.push(Row::call(
            "Let the PC Sleep Again",
            note,
            "sleep_ok",
            "Turn Off",
            "",
        ));
        return;
    }
    out.push(Row::call(
        "Keep Awake",
        "The screen and PC stay on until you turn this off",
        "awake",
        "Keep Awake",
        "",
    ));
    for hours in [1, 2, 4] {
        let plural = if hours == 1 { "" } else { "s" };
        out.push(Row::call(
            format!("Keep Awake for {hours} Hour{plural}"),
            "Turns itself off",
            "awake",
            "Keep Awake",
            (hours * 3600).to_string(),
        ));
    }
}

// ---- Power plans ----

fn plan_name(plan: &GUID) -> Option<String> {
    let mut buffer = [0u16; 128];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: `bytes` is the size of `buffer`, and both outlive the call.
    let status = unsafe {
        PowerReadFriendlyName(
            None,
            Some(plan),
            None,
            None,
            Some(buffer.as_mut_ptr().cast()),
            &mut bytes,
        )
    };
    let end = buffer.iter().position(|unit| *unit == 0)?;
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buffer[..end]))
}

fn active_plan() -> Option<GUID> {
    let mut plan = std::ptr::null_mut();
    // SAFETY: On success Windows allocates one GUID, which is copied and then freed.
    unsafe {
        if PowerGetActiveScheme(None, &mut plan) != ERROR_SUCCESS || plan.is_null() {
            return None;
        }
        let value = *plan;
        LocalFree(Some(HLOCAL(plan.cast())));
        Some(value)
    }
}

fn plans() -> Vec<GUID> {
    (0..32)
        .map_while(|index| {
            let mut plan = GUID::default();
            let mut bytes = size_of::<GUID>() as u32;
            // SAFETY: The buffer is one GUID, which is what this access flag returns.
            let status = unsafe {
                PowerEnumerate(
                    None,
                    None,
                    None,
                    ACCESS_SCHEME,
                    index,
                    Some((&raw mut plan).cast()),
                    &mut bytes,
                )
            };
            (status == ERROR_SUCCESS).then_some(plan)
        })
        .collect()
}

pub(super) fn plan_rows(_: &Ask, out: &mut Vec<Row>) {
    let active = active_plan();
    for plan in plans() {
        let Some(name) = plan_name(&plan) else {
            continue;
        };
        let note = if active == Some(plan) {
            "Active power plan"
        } else {
            "Power plan"
        };
        out.push(Row::call(
            name,
            note,
            "plan",
            "Use This Plan",
            format!("{:032x}", plan.to_u128()),
        ));
    }
    out.push(Row::open(
        "Power Mode Settings",
        "Best efficiency, balanced or best performance",
        "ms-settings:powersleep",
    ));
}

// ---- Shutdown timer ----

pub(super) fn shutdown_rows(ask: &Ask, out: &mut Vec<Row>) {
    if let Some((seconds, _)) = timers::take_duration(ask.text) {
        if seconds > timers::MAX_SECONDS {
            return;
        }
        let seconds = seconds.max(60);
        let ends = datetime::to_local(now_epoch_secs() + seconds, None);
        for (action, title) in [("off_at", "Shut Down"), ("restart_at", "Restart")] {
            out.push(Row::call(
                format!("{title} in {}", duration_text(seconds)),
                format!("At {}. Unsaved work may be lost", datetime::clock(ends)),
                action,
                title,
                seconds.to_string(),
            ));
        }
    } else if ask.text.is_empty() {
        out.push(Row::hint(
            "Shut down or restart later",
            "Type a time, such as shutdown 45m",
            "shutdown ",
        ));
    }
    out.push(Row::call(
        "Cancel Scheduled Shutdown",
        "Stops a shutdown or restart that is waiting",
        "off_cancel",
        "Cancel Shutdown",
        "",
    ));
}

fn shutdown_args(action: &str, seconds: &str) -> Result<Vec<String>> {
    let flag = match action {
        "off_at" => "/s",
        "restart_at" => "/r",
        "off_cancel" => return Ok(vec!["/a".into()]),
        other => return Err(anyhow!("Unknown action {other}")),
    };
    let seconds: u32 = seconds.parse().map_err(|_| anyhow!("Unknown time"))?;
    // Below a minute there would be no time to cancel.
    Ok(vec![flag.into(), "/t".into(), seconds.max(60).to_string()])
}

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    match run.action {
        "battery_report" => battery_report(run),
        "awake" => {
            let seconds = run.payload.parse::<i64>().ok();
            keep_awake(seconds)?;
            Ok(ExecOutcome::RefreshAndToast("The PC stays awake".into()))
        }
        "sleep_ok" => {
            let_sleep();
            Ok(ExecOutcome::RefreshAndToast(
                "The PC may sleep again".into(),
            ))
        }
        "plan" => {
            let plan = GUID::from_u128(u128::from_str_radix(run.payload, 16)?);
            // SAFETY: `plan` is a live GUID.
            let status = unsafe { PowerSetActiveScheme(None, Some(&plan)) };
            if status != ERROR_SUCCESS {
                return Err(anyhow!("Windows did not switch the power plan"));
            }
            let name = plan_name(&plan).unwrap_or_default();
            Ok(ExecOutcome::RefreshAndToast(format!("Power plan: {name}")))
        }
        action => {
            let done = hidden_command("shutdown.exe")
                .args(shutdown_args(action, run.payload)?)
                .status()?;
            Ok(match (action, done.success()) {
                ("off_cancel", true) => ExecOutcome::Toast("Shutdown canceled".into()),
                ("off_cancel", false) => ExecOutcome::Toast("No shutdown was scheduled".into()),
                (_, true) => ExecOutcome::Toast("Scheduled. Type shutdown to cancel".into()),
                (_, false) => return Err(anyhow!("A shutdown is already scheduled")),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_awake_holds_one_request_and_releases_it() {
        keep_awake(None).unwrap();
        let first = lock(&AWAKE).request;
        keep_awake(None).unwrap();
        assert_eq!(lock(&AWAKE).request, first);
        awake_timer_ended(1);
        assert!(
            lock(&AWAKE).request.is_some(),
            "an open-ended request has no end"
        );
        lock(&AWAKE).until = Some(2);
        awake_timer_ended(1);
        assert!(lock(&AWAKE).request.is_some());
        awake_timer_ended(2);
        assert!(lock(&AWAKE).request.is_none());
    }

    #[test]
    fn the_active_plan_is_listed_and_named() {
        let active = active_plan().expect("Windows always has an active plan");
        assert!(plans().contains(&active));
        assert!(!plan_name(&active).unwrap().is_empty());
    }

    #[test]
    fn shutdown_commands_leave_time_to_cancel() {
        assert_eq!(
            shutdown_args("off_at", "2700").unwrap(),
            ["/s", "/t", "2700"]
        );
        assert_eq!(
            shutdown_args("restart_at", "5").unwrap(),
            ["/r", "/t", "60"]
        );
        assert_eq!(shutdown_args("off_cancel", "").unwrap(), ["/a"]);
        assert!(shutdown_args("off_at", "/f").is_err());
        assert!(shutdown_args("format", "60").is_err());
    }
}
