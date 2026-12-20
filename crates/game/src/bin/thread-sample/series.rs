use super::*;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;

const OBSERVATION_LIMIT: Duration = Duration::from_secs(10);
const SOFT_LIMIT: Duration = Duration::from_millis(9950);

#[derive(Clone, Copy)]
pub(super) struct RvaRange {
    start: u32,
    end: u32,
}

impl RvaRange {
    pub(super) fn parse(start: &str, length: &str) -> io::Result<Self> {
        let start = start
            .strip_prefix("0x")
            .or_else(|| start.strip_prefix("0X"))
            .unwrap_or(start);
        let start = u32::from_str_radix(start, 16).map_err(io::Error::other)?;
        let length: u32 = length.parse().map_err(io::Error::other)?;
        let end = start
            .checked_add(length)
            .filter(|_| (1..=4096).contains(&length))
            .ok_or_else(|| {
                io::Error::other("RVA range length must be 1–4096 with no address overflow")
            })?;
        Ok(Self { start, end })
    }

    pub(super) fn contains(self, rva: u64) -> bool {
        (u64::from(self.start)..u64::from(self.end)).contains(&rva)
    }
}

pub(super) struct Options<'a> {
    count: u32,
    interval: Duration,
    directory: &'a Path,
    measure: bool,
    range: Option<RvaRange>,
}

impl<'a> Options<'a> {
    pub(super) fn new(
        count: &str,
        interval: &str,
        directory: &'a Path,
        measure: bool,
    ) -> io::Result<Self> {
        let count: u32 = count.parse().map_err(io::Error::other)?;
        let interval: u64 = interval.parse().map_err(io::Error::other)?;
        if !(1..=100).contains(&count)
            || !(10..=10_000).contains(&interval)
            || u64::from(count - 1) * interval >= SOFT_LIMIT.as_millis() as u64
        {
            return Err(io::Error::other(
                "Expected 1–100 observations, interval ≥10 ms, and final start before 9.95 s",
            ));
        }
        Ok(Self {
            count,
            interval: Duration::from_millis(interval),
            directory,
            measure,
            range: None,
        })
    }

    pub(super) fn with_range(mut self, range: Option<RvaRange>) -> Self {
        self.range = range;
        self
    }

    pub(super) fn validate_range(&self, target: &Target, mapped_size: u32) -> io::Result<()> {
        if let Some(range) = self.range {
            if range.end > mapped_size {
                return Err(io::Error::other("RVA range is outside the mapped image"));
            }
            target.validate_primary_text_range(range.start, range.end - range.start)?;
        }
        Ok(())
    }
}

struct Observation {
    elapsed_ns: u128,
    result: io::Result<String>,
    timing: overhead::Attempt,
}

struct Series {
    observations: Vec<Observation>,
    elapsed_ns: u128,
    stop: &'static str,
}

fn collect(
    options: &Options<'_>,
    mut alive: impl FnMut() -> io::Result<bool>,
    mut sample: impl FnMut() -> (io::Result<String>, Duration),
) -> io::Result<Series> {
    let origin = Instant::now();
    let mut previous = None;
    let mut observations = Vec::with_capacity(options.count as usize);
    let mut stop = "complete";
    for _ in 0..options.count {
        let mut wait = Duration::ZERO;
        if let Some(previous) = previous {
            let due: Instant = previous + options.interval;
            if due.duration_since(origin) >= SOFT_LIMIT {
                stop = "deadline";
                break;
            }
            let before_wait = Instant::now();
            if let Some(remaining) = due.checked_duration_since(before_wait) {
                thread::sleep(remaining);
                wait = before_wait.elapsed();
            }
        }
        let start = Instant::now();
        if start.duration_since(origin) >= SOFT_LIMIT {
            stop = "deadline";
            break;
        }
        if !alive()? {
            stop = "process-exited";
            break;
        }
        previous = Some(start);
        let (mut result, work) = sample();
        if !alive()? {
            stop = "process-exited";
            result = Err(io::Error::other("Renderer exited during observation"));
        }
        observations.push(Observation {
            elapsed_ns: origin.elapsed().as_nanos(),
            result,
            timing: overhead::Attempt { work, wait },
        });
        if stop == "process-exited" {
            break;
        }
    }
    Ok(Series {
        observations,
        elapsed_ns: origin.elapsed().as_nanos(),
        stop,
    })
}

fn publish(path: &Path, contents: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents.as_bytes())
}

fn write_series(options: &Options<'_>, identity: &str, series: Series) -> io::Result<()> {
    let resolved = series
        .observations
        .iter()
        .filter(|row| row.result.is_ok())
        .count();
    let attempted = series.observations.len();
    let failed = attempted - resolved;
    let scope = options
        .range
        .map(|range| {
            let misses = series
                .observations
                .iter()
                .filter(|row| {
                    row.result
                        .as_ref()
                        .err()
                        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
                })
                .count();
            format!(
                "rva_range_start={:x}\nrva_range_end_exclusive={:x}\nno_pc_matches={misses}\n",
                range.start, range.end
            )
        })
        .unwrap_or_default();
    let mut manifest = format!(
        "gatekit-sample-series-v1\n{identity}{scope}requested={}\ninterval_ms={}\nattempted={attempted}\nresolved={resolved}\nfailed={failed}\nelapsed_ns={}\nstop={}\nindex\tstatus\telapsed_ns\tdetail\n",
        options.count,
        options.interval.as_millis(),
        series.elapsed_ns,
        series.stop
    );
    use std::fmt::Write as _;
    for (index, row) in series.observations.into_iter().enumerate() {
        let index = index + 1;
        match row.result {
            Ok(report) => {
                let file = format!("sample-{index:03}.tsv");
                publish(&options.directory.join(&file), &report)?;
                writeln!(manifest, "{index}\tresolved\t{}\t{file}", row.elapsed_ns).unwrap();
            }
            Err(error) => {
                let message: String = error
                    .to_string()
                    .chars()
                    .map(|value| if value.is_control() { ' ' } else { value })
                    .collect();
                writeln!(manifest, "{index}\tfailed\t{}\t{message}", row.elapsed_ns).unwrap();
            }
        }
    }
    let staged = options.directory.join(".manifest.tmp");
    publish(&staged, &manifest)?;
    fs::rename(staged, options.directory.join("manifest.txt"))
}

pub(super) fn run(
    options: Options<'_>,
    target: &Target,
    (session, creation): (&str, u64),
    process: HANDLE,
    image: &MODULEINFO,
    tid: Option<u32>,
    mark: Option<&str>,
) -> io::Result<()> {
    fs::create_dir(options.directory)?;
    if let Some(mark) = mark {
        publish(&options.directory.join("mark.txt"), mark)?;
    }
    let mut identity = format!(
        "session={session}\nrenderer={}\nexecutable_sha256={}\npid={}\nprocess_creation_filetime={creation}\n",
        target.renderer(),
        target.image_sha256(),
        target.pid()
    );
    if let (Some(_), Some(tid)) = (options.range, tid) {
        identity.push_str(&format!("thread_filter={tid}\n"));
    }
    let alive = || match unsafe { WaitForSingleObject(process, 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        _ => Err(io::Error::last_os_error()),
    };
    let measure = || {
        gatekit_game::with_cli_observation_deadline(OBSERVATION_LIMIT, || {
            let mut ready = false;
            collect(&options, alive, || {
                let started = Instant::now();
                let sample = leaf_sample_in_range(
                    process,
                    target.pid(),
                    image.lpBaseOfDll as u64,
                    image.SizeOfImage,
                    tid,
                    options.range,
                );
                let work = started.elapsed();
                let record = sample
                    .and_then(|sample| format_sample(target, session, creation, sample, Vec::new()))
                    .and_then(|record| {
                        if !ready && alive()? {
                            let staged = options.directory.join("first-sample.tmp");
                            publish(&staged, &record)?;
                            fs::rename(staged, options.directory.join("first-sample.tsv"))?;
                            ready = true;
                        }
                        Ok(record)
                    });
                (record, work)
            })
        })
    };
    let series = if options.measure {
        if !alive()? {
            return Err(io::Error::other("Renderer exited before baseline"));
        }
        let window = options.interval * (options.count - 1) + Duration::from_millis(10);
        let (series, pair) = overhead::paired(process, window, measure)?;
        let valid = series.stop != "process-exited" && alive()?;
        let attempts: Vec<_> = series.observations.iter().map(|row| row.timing).collect();
        publish(
            &options.directory.join("overhead.txt"),
            &pair.report(&identity, window, &attempts, valid),
        )?;
        series
    } else {
        measure()?
    };
    write_series(&options, &identity, series)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn validates_half_open_hex_range() -> io::Result<()> {
        let range = RvaRange::parse("0x1e0", "32")?;
        assert!(!range.contains(0x1df));
        assert!(range.contains(0x1e0));
        assert!(range.contains(0x1ff));
        assert!(!range.contains(0x200));
        assert!(RvaRange::parse("ffffffff", "2").is_err());
        assert!(RvaRange::parse("10", "0").is_err());
        Ok(())
    }

    #[test]
    fn writes_success_failure_and_exit_once() -> io::Result<()> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let directory = parent.join(format!(
            "sample-series-fixture-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir(&directory)?;
        assert!(fs::create_dir(&directory).is_err());
        assert!(Options::new("101", "10", &directory, false).is_err());
        assert!(Options::new("10", "9", &directory, false).is_err());
        assert!(Options::new("3", "5000", &directory, false).is_err());
        let options = Options::new("5", "10", &directory, false)?
            .with_range(Some(RvaRange::parse("100", "32")?));
        let mut attempts = 0;
        let mut checks = 0;
        let series = collect(
            &options,
            || {
                checks += 1;
                Ok(checks < 6)
            },
            || {
                attempts += 1;
                (
                    if attempts == 2 {
                        Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            "fixture\tfailed\nreason",
                        ))
                    } else {
                        Ok("sample\n".into())
                    },
                    Duration::from_nanos(11),
                )
            },
        )?;
        assert_eq!(series.stop, "process-exited");
        assert_eq!(series.observations[0].timing.work, Duration::from_nanos(11));
        assert_eq!(series.observations[0].timing.wait, Duration::ZERO);
        write_series(&options, "session=fixture\n", series)?;
        let manifest = fs::read_to_string(directory.join("manifest.txt"))?;
        assert!(manifest.contains("attempted=3\nresolved=1\nfailed=2"));
        assert!(
            manifest
                .contains("rva_range_start=100\nrva_range_end_exclusive=120\nno_pc_matches=1\n")
        );
        assert!(manifest.contains("fixture failed reason"));
        assert!(directory.join("sample-001.tsv").exists());
        assert!(!directory.join("sample-002.tsv").exists());
        fs::remove_file(directory.join("sample-001.tsv"))?;
        fs::remove_file(directory.join("manifest.txt"))?;
        fs::remove_dir(directory)
    }
}
