//! Observer and target timing for one paired private sampling experiment.
use std::{
    fmt::Write as _,
    io, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HANDLE},
    System::Threading::{GetCurrentProcess, GetProcessTimes},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cpu {
    user: u64,
    kernel: u64,
}

fn cpu(process: HANDLE) -> io::Result<Cpu> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // The process handle remains valid and each out pointer has distinct storage.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok(Cpu {
        user: ticks(user),
        kernel: ticks(kernel),
    })
}

fn delta(before: Cpu, after: Cpu) -> io::Result<(u128, u128)> {
    let diff = |before: u64, after: u64| {
        after
            .checked_sub(before)
            .map(|n| u128::from(n) * 100)
            .ok_or_else(|| io::Error::other("Windows process CPU counter regressed"))
    };
    Ok((
        diff(before.user, after.user)?,
        diff(before.kernel, after.kernel)?,
    ))
}

struct Start {
    instant: Instant,
    renderer: Cpu,
    observer: Cpu,
}

pub(super) struct Window {
    wall: Duration,
    renderer_ns: (u128, u128),
    observer_ns: (u128, u128),
}

fn start(renderer: HANDLE) -> io::Result<Start> {
    // This pseudohandle belongs to the caller and is valid across the read.
    let current = unsafe { GetCurrentProcess() };
    Ok(Start {
        instant: Instant::now(),
        renderer: cpu(renderer)?,
        observer: cpu(current)?,
    })
}

fn finish(renderer: HANDLE, start: Start) -> io::Result<Window> {
    let current = unsafe { GetCurrentProcess() };
    let renderer_ns = delta(start.renderer, cpu(renderer)?)?;
    let observer_ns = delta(start.observer, cpu(current)?)?;
    Ok(Window {
        wall: start.instant.elapsed(),
        renderer_ns,
        observer_ns,
    })
}

#[derive(Clone, Copy)]
pub(super) struct Attempt {
    pub work: Duration,
    pub wait: Duration,
}

pub(super) struct Pair {
    baseline: Window,
    sample: Window,
}

/// Measure an off/on pair. The on window is padded to the target duration if
/// observation finishes early. The observer is idle outside the sample callback.
pub(super) fn paired<T>(
    renderer: HANDLE,
    window: Duration,
    sample: impl FnOnce() -> io::Result<T>,
) -> io::Result<(T, Pair)> {
    let start_off = start(renderer)?;
    thread::sleep(window.saturating_sub(start_off.instant.elapsed()));
    let baseline = finish(renderer, start_off)?;
    let start_on = start(renderer)?;
    let result = sample()?;
    thread::sleep(window.saturating_sub(start_on.instant.elapsed()));
    let sample = finish(renderer, start_on)?;
    Ok((result, Pair { baseline, sample }))
}

impl Pair {
    pub(super) fn report(
        &self,
        identity: &str,
        desired_window: Duration,
        attempts: &[Attempt],
        valid: bool,
    ) -> String {
        let mut report = format!(
            "gatekit-observer-overhead-v1\n{identity}order=off-then-on\nnominal_window_ns={}\ncausation=unestablished\nrenderer_lifetime_complete={valid}\n",
            desired_window.as_nanos()
        );
        for (label, window) in [("off", &self.baseline), ("on", &self.sample)] {
            writeln!(report, "{label}_wall_ns={}\n{label}_renderer_user_ns={}\n{label}_renderer_kernel_ns={}\n{label}_observer_user_ns={}\n{label}_observer_kernel_ns={}",
                window.wall.as_nanos(), window.renderer_ns.0, window.renderer_ns.1, window.observer_ns.0, window.observer_ns.1).unwrap();
        }
        let (work, wait) = attempts.iter().fold((0, 0), |(work, wait), attempt| {
            (
                work + attempt.work.as_nanos(),
                wait + attempt.wait.as_nanos(),
            )
        });
        writeln!(report, "attempts={}\npss_work_sum_ns={work}\ninter_attempt_wait_sum_ns={wait}\nindex\tpss_work_ns\tinter_attempt_wait_ns", attempts.len()).unwrap();
        for (index, attempt) in attempts.iter().enumerate() {
            writeln!(
                report,
                "{}\t{}\t{}",
                index + 1,
                attempt.work.as_nanos(),
                attempt.wait.as_nanos()
            )
            .unwrap();
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_separate_work_wait_and_counter_units() -> io::Result<()> {
        assert_eq!(
            delta(
                Cpu {
                    user: 10,
                    kernel: 4
                },
                Cpu {
                    user: 12,
                    kernel: 11
                }
            )?,
            (200, 700)
        );
        assert!(
            delta(
                Cpu {
                    user: 10,
                    kernel: 4
                },
                Cpu {
                    user: 9,
                    kernel: 11
                }
            )
            .is_err()
        );
        let (_, pair) = paired(
            unsafe { GetCurrentProcess() },
            Duration::from_millis(10),
            || Ok(()),
        )?;
        assert!(pair.baseline.wall >= Duration::from_millis(10));
        assert!(pair.sample.wall >= Duration::from_millis(10));
        let report = pair.report(
            "session=fixture\n",
            Duration::from_millis(10),
            &[Attempt {
                work: Duration::from_nanos(21),
                wait: Duration::from_nanos(37),
            }],
            true,
        );
        assert!(report.contains("pss_work_sum_ns=21\ninter_attempt_wait_sum_ns=37"));
        assert!(report.contains("\n1\t21\t37\n"));
        Ok(())
    }
}
