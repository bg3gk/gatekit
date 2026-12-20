//! Rank repeatable changes between paired windows of one process.

use gatekit_qualification::trace_encoding::{Record, visit};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct Site {
    tid: u32,
    pc: u64,
    kind: u32,
    width: u32,
}

#[derive(Default)]
struct Window {
    first: Option<u64>,
    last: u64,
    records: u64,
    sites: HashMap<Site, u64>,
}

impl Window {
    fn capture(&mut self, tid: u32, record: Record) {
        let time = record.utc_us_since_1601;
        self.first = Some(self.first.map_or(time, |first| first.min(time)));
        self.last = self.last.max(time);
        self.records += 1;
        *self
            .sites
            .entry(Site {
                tid,
                pc: record.pc,
                kind: record.kind,
                width: record.width,
            })
            .or_default() += 1;
    }

    fn seconds(&self) -> io::Result<f64> {
        let span = self.first.map_or(0, |start| self.last - start);
        if span == 0 {
            return Err(io::Error::other(
                "An A/B window needs a measurable timestamp span",
            ));
        }
        Ok(span as f64 / 1_000_000.0)
    }

    fn read(root: &Path, window: u64) -> io::Result<Self> {
        let mut trace = Self::default();
        let mut threads = HashSet::new();
        let prefix = format!("window-{window}-thread-");
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some((tid, encoding)) = name
                .strip_prefix(&prefix)
                .and_then(|name| name.rsplit_once('.'))
            else {
                continue;
            };
            let packed = match encoding {
                "bin" => false,
                "gkt" => true,
                _ => continue,
            };
            let tid = tid.parse::<u32>().map_err(io::Error::other)?;
            if !threads.insert(tid) {
                return Err(io::Error::other(format!(
                    "Multiple trace files for window {window}, thread {tid}"
                )));
            }
            let path = entry.path();
            let input = BufReader::new(fs::File::open(&path)?);
            visit(input, packed, |record| trace.capture(tid, record)).map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
            })?;
        }
        if trace.records == 0 {
            return Err(io::Error::other(format!(
                "Window {window} contains no records"
            )));
        }
        Ok(trace)
    }
}

struct Module {
    first: u64,
    last: u64,
    name: String,
}

fn read_modules(root: &Path) -> io::Result<Vec<Module>> {
    let module_table = root.join("modules.txt");
    let (file, runtime_log) = match fs::File::open(module_table) {
        Ok(file) => (file, false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::File::open(root.join("tracer.log")) {
                Ok(file) => (file, true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    let mut modules = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        if runtime_log && !line.starts_with("gatekit_module ") {
            continue;
        }
        let line = line.strip_prefix("gatekit_module ").unwrap_or(&line);
        let mut fields = line.splitn(3, ' ');
        let missing = || io::Error::other("Incomplete module entry");
        let hex = |value: &str| {
            u64::from_str_radix(value.trim_start_matches("0x"), 16).map_err(io::Error::other)
        };
        let first = fields.next().ok_or_else(missing)?;
        let first = hex(first.trim_start_matches("start="))?;
        let extent = fields.next().ok_or_else(missing)?;
        let extent = hex(extent.trim_start_matches("end="))?;
        let last = if runtime_log {
            extent
        } else {
            first
                .checked_add(extent)
                .ok_or_else(|| io::Error::other("Module range overflow"))?
        };
        let name = fields
            .next()
            .ok_or_else(missing)?
            .trim_start_matches("name=")
            .to_owned();
        if first >= last || name.is_empty() {
            return Err(io::Error::other("Invalid module extent"));
        }
        modules.push(Module { first, last, name });
    }
    modules.sort_by_key(|module| module.first);
    Ok(modules)
}

struct Change {
    floor_rate: f64,
    control: u64,
    action: u64,
}

fn changes(control: Window, action: Window) -> io::Result<HashMap<Site, Change>> {
    let control_rate = control.seconds()?.recip();
    let action_rate = action.seconds()?.recip();
    let mut result = HashMap::with_capacity(action.sites.len().max(control.sites.len()));
    let mut action = action.sites;
    for (site, left) in control.sites {
        let right = action.remove(&site).unwrap_or_default();
        let floor_rate = right as f64 * action_rate - left as f64 * control_rate;
        if floor_rate != 0.0 {
            result.insert(
                site,
                Change {
                    floor_rate,
                    control: left,
                    action: right,
                },
            );
        }
    }
    result.extend(action.into_iter().map(|(site, count)| {
        (
            site,
            Change {
                floor_rate: count as f64 * action_rate,
                control: 0,
                action: count,
            },
        )
    }));
    Ok(result)
}

fn load_receipts(root: &Path) -> io::Result<(String, bool)> {
    match fs::read_to_string(root.join("tracer.log")) {
        Ok(log) => Ok((log, true)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::read_to_string(root.join("events.txt")) {
                Ok(log) => Ok((log, false)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((String::new(), false)),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

fn coverage(log: &str, dr: bool, window: u64) -> &'static str {
    let status = if dr {
        format!("gatekit_trace=stopped window={window} ")
    } else {
        format!("window={window} saved=")
    };
    let Some(stop) = log.lines().find(|line| line.starts_with(&status)) else {
        return "unverified";
    };
    let field = |key| {
        stop.split_ascii_whitespace()
            .find_map(|field| field.strip_prefix(key))
    };
    if matches!(field("capped="), Some("1" | "true")) {
        "capped"
    } else if dr && field("loss=") == Some("0") && field("capped=") == Some("0") {
        "recorded"
    } else if dr || field("coverage=") == Some("incomplete") {
        "incomplete"
    } else {
        "unverified"
    }
}

fn compare(
    root: &Path,
    pairs: &[(u64, u64)],
    allow_incomplete: bool,
    mut out: impl Write,
) -> io::Result<()> {
    let modules = read_modules(root)?;
    let (receipts, dr) = load_receipts(root)?;
    let mut stable = None::<HashMap<Site, Change>>;
    for &(left, right) in pairs {
        let left_coverage = coverage(&receipts, dr, left);
        let right_coverage = coverage(&receipts, dr, right);
        if !allow_incomplete && (left_coverage != "recorded" || right_coverage != "recorded") {
            return Err(io::Error::other(format!(
                "Pair {left}:{right} has coverage {left_coverage}/{right_coverage}; use verified windows or --allow-incomplete"
            )));
        }
        let control = Window::read(root, left)?;
        let action = Window::read(root, right)?;
        writeln!(
            out,
            "# pair={left}:{right} control_coverage={left_coverage} action_coverage={right_coverage} control_records={} action_records={} control_s={:.6} action_s={:.6}",
            control.records,
            action.records,
            control.seconds()?,
            action.seconds()?
        )?;
        let delta = changes(control, action)?;
        if let Some(stable) = &mut stable {
            stable.retain(|site, cumulative| {
                let Some(trial) = delta.get(site) else {
                    return false;
                };
                if cumulative.floor_rate.is_sign_positive() != trial.floor_rate.is_sign_positive() {
                    return false;
                }
                if trial.floor_rate.abs() < cumulative.floor_rate.abs() {
                    cumulative.floor_rate = trial.floor_rate;
                }
                cumulative.control += trial.control;
                cumulative.action += trial.action;
                true
            });
        } else {
            stable = Some(delta);
        }
    }
    let mut ranked: Vec<_> = stable.unwrap_or_default().into_iter().collect();
    ranked.sort_unstable_by(|(site_a, a), (site_b, b)| {
        b.floor_rate
            .abs()
            .total_cmp(&a.floor_rate.abs())
            .then(site_a.cmp(site_b))
    });
    writeln!(
        out,
        "tid\tpc\tmodule\trva\tkind\twidth\tcontrol_count\taction_count\tmin_signed_delta_per_s"
    )?;
    for (site, delta) in ranked {
        let module = modules.partition_point(|module| module.first <= site.pc);
        let module = module
            .checked_sub(1)
            .and_then(|index| modules.get(index))
            .filter(|module| site.pc < module.last);
        let (name, rva) = module.map_or(("-", String::from("-")), |module| {
            (
                module.name.as_str(),
                format!("{:x}", site.pc - module.first),
            )
        });
        writeln!(
            out,
            "{}\t{:x}\t{name}\t{rva}\t{}\t{}\t{}\t{}\t{:.3}",
            site.tid, site.pc, site.kind, site.width, delta.control, delta.action, delta.floor_rate
        )?;
    }
    out.flush()
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let usage = || {
        io::Error::other(
            "Expected TRACE_DIRECTORY [--allow-incomplete] CONTROL:ACTION [CONTROL:ACTION ...]",
        )
    };
    let root = args.next().ok_or_else(usage)?;
    let mut args = args.peekable();
    let allow_incomplete = args.next_if(|flag| flag == "--allow-incomplete").is_some();
    let pairs = args
        .map(|argument| {
            let (left, right) = argument
                .to_str()
                .and_then(|arg| arg.split_once(':'))
                .ok_or_else(usage)?;
            let left = left.parse::<u64>().map_err(io::Error::other)?;
            let right = right.parse::<u64>().map_err(io::Error::other)?;
            if left == right {
                return Err(io::Error::other("Use distinct control and action windows"));
            }
            Ok((left, right))
        })
        .collect::<io::Result<Vec<_>>>()?;
    if pairs.is_empty() {
        return Err(usage());
    }
    compare(
        Path::new(&root),
        &pairs,
        allow_incomplete,
        BufWriter::new(io::stdout().lock()),
    )
}
