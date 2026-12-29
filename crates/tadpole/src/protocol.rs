use crate::{Result, analysis::*, error, memory::Process};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};
#[derive(Default)]
pub struct Session {
    process: Option<Process>,
    snapshots: BTreeMap<String, Snapshot>,
    knowledge: Knowledge,
    writable: bool,
    freezes: BTreeMap<u64, crate::freeze::Freeze>,
    next_freeze: u64,
    layouts: crate::layouts::Catalogue,
    symbol_hashes: BTreeMap<String, (u64, Option<std::time::SystemTime>, String)>,
    candlekeep_store: Option<gatekit_candlekeep::Store>,
    replacements: BTreeMap<u64, crate::replacement::Replacement>,
    next_replacement: u64,
    jobs: BTreeMap<u64, crate::jobs::Job>,
    next_job: u64,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSession {
    knowledge: Knowledge,
    snapshots: BTreeMap<String, Snapshot>,
    layouts: crate::layouts::Catalogue,
}
#[derive(serde::Serialize)]
struct SavedSessionRef<'a> {
    knowledge: &'a Knowledge,
    snapshots: &'a BTreeMap<String, Snapshot>,
    layouts: &'a crate::layouts::Catalogue,
}
fn u(v: &Value, k: &str) -> Result<u64> {
    v[k].as_u64()
        .or_else(|| {
            v[k].as_str()
                .and_then(|s| if let Some(hex)=s.strip_prefix("0x").or_else(||s.strip_prefix("0X")){u64::from_str_radix(hex,16).ok()}else{s.parse::<u64>().ok()})
        })
        .ok_or_else(|| {
            error(format!(
                "missing/invalid {k}; use unsigned integer, decimal string, or 0x-prefixed hex string"
            ))
        })
}
fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .ok_or_else(|| error(format!("missing string {k}")))
}
fn optional_u(v: &Value, k: &str, default: u64) -> Result<u64> {
    if v.get(k).is_none_or(Value::is_null) {
        Ok(default)
    } else {
        u(v, k)
    }
}
fn b(v: &Value, k: &str, default: bool) -> Result<bool> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(error(format!("{k} must be a boolean"))),
    }
}
fn optional_s<'a>(v: &'a Value, k: &str, default: &'a str) -> Result<&'a str> {
    if v.get(k).is_none_or(Value::is_null) {
        Ok(default)
    } else {
        s(v, k)
    }
}
fn size(v: &Value) -> Result<usize> {
    usize::try_from(u(v, "size")?).map_err(Into::into)
}
fn debug_options(v: &Value, operation: &str) -> Result<crate::debugger::DebugOptions> {
    let trace = operation == "trace" || operation == "watch_trace";
    let execute = operation == "breakpoint";
    Ok(crate::debugger::DebugOptions {
        address: u(v, "address")?,
        size: if execute || operation == "trace" {
            1
        } else {
            u(v, "size")?
        },
        read_write: b(v, "read_write", false)?,
        duration_ms: u(v, "duration_ms")?,
        max_hits: u(v, if trace { "max_steps" } else { "max_hits" })?.try_into()?,
        trace,
        execute,
        stack_frames: optional_u(v, "stack_frames", 0)?.try_into()?,
        memory_probes: if v.get("memory_probes").is_none_or(Value::is_null) {
            vec![]
        } else {
            serde_json::from_value(v["memory_probes"].clone())?
        },
    })
}
fn debug_plan(v: &Value, operation: &str) -> Result<crate::debugger::CapturePlan> {
    let watch_points = match v.get("also").filter(|argument| !argument.is_null()) {
        None => vec![],
        Some(also) => {
            let points = also
                .as_array()
                .ok_or_else(|| error("also must be an array"))?;
            if points.len() > 3
                || (!points.is_empty() && !matches!(operation, "watch" | "breakpoint"))
            {
                return Err(error(
                    "also accepts up to three extra addresses for data watches or execution breakpoints",
                ));
            }
            points
                .iter()
                .map(|point| {
                    Ok(crate::debugger::WatchPoint {
                        address: u(point, "address")?,
                        size: if operation == "breakpoint" {
                            optional_u(point, "size", 1)?
                        } else {
                            u(point, "size")?
                        },
                        read_write: b(point, "read_write", false)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?
        }
    };
    Ok(crate::debugger::CapturePlan {
        options: debug_options(v, operation)?,
        control: crate::debugger::TraceControl {
            data_trigger: operation == "watch_trace",
            until_return: b(v, "until_return", false)?,
            stop_at: if v.get("stop_at").is_none_or(Value::is_null) {
                None
            } else {
                Some(u(v, "stop_at")?)
            },
            condition: if v.get("when").is_none_or(Value::is_null) {
                None
            } else {
                Some(serde_json::from_value(v["when"].clone())?)
            },
            watch_points,
        },
    })
}
impl Session {
    pub(crate) fn catalog(&self) -> Option<&gatekit_candlekeep::Store> {
        self.candlekeep_store.as_ref()
    }

    pub(crate) fn decompile(&self, mut v: Value, save: Option<(&Path, u64)>) -> Result<Value> {
        if v["java"].is_null() || v["installation"].is_null() {
            let (java, ghidra) = crate::decompiler::packaged_tools()?;
            if v["java"].is_null() {
                v["java"] = json!(java);
            }
            if v["installation"].is_null() {
                v["installation"] = json!(ghidra);
            }
        }
        let request = serde_json::from_value(v)?;
        crate::decompiler::run(&request, self.catalog(), save)
    }

    /// Use an existing catalog, including a portable snapshot restored in memory.
    pub fn with_candlekeep(store: gatekit_candlekeep::Store) -> Self {
        Self {
            candlekeep_store: Some(store),
            ..Self::default()
        }
    }

    fn p(&self) -> Result<&Process> {
        self.process.as_ref().ok_or_else(|| error("attach first"))
    }
    fn resolver(&mut self) -> Result<crate::symbols::Resolver> {
        let process = self.process.as_ref().ok_or_else(|| error("attach first"))?;
        crate::symbols::Resolver::new(process, &self.knowledge, &mut self.symbol_hashes)
    }
    fn symbol_at(&mut self, address: u64, nearest: bool) -> Result<Option<Value>> {
        self.resolver()?.resolve(address, nearest)
    }
    fn decorate(&mut self, instructions: Vec<Instruction>) -> Result<Value> {
        if self.knowledge.symbols.is_empty() && self.candlekeep_store.is_none() {
            return Ok(serde_json::to_value(instructions)?);
        }
        const FIELDS: [(&str, &str, &str); 3] = [
            ("address", "label", "candlekeep_labels"),
            ("target", "target_label", "target_candlekeep_labels"),
            (
                "memory_reference",
                "memory_label",
                "memory_candlekeep_labels",
            ),
        ];
        let resolver = if self.knowledge.symbols.is_empty() {
            None
        } else {
            Some(self.resolver()?)
        };
        let candlekeep = self.candlekeep_store.as_ref().map(|store| {
            let addresses = instructions.iter().flat_map(|instruction| {
                [
                    Some(instruction.address),
                    instruction.target,
                    instruction.memory_reference,
                ]
                .into_iter()
                .flatten()
            });
            let process = self.process.as_ref().ok_or_else(|| error("attach first"))?;
            crate::candlekeep::lookup_live(store, process, addresses, &mut self.symbol_hashes)
        });
        let mut value = serde_json::to_value(instructions)?;
        let instructions = value.as_array_mut().unwrap();
        if let Some(Err(e)) = &candlekeep
            && let Some(first) = instructions.first_mut()
        {
            first["candlekeep_error"] = json!(e.to_string());
        }
        let candlekeep = candlekeep.as_ref().and_then(|result| result.as_ref().ok());
        for instruction in instructions {
            for (field, label, candlekeep_label) in FIELDS {
                if let Some(address) = instruction[field].as_u64() {
                    if let Some(resolver) = &resolver {
                        match resolver.resolve(address, false) {
                            Ok(Some(name)) => instruction[label] = name,
                            Err(e) => instruction[format!("{label}_error")] = json!(e.to_string()),
                            _ => {}
                        }
                    }
                    if let Some(symbols) = candlekeep.and_then(|names| names.get(&address)) {
                        instruction[candlekeep_label] = json!(symbols);
                    }
                }
            }
        }
        Ok(value)
    }
    fn candlekeep_lookup(&mut self, v: &Value) -> Result<Value> {
        let override_store = v
            .get("path")
            .filter(|path| !path.is_null())
            .map(|_| -> Result<_> {
                gatekit_candlekeep::Store::open_read_only(Path::new(s(v, "path")?))
            })
            .transpose()?;
        let store = override_store
            .as_ref()
            .or(self.candlekeep_store.as_ref())
            .ok_or_else(|| error("provide path or configure the session with candlekeep_open"))?;
        if v.get("address").is_some() {
            if v.get("image_sha256").is_some() || v.get("rva").is_some() {
                return Err(error("choose address or image_sha256 and rva"));
            }
            let process = self.process.as_ref().ok_or_else(|| error("attach first"))?;
            let observation =
                crate::candlekeep::observe(process, u(v, "address")?, &mut self.symbol_hashes)?;
            let symbols = store.at(&observation.location)?;
            Ok(json!({"observation":observation,"symbols":symbols}))
        } else {
            let location = gatekit_candlekeep::Location {
                image_sha256: s(v, "image_sha256")?.to_owned(),
                rva: u(v, "rva")?.try_into()?,
            };
            let symbols = store.at(&location)?;
            Ok(json!({"location":location,"symbols":symbols}))
        }
    }
    pub fn execute(&mut self, v: Value) -> Result<Value> {
        let lossless = b(&v, "lossless", false)?;
        let mut result = self.execute_inner(v)?;
        if lossless {
            crate::numbers::lossless_wire(&mut result);
        }
        Ok(result)
    }
    fn execute_inner(&mut self, v: Value) -> Result<Value> {
        match s(&v, "op")? {
            "watch_start" | "breakpoint_start" | "trace_start" | "watch_trace_start" => {
                if self.jobs.values().any(|job| !job.done()) {
                    return Err(error(
                        "a native debugger job is already active; cancel or await it first",
                    ));
                }
                if self.jobs.len() >= 32 {
                    return Err(error(
                        "32 retained jobs; use job_forget on completed results",
                    ));
                }
                let pid = self.p()?.pid;
                let lifetime = self.p()?.creation_filetime;
                let process = Process::open(pid, false)?;
                if process.creation_filetime != lifetime {
                    return Err(error("process lifetime changed"));
                }
                let operation = s(&v, "op")?.strip_suffix("_start").unwrap();
                let plan = debug_plan(&v, operation)?;
                let ready_path = v
                    .get("ready_path")
                    .filter(|x| !x.is_null())
                    .map(|_| s(&v, "ready_path").map(std::path::PathBuf::from))
                    .transpose()?;
                let output = v
                    .get("output")
                    .filter(|x| !x.is_null())
                    .map(|_| s(&v, "output").map(std::path::PathBuf::from))
                    .transpose()?;
                let job = crate::jobs::Job::start(process, plan, ready_path, output)?;
                self.next_job = self
                    .next_job
                    .checked_add(1)
                    .ok_or_else(|| error("job ID exhausted"))?;
                let id = self.next_job;
                self.jobs.insert(id, job);
                Ok(json!({"job_id":id,"status":self.jobs[&id].status()}))
            }
            "jobs" => Ok(json!(
                self.jobs
                    .iter()
                    .map(|(id, job)| json!({"job_id":id,"status":job.status()}))
                    .collect::<Vec<_>>()
            )),
            "job_status" => Ok(self
                .jobs
                .get(&u(&v, "job_id")?)
                .ok_or_else(|| error("unknown job"))?
                .status()),
            "job_result" => self
                .jobs
                .get(&u(&v, "job_id")?)
                .ok_or_else(|| error("unknown job"))?
                .result(),
            "job_cancel" => {
                let id = u(&v, "job_id")?;
                let wait = b(&v, "wait", false)?;
                let job = self.jobs.get_mut(&id).ok_or_else(|| error("unknown job"))?;
                job.cancel(wait);
                Ok(job.status())
            }
            "job_forget" => {
                let id = u(&v, "job_id")?;
                if !self
                    .jobs
                    .get(&id)
                    .ok_or_else(|| error("unknown job"))?
                    .done()
                {
                    return Err(error("job still running; cancel or await it first"));
                }
                self.jobs.remove(&id);
                Ok(json!({"forgotten":true}))
            }
            "resolve_export" => Ok(json!(crate::exports::resolve(
                self.p()?,
                s(&v, "module")?,
                s(&v, "name")?
            )?)),
            "symbolize" => {
                if b(&v, "refresh", false)? {
                    self.symbol_hashes.clear();
                }
                Ok(json!(
                    self.symbol_at(u(&v, "address")?, b(&v, "nearest", false)?)?
                ))
            }
            "assemble" => {
                let mut request = v.clone();
                if request.get("executable").is_none() || request["executable"] == "bundled" {
                    request["executable"] = json!(crate::assembler::packaged_nasm()?);
                }
                request["address"] = json!(u(&v, "address")?);
                Ok(json!(crate::assembler::assemble(&serde_json::from_value(
                    request
                )?)?))
            }
            "layout_define" => {
                let layouts: crate::layouts::Catalogue =
                    serde_json::from_value(v["layouts"].clone())?;
                crate::layouts::validate(&layouts)?;
                self.layouts = layouts;
                Ok(json!({"layouts":self.layouts.len()}))
            }
            "layouts" => Ok(json!(self.layouts)),
            "layout_read" => Ok(json!(crate::layouts::read(
                self.p()?,
                &self.layouts,
                s(&v, "name")?,
                u(&v, "address")?,
                optional_u(&v, "max_depth", 4)?.try_into()?,
                optional_u(&v, "max_bytes", 1048576)?.try_into()?
            )?)),
            "layout_decode" => {
                let hashes: BTreeMap<String, String> = if v.get("module_hashes").is_some() {
                    serde_json::from_value(v["module_hashes"].clone())?
                } else {
                    BTreeMap::new()
                };
                Ok(json!(crate::layouts::decode(
                    &self.layouts,
                    s(&v, "name")?,
                    u(&v, "address")?,
                    &unhex(s(&v, "bytes")?)?,
                    &hashes,
                    optional_u(&v, "max_depth", 4)?.try_into()?,
                    optional_u(&v, "max_bytes", 1048576)?.try_into()?
                )?))
            }
            "scan_begin" => Ok(json!(crate::scans::begin(
                self.p()?,
                std::path::Path::new(s(&v, "directory")?),
                u(&v, "address")?,
                size(&v)?,
                crate::scalar::Kind::parse(s(&v, "type")?)?,
                optional_u(&v, "alignment", 1)?.try_into()?,
                v.get("value")
                    .filter(|x| !x.is_null())
                    .map(|_| s(&v, "value"))
                    .transpose()?
            )?)),
            "scan_from_capture" => Ok(json!(crate::scans::from_capture(
                std::path::Path::new(s(&v, "source")?),
                std::path::Path::new(s(&v, "directory")?),
                crate::scalar::Kind::parse(s(&v, "type")?)?,
                optional_u(&v, "alignment", 1)?.try_into()?,
                v.get("value")
                    .filter(|x| !x.is_null())
                    .map(|_| s(&v, "value"))
                    .transpose()?
            )?)),
            "scan_refine" => Ok(json!(crate::scans::refine(
                self.p()?,
                std::path::Path::new(s(&v, "source")?),
                std::path::Path::new(s(&v, "directory")?),
                s(&v, "mode")?,
                v.get("value")
                    .filter(|x| !x.is_null())
                    .map(|_| s(&v, "value"))
                    .transpose()?
            )?)),
            "scan_results" => crate::scans::results(
                std::path::Path::new(s(&v, "source")?),
                optional_u(&v, "offset", 0)?,
                optional_u(&v, "limit", 100)?.try_into()?,
            ),
            "help" => crate::api::help(&v),
            "doctor" => Ok(crate::api::doctor(
                self.process.as_ref(),
                self.candlekeep_store.is_some(),
            )),
            "evidence_manifest" => {
                let files: Vec<String> = serde_json::from_value(v["files"].clone())?;
                let manifest = crate::evidence::manifest(
                    std::path::Path::new(s(&v, "root")?),
                    &files,
                    u(&v, "max_bytes")?,
                )?;
                if let Some(path) = v.get("output").filter(|p| !p.is_null()) {
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(
                            path.as_str()
                                .ok_or_else(|| error("output must be string"))?,
                        )?;
                    serde_json::to_writer_pretty(&mut file, &manifest)?;
                    file.sync_all()?;
                }
                Ok(json!(manifest))
            }
            "evidence_verify" => {
                let file = std::fs::File::open(s(&v, "manifest")?)?;
                if file.metadata()?.len() > 64 * 1024 * 1024 {
                    return Err(error("evidence manifest exceeds 64MiB"));
                }
                let manifest: crate::evidence::Manifest =
                    serde_json::from_reader(std::io::BufReader::new(file))?;
                crate::evidence::verify(
                    std::path::Path::new(s(&v, "root")?),
                    &manifest,
                    u(&v, "max_bytes")?,
                )
            }
            "signature" => Ok(json!(crate::signatures::generate(
                &unhex(s(&v, "bytes")?)?,
                optional_u(&v, "address", 0)?,
                b(&v, "relative", true)?,
                b(&v, "displacements", false)?,
                b(&v, "immediates", false)?
            )?)),
            "relocate" => Ok(json!(crate::codegen::relocate(
                &unhex(s(&v, "bytes")?)?,
                u(&v, "original")?,
                u(&v, "destination")?
            )?)),
            "encode_branch" => Ok(json!(crate::codegen::branch(
                u(&v, "from")?,
                u(&v, "to")?,
                b(&v, "call", false)?
            )?)),
            "disasm_bytes" => {
                let bytes = unhex(s(&v, "bytes")?)?;
                Ok(json!(disassemble_syntax(
                    &bytes,
                    u(&v, "address")?,
                    optional_s(&v, "syntax", "intel")?
                )?))
            }
            "encode" => {
                let bytes = crate::scalar::encode(s(&v, "type")?, s(&v, "value")?)?;
                Ok(json!({"hex":hex(&bytes),"bytes":bytes}))
            }
            "candlekeep_open" => {
                let path = Path::new(s(&v, "path")?).canonicalize()?;
                self.candlekeep_store = Some(gatekit_candlekeep::Store::open_read_only(&path)?);
                Ok(json!({"path":path}))
            }
            "candlekeep_close" => {
                self.candlekeep_store = None;
                Ok(json!({"closed":true}))
            }
            "candlekeep_at" => self.candlekeep_lookup(&v),
            "candlekeep_observe" => {
                let process = self.process.as_ref().ok_or_else(|| error("attach first"))?;
                if b(&v, "refresh", false)? {
                    self.symbol_hashes.clear();
                }
                let mut observation = crate::candlekeep::observe(
                    process,
                    u(&v, "address")?,
                    &mut self.symbol_hashes,
                )?;
                if v.get("artifact").is_some_and(|path| !path.is_null()) {
                    observation.artifact =
                        Some(crate::evidence::describe(Path::new(s(&v, "artifact")?))?);
                }
                Ok(json!(observation))
            }
            "mark" => Ok(
                json!({"label":s(&v,"label")?,"unix_ns":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos().to_string(),"pid":self.process.as_ref().map(|p|p.pid),"creation_filetime":self.process.as_ref().map(|p|p.creation_filetime)}),
            ),
            "processes" => Ok(serde_json::to_value(crate::memory::processes()?)?),
            "attach" => {
                let pid = u(&v, "pid")?.try_into()?;
                let writable = b(&v, "write", false)?;
                let process = Process::open(pid, writable)?;
                for job in self.jobs.values_mut() {
                    job.cancel(true);
                }
                self.freezes.clear();
                self.symbol_hashes.clear();
                self.process = Some(process);
                self.writable = writable;
                self.snapshots.clear();
                Ok(json!({"pid":pid}))
            }
            "detach" => {
                for job in self.jobs.values_mut() {
                    job.cancel(true);
                }
                self.freezes.clear();
                self.process = None;
                self.writable = false;
                Ok(json!({"detached":true}))
            }
            "threads" => Ok(json!(crate::memory::threads(self.p()?.pid)?)),
            "stack" => Ok(json!(crate::stacks::capture(
                self.p()?,
                u(&v, "tid")?.try_into()?,
                optional_u(&v, "max_frames", 64)?.try_into()?
            )?)),
            "context" => {
                let tid: u32 = u(&v, "tid")?.try_into()?;
                if !crate::memory::threads(self.p()?.pid)?.contains(&tid) {
                    return Err(error("thread does not belong to attached process"));
                }
                Ok(json!(crate::debugger::registers_for_process(
                    self.p()?.pid,
                    tid,
                    None
                )?))
            }
            "registers" => {
                let tid: u32 = u(&v, "tid")?.try_into()?;
                if !crate::memory::threads(self.p()?.pid)?.contains(&tid) {
                    return Err(error("thread does not belong to attached process"));
                }
                let patch = if v.get("register").is_some_and(|v| !v.is_null()) {
                    {
                        if !self.writable {
                            return Err(error("register edit requires attach write:true"));
                        }
                        Some((s(&v, "register")?, u(&v, "expected")?, u(&v, "value")?))
                    }
                } else {
                    None
                };
                Ok(json!(
                    crate::debugger::registers_for_process(self.p()?.pid, tid, patch)?.integer
                ))
            }
            #[cfg(not(feature = "dbi"))]
            "dbi_trace" => Err(error(
                "DBI feature is absent; build with --features dbi and static CRT as documented in README",
            )),
            #[cfg(feature = "dbi")]
            "dbi_trace" => {
                let request: crate::dbi::DbiRequest = serde_json::from_value(v.clone())?;
                Ok(json!(crate::dbi::trace(self.p()?.pid, &request)?))
            }
            "watch" | "breakpoint" | "trace" | "watch_trace" => {
                if self.jobs.values().any(|job| !job.done()) {
                    return Err(error(
                        "a native debugger job is active; cancel or await it first",
                    ));
                }
                let plan = debug_plan(&v, s(&v, "op")?)?;
                let pid = self.p()?.pid;
                let address = u(&v, "address")?;
                let size = plan.options.size;
                let also = plan.control.watch_points.clone();
                let ready_path = if v.get("ready_path").is_none_or(Value::is_null) {
                    None
                } else {
                    Some(s(&v, "ready_path")?.to_owned())
                };
                Ok(json!(crate::debugger::capture_plan(
                    pid,
                    plan,
                    move || {
                        if let Some(path) = ready_path {
                            use std::io::Write;
                            let mut f = std::fs::OpenOptions::new()
                                .create_new(true)
                                .write(true)
                                .open(path)?;
                            writeln!(
                                f,
                                "{}",
                                json!({"ready":true,"pid":pid,"address":address,"size":size,"also":also})
                            )?;
                            f.sync_all()?;
                        }
                        Ok(())
                    },
                    None,
                    None
                )?))
            }
            "regions" => Ok(serde_json::to_value(self.p()?.regions()?)?),
            "image_hash" => {
                let name = s(&v, "module")?;
                let m = self
                    .p()?
                    .modules()?
                    .into_iter()
                    .find(|m| m.name.eq_ignore_ascii_case(name))
                    .ok_or_else(|| error("module not loaded"))?;
                Ok(json!({"module":m,"sha256":file_sha256(std::path::Path::new(&m.path))?}))
            }
            "explain_hit" => {
                let context = if v.get("hit").is_some() {
                    &v["hit"]
                } else {
                    &v
                };
                let fields = context["registers"]
                    .as_object()
                    .ok_or_else(|| error("captured integer registers must be an object"))?;
                if fields.len() > 64 {
                    return Err(error("at most 64 captured integer register fields allowed"));
                }
                let registers: std::collections::BTreeMap<String, u64> = fields
                    .keys()
                    .map(|name| Ok((name.clone(), u(&context["registers"], name)?)))
                    .collect::<Result<_>>()?;
                if let Some(code) = context.get("code")
                    && code["bytes"].is_array()
                    && !b(&v, "live_validation", false)?
                {
                    let bytes: Vec<u8> = serde_json::from_value(code["bytes"].clone())?;
                    let address = u(code, "address")?;
                    let rip = u(context, "rip")?;
                    if address.checked_add(bytes.len() as u64) != Some(rip) {
                        return Err(error(
                            "captured code is not a data-watch window ending at RIP; execution hits already contain their decoded instruction",
                        ));
                    }
                    return Ok(json!(crate::explain::candidates_access(
                        &bytes,
                        address,
                        u(&v, "watched")?,
                        if v.get("watch_size").is_some() {
                            u(&v, "watch_size")?
                        } else {
                            u(&v, "size")?
                        },
                        &registers,
                        crate::explain::Access::parse(optional_s(&v, "access", "write")?)?
                    )?));
                }
                Ok(json!(crate::explain::explain_access(
                    self.p()?,
                    if v.get("hit").is_some() {
                        u(context, "rip")?
                    } else {
                        u(&v, "rip_after")?
                    },
                    u(&v, "watched")?,
                    if v.get("watch_size").is_some() {
                        u(&v, "watch_size")?
                    } else {
                        u(&v, "size")?
                    },
                    &registers,
                    crate::explain::Access::parse(optional_s(&v, "access", "write")?)?
                )?))
            }
            "inspect_file" => {
                let view = optional_s(&v, "view", "json")?;
                let available = crate::inspect::supports_code(view)?;
                let code = b(&v, "code", available)?;
                if view == "code" && !code || !available && code {
                    return Err(error("Incompatible view and code options"));
                }
                let mut data = crate::inspect::inspect(
                    self,
                    Path::new(s(&v, "path")?),
                    u(&v, "rva")?,
                    &v,
                    b(&v, "xrefs", false)?,
                    code,
                )?;
                if view != "json" {
                    let text = crate::inspect::render(&data, view)?;
                    let revision = data["candlekeep"]["catalog_revision"].as_i64();
                    data.as_object_mut().unwrap().retain(|field, _| {
                        matches!(
                            field.as_str(),
                            "rva"
                                | "size"
                                | "sha256"
                                | "source"
                                | "warnings"
                                | "timing_us"
                                | "reused_project"
                        )
                    });
                    data["view"] = json!(view);
                    if let Some(revision) = revision {
                        data["candlekeep"] = json!({"catalog_revision":revision});
                    }
                    data["text"] = Value::String(text);
                }
                Ok(data)
            }
            "xref_file" => {
                let targets = v["targets"]
                    .as_array()
                    .filter(|a| (1..=256).contains(&a.len()))
                    .ok_or_else(|| error("expected 1..256 target RVAs"))?;
                let targets = targets
                    .iter()
                    .map(|r| u(&json!({"target":r}), "target"))
                    .collect::<Result<std::collections::BTreeSet<_>>>()?;
                crate::file::references(Path::new(s(&v, "path")?), &targets)
            }
            "pe_functions" => {
                let mut file = crate::file::PeFile::open(std::path::Path::new(s(&v, "path")?))?;
                let start = optional_u(&v, "start_rva", 0)?;
                let end = optional_u(&v, "end_rva", file.info.image_size as u64)?;
                Ok(json!(file.functions(
                    start,
                    end,
                    u(&v, "limit")?.try_into()?,
                    b(&v, "include_chained", false)?
                )?))
            }
            "pe_info" | "pe_imports" | "pe_exports" | "file_function_at" | "read_file_rva"
            | "disasm_file" => {
                let mut file = crate::file::PeFile::open(std::path::Path::new(s(&v, "path")?))?;
                match s(&v, "op")? {
                    "pe_info" => Ok(json!(file.info)),
                    "pe_imports" => Ok(json!(file.imports()?)),
                    "pe_exports" => Ok(json!(file.exports()?)),
                    "file_function_at" => Ok(json!(file.function_at(u(&v, "rva")?)?)),
                    "read_file_rva" => {
                        let rva = u(&v, "rva")?;
                        let len = size(&v)?;
                        if !(1..=65536).contains(&len) {
                            return Err(error("expected 1..65536 file-backed bytes"));
                        }
                        let bytes = file.read_rva(rva, len)?;
                        Ok(json!({"image_base":file.info.image_base,"rva":rva,"bytes":bytes}))
                    }
                    _ => {
                        let rva = u(&v, "rva")?;
                        let bytes = file.read_rva(rva, size(&v)?)?;
                        Ok(json!(disassemble_syntax(
                            &bytes,
                            file.info.image_base + rva,
                            optional_s(&v, "syntax", "intel")?
                        )?))
                    }
                }
            }
            "function_at" => Ok(json!(crate::pe::function_at(self.p()?, u(&v, "address")?)?)),
            "module_at" => {
                let address = u(&v, "address")?;
                let m = self
                    .p()?
                    .modules()?
                    .into_iter()
                    .find(|m| address >= m.base && address - m.base < m.size as u64)
                    .ok_or_else(|| error("address outside modules"))?;
                Ok(json!({"rva":address-m.base,"module":m}))
            }
            "from_module" => {
                let name = s(&v, "module")?;
                let m = self
                    .p()?
                    .modules()?
                    .into_iter()
                    .find(|m| m.name.eq_ignore_ascii_case(name))
                    .ok_or_else(|| error("module not loaded"))?;
                let rva = u(&v, "rva")?;
                if rva >= m.size as u64 {
                    return Err(error("RVA outside module"));
                }
                Ok(json!({"address":m.base+rva}))
            }
            "modules" => Ok(serde_json::to_value(self.p()?.modules()?)?),
            "read" => {
                let a = u(&v, "address")?;
                let bytes = self.p()?.read(a, size(&v)?)?;
                Ok(json!({"address":a,"hex":hex(&bytes),"bytes":bytes}))
            }
            "patch_prepare" => {
                if self.replacements.len() >= 32 {
                    return Err(error("32 retained patch plans; use patch_forget"));
                }
                let address = u(&v, "address")?;
                let expected = unhex(s(&v, "expected")?)?;
                let bytes = unhex(s(&v, "bytes")?)?;
                let process = self.p()?;
                let plan =
                    crate::replacement::Replacement::prepare(process, address, &expected, &bytes)?;
                if self.replacements.values().any(|existing| {
                    existing.belongs_to(process)
                        && address < existing.address() + existing.byte_len() as u64
                        && existing.address() < address + plan.byte_len() as u64
                }) {
                    return Err(error(
                        "replacement overlaps a retained plan for this process",
                    ));
                }
                self.next_replacement = self
                    .next_replacement
                    .checked_add(1)
                    .ok_or_else(|| error("replacement ID exhausted"))?;
                let id = self.next_replacement;
                let response = json!({"patch_id":id,"plan":plan});
                self.replacements.insert(id, plan);
                Ok(response)
            }
            "patch_apply" | "patch_revert" => {
                if !self.writable {
                    return Err(error("patch requires attach write:true"));
                }
                if !self.freezes.is_empty() || self.jobs.values().any(|job| !job.done()) {
                    return Err(error(
                        "stop session freezes and active debugger jobs before replacement",
                    ));
                }
                let process = self.process.as_ref().ok_or_else(|| error("attach first"))?;
                let id = u(&v, "patch_id")?;
                let plan = self
                    .replacements
                    .get_mut(&id)
                    .ok_or_else(|| error("unknown replacement plan"))?;
                let receipt = if v["op"] == "patch_apply" {
                    plan.apply(process)?
                } else {
                    plan.revert(process)?
                };
                Ok(json!({"patch_id":id,"receipt":receipt}))
            }
            "patch_status" | "patch_forget" => {
                let id = u(&v, "patch_id")?;
                let plan = self
                    .replacements
                    .get(&id)
                    .ok_or_else(|| error("unknown replacement plan"))?;
                if v["op"] == "patch_status" {
                    return Ok(json!({"patch_id":id,"plan":plan}));
                }
                if matches!(
                    plan.state(),
                    crate::replacement::State::Applied | crate::replacement::State::Uncertain
                ) && !b(&v, "acknowledge", false)?
                {
                    return Err(error(
                        "revert first or use acknowledge:true to discard the plan",
                    ));
                }
                self.replacements.remove(&id);
                Ok(json!({"forgotten":true}))
            }
            "write" => {
                self.p()?.write(
                    u(&v, "address")?,
                    &unhex(s(&v, "expected")?)?,
                    &unhex(s(&v, "bytes")?)?,
                )?;
                Ok(json!({"verified":true}))
            }
            "freeze_start" => {
                if !self.writable {
                    return Err(error("attach write:true required"));
                }
                let freeze = crate::freeze::Freeze::start(
                    self.p()?.pid,
                    u(&v, "address")?,
                    unhex(s(&v, "bytes")?)?,
                    u(&v, "interval_ms")?,
                    if v.get("duration_ms").is_none_or(Value::is_null) {
                        None
                    } else {
                        Some(u(&v, "duration_ms")?)
                    },
                )?;
                self.next_freeze = self
                    .next_freeze
                    .checked_add(1)
                    .ok_or_else(|| error("freeze id exhausted"))?;
                let id = self.next_freeze;
                self.freezes.insert(id, freeze);
                Ok(json!({"freeze_id":id}))
            }
            "freeze_status" => Ok(json!(
                self.freezes
                    .iter()
                    .map(|(id, f)| json!({"freeze_id":id,"status":f.status()}))
                    .collect::<Vec<_>>()
            )),
            "freeze_stop" => {
                let id = u(&v, "freeze_id")?;
                let mut freeze = self
                    .freezes
                    .remove(&id)
                    .ok_or_else(|| error("unknown freeze"))?;
                freeze.stop();
                Ok(json!(freeze.status()))
            }
            "freeze" => {
                let a = u(&v, "address")?;
                let bytes = unhex(s(&v, "bytes")?)?;
                let duration = u(&v, "duration_ms")?;
                let interval = u(&v, "interval_ms")?;
                if duration > 60000 || interval == 0 {
                    return Err(error("duration <=60000 ms and interval >0 required"));
                }
                let start = Instant::now();
                let mut writes = 0;
                while start.elapsed() < Duration::from_millis(duration) {
                    let old = self.p()?.read(a, bytes.len())?;
                    self.p()?.write(a, &old, &bytes)?;
                    writes += 1;
                    std::thread::sleep(
                        Duration::from_millis(interval)
                            .min(Duration::from_millis(duration).saturating_sub(start.elapsed())),
                    );
                }
                Ok(json!({"writes":writes,"elapsed_ms":start.elapsed().as_millis()}))
            }
            "pointer_scan" => {
                let base = u(&v, "address")?;
                let bytes = self.p()?.read(base, size(&v)?)?;
                let max_paths: usize = u(&v, "max_paths")?.try_into()?;
                let paths = crate::scanner::pointer_paths_signed(
                    &bytes,
                    base,
                    u(&v, "target")?,
                    u(&v, "max_offset")?,
                    u(&v, "depth")?.try_into()?,
                    max_paths,
                    b(&v, "negative", false)?,
                )?;
                let truncated = paths.len() >= max_paths;
                Ok(
                    json!({"paths":paths,"truncated":truncated,"coverage":{"base":base,"size":bytes.len(),"alignment":8},"note":"bounded captured-range index; reaching max_paths is conservatively truncated; validate chains across process lifetimes"}),
                )
            }
            "location_watch" => {
                let location: crate::location::Location =
                    serde_json::from_value(v["location"].clone())?;
                Ok(json!(crate::location::watch_location(
                    self.p()?.pid,
                    &location,
                    u(&v, "duration_ms")?,
                    u(&v, "window_ms")?,
                    u(&v, "max_hits")?.try_into()?
                )?))
            }
            "location_read" => {
                let location: crate::location::Location =
                    serde_json::from_value(v["location"].clone())?;
                Ok(json!(location.read(self.p()?)?))
            }
            "location_compare" => {
                let before = serde_json::from_value(v["before"].clone())?;
                let after = serde_json::from_value(v["after"].clone())?;
                Ok(json!(crate::location::compare(&before, &after)?))
            }
            "pointer" => {
                let offsets: Vec<i64> = serde_json::from_value(v["offsets"].clone())?;
                Ok(json!({"address":self.p()?.pointer(u(&v,"address")?,&offsets)?}))
            }
            "capture_all" => Ok(json!(crate::captures::capture(
                self.p()?,
                std::path::Path::new(s(&v, "path")?),
                u(&v, "max_bytes")?,
                b(&v, "writable_only", true)?
            )?)),
            "capture_read" => {
                let bytes = crate::captures::read_range(
                    std::path::Path::new(s(&v, "path")?),
                    u(&v, "address")?,
                    size(&v)?,
                )?;
                Ok(
                    json!({"address":u(&v,"address")?,"bytes":bytes,"hex":hex(&bytes),"source":"checksummed saved capture; no live process read"}),
                )
            }
            "capture_info" => Ok(json!(crate::captures::inspect(std::path::Path::new(s(
                &v, "path"
            )?))?)),
            "compare_captures" => Ok(json!(crate::captures::compare(
                std::path::Path::new(s(&v, "before")?),
                std::path::Path::new(s(&v, "after")?),
                u(&v, "width")?.try_into()?,
                s(&v, "mode")?,
                u(&v, "max_hits")?.try_into()?
            )?)),
            "trace_summary" => Ok(json!(crate::traces::summarize(std::path::Path::new(s(
                &v, "path"
            )?))?)),
            "diff_traces" => Ok(json!(crate::traces::review_pair(
                std::path::Path::new(s(&v, "control")?),
                std::path::Path::new(s(&v, "action")?),
                u(&v, "limit")?.try_into()?,
                v.get("control_sha256")
                    .filter(|value| !value.is_null())
                    .map(|_| s(&v, "control_sha256"))
                    .transpose()?,
                v.get("action_sha256")
                    .filter(|value| !value.is_null())
                    .map(|_| s(&v, "action_sha256"))
                    .transpose()?
            )?)),
            "snapshot" => {
                let label = s(&v, "label")?.to_owned();
                let address = u(&v, "address")?;
                let snap = Snapshot {
                    creation_filetime: self.p()?.creation_filetime,
                    pid: self.p()?.pid,
                    address,
                    label: label.clone(),
                    bytes: self.p()?.read(address, size(&v)?)?,
                };
                let n = snap.bytes.len();
                self.snapshots.insert(label, snap);
                Ok(json!({"size":n}))
            }
            "diff" => {
                let a = self
                    .snapshots
                    .get(s(&v, "before")?)
                    .ok_or_else(|| error("unknown before snapshot"))?;
                let b = self
                    .snapshots
                    .get(s(&v, "after")?)
                    .ok_or_else(|| error("unknown after snapshot"))?;
                Ok(serde_json::to_value(diff(a, b)?)?)
            }
            "filter" => {
                let a = self
                    .snapshots
                    .get(s(&v, "before")?)
                    .ok_or_else(|| error("unknown before"))?;
                let b = self
                    .snapshots
                    .get(s(&v, "after")?)
                    .ok_or_else(|| error("unknown after"))?;
                diff(a, b)?;
                let kind = if v.get("type").is_some() {
                    crate::scalar::Kind::parse(s(&v, "type")?)?
                } else {
                    match u(&v, "width")? {
                        1 => crate::scalar::Kind::U8,
                        2 => crate::scalar::Kind::U16,
                        4 => crate::scalar::Kind::U32,
                        8 => crate::scalar::Kind::U64,
                        _ => return Err(error("width must be 1/2/4/8")),
                    }
                };
                let w = kind.width();
                let mode = s(&v, "mode")?;
                if !["changed", "unchanged", "increased", "decreased"].contains(&mode) {
                    return Err(error("unknown filter"));
                }
                let mut hits = vec![];
                for i in (0..a.bytes.len().saturating_sub(w - 1)).step_by(w) {
                    let x = &a.bytes[i..i + w];
                    let y = &b.bytes[i..i + w];
                    if kind.compare(x, y, mode)? {
                        // Width selects an unsigned value; typed requests use lossless strings.
                        if v.get("type").is_some() {
                            hits.push(json!({"address":a.address+i as u64,"before":kind.display(x)?,"after":kind.display(y)?,"before_hex":hex(x),"after_hex":hex(y)}));
                        } else {
                            let mut bx = [0; 8];
                            let mut by = [0; 8];
                            bx[..w].copy_from_slice(x);
                            by[..w].copy_from_slice(y);
                            hits.push(json!({"address":a.address+i as u64,"before":u64::from_le_bytes(bx),"after":u64::from_le_bytes(by)}));
                        }
                    }
                }
                Ok(json!(hits))
            }
            "scan_all" => Ok(serde_json::to_value(crate::scanner::scan_with_limits(
                self.p()?,
                s(&v, "pattern")?,
                b(&v, "writable_only", true)?,
                u(&v, "max_hits")?.try_into()?,
                v.get("max_bytes")
                    .filter(|n| !n.is_null())
                    .map(|_| u(&v, "max_bytes"))
                    .transpose()?,
                v.get("duration_ms")
                    .filter(|n| !n.is_null())
                    .map(|_| u(&v, "duration_ms"))
                    .transpose()?,
            )?)?),
            "scan" => {
                let a = u(&v, "address")?;
                let bytes = self.p()?.read(a, size(&v)?)?;
                let p = pattern(s(&v, "pattern")?)?;
                let alignment = optional_u(&v, "alignment", 1)? as usize;
                Ok(
                    json!({"addresses":matches_at(&bytes,&p,alignment,a)?.into_iter().map(|n|a+n as u64).collect::<Vec<_>>(),"scanned_bytes":bytes.len()}),
                )
            }
            "cfg" => {
                let address = u(&v, "address")?;
                Ok(
                    json!({"edges":flow_graph(&self.p()?.read(address,size(&v)?)?,address),"coverage":"linear caller-selected decode; indirect branches unresolved"}),
                )
            }
            "views" => {
                if size(&v)? > 1024 * 1024 {
                    return Err(error(
                        "views is bounded to 1MiB; page larger ranges with read",
                    ));
                }
                let bytes = self.p()?.read(u(&v, "address")?, size(&v)?)?;
                let mut result = json!({"hex":hex(&bytes),"binary":bytes.iter().map(|b|format!("{b:08b}")).collect::<Vec<_>>(),"decimal":bytes,"utf8_lossy":String::from_utf8_lossy(&bytes)});
                if v.get("type").is_some() {
                    let kind = crate::scalar::Kind::parse(s(&v, "type")?)?;
                    let mut values = vec![];
                    for (i, chunk) in bytes.chunks_exact(kind.width()).enumerate() {
                        values.push(json!({"address":u(&v,"address")?+(i*kind.width()) as u64,"value":kind.display(chunk)?}));
                    }
                    result["scalars"] = json!(values);
                    result["trailing_bytes"] = json!(bytes.len() % kind.width());
                }
                if b(&v, "assembly", false)? {
                    result["instructions"] = json!(disassemble_syntax(
                        &bytes,
                        u(&v, "address")?,
                        optional_s(&v, "syntax", "intel")?
                    )?);
                }
                Ok(result)
            }
            "disasm" | "xref" => {
                let a = u(&v, "address")?;
                let bytes = self.p()?.read(a, size(&v)?)?;
                let instructions =
                    disassemble_syntax(&bytes, a, optional_s(&v, "syntax", "intel")?)?;
                if v["op"] == "xref" {
                    let target = u(&v, "target")?;
                    Ok(json!(
                        instructions
                            .into_iter()
                            .filter(
                                |i| i.target == Some(target) || i.memory_reference == Some(target)
                            )
                            .collect::<Vec<_>>()
                    ))
                } else {
                    if b(&v, "annotate", true)? {
                        self.decorate(instructions)
                    } else {
                        Ok(json!(instructions))
                    }
                }
            }
            "name" => {
                let mut input = if v.get("symbol").is_some() {
                    v["symbol"].clone()
                } else {
                    v.clone()
                };
                input["rva"] = json!(u(&input, "rva")?);
                let symbol: Symbol = serde_json::from_value(input)?;
                self.knowledge.name(symbol)?;
                Ok(json!({"saved":true}))
            }
            "decompile" => self.decompile(v, None),
            "symbols" => Ok(serde_json::to_value(&self.knowledge)?),
            "save" => {
                let path = s(&v, "path")?;
                let data = SavedSessionRef {
                    knowledge: &self.knowledge,
                    snapshots: &self.snapshots,
                    layouts: &self.layouts,
                };
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?;
                serde_json::to_writer_pretty(&mut f, &data)?;
                f.sync_all()?;
                Ok(json!({"path":path}))
            }
            "load" => {
                let file = std::fs::File::open(s(&v, "path")?)?;
                if file.metadata()?.len() > 512 * 1024 * 1024 {
                    return Err(error(
                        "saved session exceeds 512MiB; use disk captures for large research",
                    ));
                }
                let data: SavedSession = serde_json::from_reader(std::io::BufReader::new(file))?;
                data.knowledge.validate()?;
                crate::layouts::validate(&data.layouts)?;
                for (key, snapshot) in &data.snapshots {
                    if key != &snapshot.label
                        || snapshot.bytes.len() > 256 * 1024 * 1024
                        || snapshot
                            .address
                            .checked_add(snapshot.bytes.len() as u64)
                            .is_none()
                    {
                        return Err(error("invalid saved snapshot label/range"));
                    }
                }
                self.knowledge = data.knowledge;
                self.snapshots = data.snapshots;
                self.layouts = data.layouts;
                Ok(json!({"loaded":true}))
            }
            _ => Err(error("unknown op; use help")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn invalid_saved_sessions_preserve_input_and_current_knowledge() -> Result<()> {
        let root = crate::test_support::scratch().join(format!(
            "tadpole-session-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&root)?;
        let path = root.join("session.json");
        let mut session = Session::default();
        session.execute(json!({"op":"save","path":path}))?;
        let saved: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let load = json!({"op":"load","path":path});
        session.execute(load.clone())?;
        session.execute(json!({
            "op":"name","module":"fixture.exe","rva":16,
            "name":"Candidate","verified":false,"evidence":[]
        }))?;
        let knowledge = session.execute(json!({"op":"symbols"}))?;
        let mut extra = saved.clone();
        extra["annotations"] = json!(["unrecognized"]);
        let mut missing = saved;
        missing.as_object_mut().unwrap().remove("layouts");
        for invalid in [extra, missing] {
            let bytes = serde_json::to_vec(&invalid)?;
            fs::write(&path, &bytes)?;
            assert!(session.execute(load.clone()).is_err());
            assert_eq!(fs::read(&path)?, bytes);
            assert_eq!(session.execute(json!({"op":"symbols"}))?, knowledge);
        }
        crate::test_support::remove_owned_temp(&root);
        Ok(())
    }
}
