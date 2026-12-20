//! A recorder can drive one capture without racing a second shell. Only
//! sampling and capture work overlap. Offline checks run after the window.
use super::*;
use gatekit_game::{
    capture::{self, Request, Selection, Session},
    player::hold_route,
    profiles::publish_private,
};
use std::{
    sync::mpsc::{self, SyncSender},
    time::Duration,
};

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Shot,
    Series,
    Gif,
}

#[derive(Default, clap::Args)]
#[group(id = "capture_workload")]
pub(super) struct Options {
    /// Issue one renderer request. GIF keeps its sampled PNGs for verification.
    #[arg(long, requires = "capture_dir")]
    capture: Option<Kind>,
    /// New directory for the requested media and any warm-up.
    #[arg(long, requires = "capture")]
    capture_dir: Option<PathBuf>,
    /// Fit inside these bounds. Defaults to 720p for GIF and native otherwise.
    #[arg(long, requires = "capture")]
    capture_size: Option<capture::Size>,
    /// Series or GIF duration. Defaults to 4000 or 5000 ms respectively.
    #[arg(long,requires="capture",value_parser=clap::value_parser!(u32).range(1..60000))]
    capture_ms: Option<u32>,
    /// Target sample rate for series (default 4) or GIF (default 10).
    #[arg(long,requires="capture",value_parser=clap::value_parser!(u32).range(1..=100))]
    capture_fps: Option<u32>,
    /// Publish one separate warm-up with the same settings before measuring.
    #[arg(long, requires = "capture")]
    capture_warmup: bool,
}

struct Work {
    kind: Kind,
    size: Option<capture::Size>,
    duration: Duration,
    interval: Duration,
    dir: PathBuf,
}

impl Work {
    fn new(options: &Options, window_ms: u32) -> Result<Self> {
        let kind = options.capture.ok_or("Missing capture kind")?;
        let (duration, rate, size) = match kind {
            Kind::Shot => {
                if options.capture_ms.is_some() || options.capture_fps.is_some() {
                    return Err("A single shot has no duration or frame rate".into());
                }
                (0, 1, options.capture_size)
            }
            Kind::Series => (
                options.capture_ms.unwrap_or(4000),
                options.capture_fps.unwrap_or(4),
                options.capture_size,
            ),
            Kind::Gif => (
                options.capture_ms.unwrap_or(5000),
                options.capture_fps.unwrap_or(10),
                options.capture_size.or(Some("720p".parse()?)),
            ),
        };
        if duration >= window_ms
            || !(1..=100).contains(&rate)
            || u64::from(duration) * u64::from(rate) > 1_000_000
        {
            return Err("Capture needs a longer measurement window than its schedule and at most 1000 samples".into());
        }
        let dir = std::path::absolute(
            options
                .capture_dir
                .as_ref()
                .ok_or("Missing new capture directory")?,
        )?;
        Ok(Self {
            kind,
            size,
            duration: Duration::from_millis(duration.into()),
            interval: Duration::from_nanos(1_000_000_000u64.div_ceil(rate.into())),
            dir,
        })
    }

    fn request(&self, name: &str) -> Request {
        let mut opts = capture::Options {
            size: self.size,
            format: Some(capture::Format::Png),
            ..Default::default()
        };
        if self.kind == Kind::Shot {
            opts.output = Some(self.dir.join(format!("{name}.png")));
            Request::Shot(opts)
        } else {
            opts.output = Some(self.dir.join(name));
            Request::Series(capture::Series {
                options: opts,
                interval: self.interval,
                duration: Some(self.duration),
                count: None,
                gif: self.kind == Kind::Gif,
            })
        }
    }

    fn publish(session: &Session, request: Request) -> io::Result<Observation> {
        let begin = counter_time()?;
        let ticket = session.submit(
            request,
            Selection {
                presented: true,
                ..Default::default()
            },
        )?;
        let receipt = ticket.wait()?;
        Ok(Observation {
            begin,
            end: counter_time()?,
            receipt,
        })
    }

    fn verify(&self, name: &str, done: Observation) -> Result<(Value, Value)> {
        let path = if self.kind == Kind::Shot {
            let path = self.dir.join(format!("{name}.json"));
            publish_private(
                &path,
                None,
                &serde_json::to_vec_pretty(&done.receipt)?,
                false,
                || Ok(()),
            )?;
            path
        } else {
            self.dir.join(name).join("manifest.json")
        };
        let capture = replay::overhead::inspect(&path, None, false, false, None)?;
        let source = audit::number(&capture, "first_source_qpc_100ns")?;
        if source < done.begin as u64
            || source > done.end as u64
            || ["session", "pid", "renderer"]
                .iter()
                .any(|&field| done.receipt[field] != capture[field])
            || capture["size"] != json!([done.receipt["width"], done.receipt["height"]])
            || capture["kind"] != json!(self.kind)
            || capture["complete"] != true
            || self.kind != Kind::Shot
                && (done.receipt["complete"] != true
                    || done.receipt["count"] != capture["sampled"]
                    || done.receipt["frame_bytes"] != capture["frame_bytes"]
                    || done.receipt["missed_intervals"] != capture["missed"]
                    || capture["interval_ns"] != self.interval.as_nanos() as u64
                    || capture["duration_ns"] != self.duration.as_nanos() as u64)
        {
            return Err("Capture completion does not match the requested work".into());
        }
        Ok((
            json!({"sha256":capture["sha256"],"file":path.strip_prefix(&self.dir)?,
            "begin_qpc_100ns":done.begin,"published_observed_qpc_100ns":done.end,
            "observed_total_us":(done.end-done.begin)/10}),
            capture,
        ))
    }
}
struct Observation {
    begin: i64,
    end: i64,
    receipt: Value,
}

// The receiver goes away on a failed send. Dropping the sender on early
// failure releases an unarmed worker. Always join any accepted output job.
fn joined<T: Send>(
    sample: impl FnOnce(Option<SyncSender<()>>) -> Result<Value>,
    job: impl FnOnce() -> io::Result<T> + Send,
) -> Result<(Value, T)> {
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("measurement-request".into())
            .spawn_scoped(scope, move || {
                rx.recv()
                    .map_err(|_| io::Error::other("Measurement cancelled before capture"))?;
                job()
            })?;
        let result = sample(Some(tx));
        let done = worker.join().map_err(|_| "Capture worker failed")?;
        Ok((result?, done?))
    })
}

pub(super) fn observe(
    opts: &super::Options,
    sample: impl FnOnce(Option<SyncSender<()>>) -> Result<Value>,
) -> Result<Value> {
    if opts.capture.capture.is_none() {
        return sample(None);
    }
    let work = Work::new(&opts.capture, opts.duration_ms)?;
    let _route = hold_route(work.dir.parent().ok_or("Expected an output parent")?)?;
    let session = Session::open(&opts.workspace, &opts.session, opts.pid)?;
    fs::create_dir(&work.dir)?;
    let _held = hold_route(&work.dir)?;
    let warm = opts
        .capture
        .capture_warmup
        .then(|| Work::publish(&session, work.request("warmup")))
        .transpose()?;
    let request = work.request("sample");
    let (mut report, done) = joined(sample, || Work::publish(&session, request))?;
    let (observed, sample) = work.verify("sample", done)?;
    let warm = warm
        .map(|warm| -> Result<Value> {
            let (meta, prior) = work.verify("warmup", warm)?;
            for field in [
                "session",
                "pid",
                "process_creation_filetime",
                "image_sha256",
                "renderer",
                "generation",
                "source_size",
                "size",
                "format",
                "space",
                "color",
            ] {
                if prior[field] != sample[field] {
                    return Err(format!("Warm-up changed {field}").into());
                }
            }
            Ok(meta)
        })
        .transpose()?;
    if sample["pid"] != opts.pid || sample["session"] != opts.session {
        return Err("Wrong launch for measured capture".into());
    }
    report["activity"] = json!({"kind":sample["kind"],"source_size":sample["source_size"],"size":sample["size"],
        "interval_ns":sample["interval_ns"],"duration_ns":sample["duration_ns"],"warmup":warm,"sample":observed});
    if !covered(&report)? {
        report["complete"] = json!(false);
    }
    Ok(report)
}

pub(super) fn covered(report: &Value) -> Result<bool> {
    let Some(activity) = report.get("activity") else {
        return Ok(true);
    };
    let start = audit::number(report, "first_qpc_100ns")?;
    let finish = audit::number(report, "scheduled_end_qpc_100ns")?;
    let shot = activity["kind"] == "shot";
    if !matches!(activity["kind"].as_str(), Some("shot" | "series" | "gif"))
        || ["source_size", "size"].iter().any(|&key| {
            activity[key].as_array().is_none_or(|sizes| {
                sizes.len() != 2 || sizes.iter().any(|v| v.as_u64().is_none_or(|n| n == 0))
            })
        })
        || ["duration_ns", "interval_ns"].iter().any(|&key| {
            if shot {
                !activity[key].is_null()
            } else {
                activity[key].as_u64().is_none_or(|v| v == 0)
            }
        })
        || activity["sample"]["sha256"] == activity["warmup"]["sha256"]
    {
        return Err("Invalid capture workload or reused warm-up".into());
    }
    let mut within = true;
    for (name, row) in [
        ("sample", &activity["sample"]),
        ("warmup", &activity["warmup"]),
    ] {
        if name == "warmup" && row.is_null() {
            continue;
        }
        let begin = audit::number(row, "begin_qpc_100ns")?;
        let observed = audit::number(row, "published_observed_qpc_100ns")?;
        if begin == 0
            || observed <= begin
            || (observed - begin) / 10 != audit::number(row, "observed_total_us")?
            || !row["sha256"]
                .as_str()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("Invalid capture request clock or receipt digest".into());
        }
        within &= if name == "warmup" {
            observed <= start
        } else {
            begin >= start && observed <= finish
        };
    }
    Ok(within)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_options_require_an_explicit_request_and_destination() {
        let parse = |args: &[&str]| {
            crate::Options::try_parse_from(
                ["lab", "performance", "workspace", "gatekit-run-1", "500"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        assert!(parse(&[]).is_ok());
        assert!(parse(&["--capture-warmup"]).is_err());
        assert!(parse(&["--capture", "shot"]).is_err());
        assert!(parse(&["--capture-dir", "path"]).is_err());
        assert!(
            parse(&[
                "--frames",
                "--capture",
                "gif",
                "--capture-dir",
                "path",
                "--capture-size",
                "1280x720",
                "--capture-fps",
                "10",
                "--capture-ms",
                "5000",
                "--duration-ms",
                "9000"
            ])
            .is_ok()
        );
    }
    #[test]
    fn worker_only_runs_after_arming_and_errors_survive_join() -> Result<()> {
        let mut invoked = 0;
        let result = joined(
            |_| Err("Early cancellation".into()),
            || {
                invoked += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(invoked, 0);
        let result = joined(
            |tx| {
                tx.unwrap().send(())?;
                Err("Late cancellation".into())
            },
            || {
                invoked += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(invoked, 1);
        let sample = |tx: Option<SyncSender<()>>| -> Result<Value> {
            tx.unwrap().send(())?;
            Ok(json!(true))
        };
        assert!(joined(sample, || Err::<(), _>(io::Error::other("write failed"))).is_err());
        assert_eq!(joined(sample, || Ok(17))?.1, 17);
        Ok(())
    }

    #[test]
    fn warmup_and_sample_must_have_separate_time_bases() -> Result<()> {
        let mut r = json!({"first_qpc_100ns":1100,"scheduled_end_qpc_100ns":3000,
            "activity":{"kind":"shot","size":[1920,1080],"source_size":[1920,1080],
            "sample":{"sha256":"01".repeat(32),"begin_qpc_100ns":1100,"published_observed_qpc_100ns":3000,"observed_total_us":190},
            "warmup":{"sha256":"02".repeat(32),"begin_qpc_100ns":100,"published_observed_qpc_100ns":1100,"observed_total_us":100}}});
        assert!(covered(&r)?);
        r["scheduled_end_qpc_100ns"] = json!(2999);
        assert!(!covered(&r)?);
        r["scheduled_end_qpc_100ns"] = json!(3000);
        r["first_qpc_100ns"] = json!(1099);
        assert!(!covered(&r)?);
        r["activity"]["sample"]["sha256"] = json!("02".repeat(32));
        assert!(covered(&r).is_err());
        Ok(())
    }
    #[test]
    fn exact_sample_rates_and_unique_output_paths() -> Result<()> {
        let mut options = Options {
            capture: Some(Kind::Gif),
            capture_dir: Some("recording".into()),
            ..Default::default()
        };
        assert!(Work::new(&options, 5000).is_err());
        let gif = Work::new(&options, 9000)?;
        assert_eq!(gif.interval, Duration::from_millis(100));
        assert_eq!(gif.size, Some("720p".parse()?));
        let Request::Series(request) = gif.request("sample") else {
            panic!()
        };
        assert!(request.gif && request.count.is_none());
        assert_eq!(request.duration, Some(Duration::from_secs(5)));
        options.capture = Some(Kind::Series);
        let series = Work::new(&options, 5000)?;
        assert_eq!(series.interval, Duration::from_millis(250));
        assert_eq!(series.duration, Duration::from_secs(4));
        assert_eq!(series.size, None);
        options.capture_fps = Some(3);
        let custom = Work::new(&options, 5000)?;
        assert_eq!(
            custom
                .duration
                .as_nanos()
                .div_ceil(custom.interval.as_nanos()),
            12
        );
        options.capture = Some(Kind::Shot);
        assert!(Work::new(&options, 5000).is_err());
        options.capture_fps = None;
        options.capture_size = Some("3840x2160".parse()?);
        let shot = Work::new(&options, 5000)?;
        let Request::Shot(warm) = shot.request("warmup") else {
            panic!()
        };
        let Request::Shot(sample) = shot.request("sample") else {
            panic!()
        };
        assert_ne!(warm.output, sample.output);
        assert_eq!(warm.size, sample.size);
        assert_eq!(sample.format, Some(capture::Format::Png));
        Ok(())
    }
}
