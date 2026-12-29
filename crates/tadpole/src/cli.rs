use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;
#[derive(Parser)]
#[command(
    name = "tadpole",
    version,
    about = "Inspect a function with Ghidra pseudocode, disassembly, cross references and live observations",
    after_help = "Start with inspect-file IMAGE RVA --project-dir DIR --xrefs --view report. Add --candlekeep DB for exact names and notes. Use watch or breakpoint separately on an identified live target. Run without a command for JSONL."
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        help = "Attach to this process before running the command/session"
    )]
    pub pid: Option<u32>,
    #[arg(
        long,
        global = true,
        help = "Permit writes and staged patches in a JSONL session"
    )]
    pub write: bool,
    #[arg(
        long,
        global = true,
        help = "Pretty-print JSON for human reading (not JSONL framing)"
    )]
    pub pretty: bool,
    #[arg(
        long,
        global = true,
        help = "Load saved symbols, layouts and snapshots before commands"
    )]
    pub load: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Save research to a new file after commands/session"
    )]
    pub save: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        value_name = "DB",
        help = "Annotate live disassembly and decompiled C from this Candlekeep database"
    )]
    pub candlekeep: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub fixture: bool,
    #[arg(long, hide = true)]
    pub fixture_warm: bool,
    #[arg(long, hide = true)]
    pub fixture_patch: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}
#[derive(Subcommand)]
pub enum Command {
    /// Check native self-read and report available research backends.
    Doctor,
    /// Inspect one PE function by RVA. Print inline JSON or a readable view.
    InspectFile {
        path: PathBuf,
        rva: String,
        /// Explicit byte count (1–65536) for a leaf without a PE runtime-function record.
        #[arg(long)]
        function_size: Option<u64>,
        /// Save the original Ghidra text and typed token spans to a new file.
        #[arg(long, conflicts_with_all = ["from_listing", "no_code"])]
        save_listing: Option<PathBuf>,
        /// Refresh Candlekeep annotations on a saved listing without running Ghidra.
        #[arg(long, conflicts_with_all = ["project_dir", "java", "installation", "no_code"])]
        from_listing: Option<PathBuf>,
        /// Required for Ghidra (json, report and code). Reused by image SHA-256.
        #[arg(long)]
        project_dir: Option<PathBuf>,
        /// Skip Ghidra and inspect just the machine instructions.
        #[arg(long)]
        no_code: bool,
        /// Search executable unwind ranges for direct references.
        #[arg(long)]
        xrefs: bool,
        #[arg(long)]
        java: Option<PathBuf>,
        #[arg(long = "ghidra")]
        installation: Option<PathBuf>,
        #[arg(long,default_value="json",value_parser=["json","report","code","asm","fields","rust"])]
        view: String,
    },
    /// Return Ghidra C in JSON result.code or write it to a new file.
    DecompileFile {
        binary: PathBuf,
        address: String,
        /// Optional new C file. Omit for JSON output only.
        output: Option<PathBuf>,
        /// Include result.code even when writing a C file.
        #[arg(long)]
        inline: bool,
        #[arg(long)]
        java: Option<PathBuf>,
        #[arg(long = "ghidra")]
        installation: Option<PathBuf>,
        #[arg(long, required_unless_present = "output")]
        project_dir: Option<PathBuf>,
        #[arg(long, default_value = "tadpole")]
        project: String,
        #[arg(long)]
        function_size: Option<u64>,
        #[arg(long)]
        reuse: bool,
        #[arg(long, default_value_t = 300_000)]
        timeout_ms: u64,
    },
    /// Capture integer, XMM and raw x87 context from a thread in --pid.
    Context { tid: u32 },
    /// Build an instruction-aware masked signature from complete AMD64 bytes.
    Signature {
        bytes: String,
        #[arg(long, default_value = "0")]
        address: String,
        #[arg(long)]
        exact_relative: bool,
        #[arg(long)]
        displacements: bool,
        #[arg(long)]
        immediates: bool,
    },
    /// Hash explicit relative research files into a new portable integrity manifest.
    EvidenceManifest {
        root: PathBuf,
        output: PathBuf,
        #[arg(required=true,num_args=1..)]
        files: Vec<String>,
        #[arg(long)]
        max_bytes: u64,
    },
    /// Verify research files against an existing portable integrity manifest.
    EvidenceVerify {
        root: PathBuf,
        manifest: PathBuf,
        #[arg(long)]
        max_bytes: u64,
    },

    /// Discover every API operation or one detailed descriptor.
    Api {
        #[arg(long)]
        operation: Option<String>,
        #[arg(long)]
        full: bool,
    },
    /// Validate and summarize a saved trace without attaching to a process.
    TraceSummary { path: PathBuf },
    /// Compare matched control and action traces from saved files.
    DiffTraces {
        control: PathBuf,
        action: PathBuf,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        control_sha256: Option<String>,
        #[arg(long)]
        action_sha256: Option<String>,
    },
    /// Enumerate process IDs and executable names.
    Processes,
    /// Enumerate loaded modules.
    Modules,
    /// Enumerate virtual-memory regions and access protections.
    Regions,
    /// Enumerate target threads.
    Threads,
    /// Read an exact memory range.
    Read { address: String, size: usize },
    /// Write bytes with precondition and read-back verification.
    Write {
        address: String,
        expected: String,
        bytes: String,
    },
    /// Hold bytes for a bounded duration in this CLI process.
    Freeze {
        address: String,
        bytes: String,
        #[arg(long, default_value_t = 5000)]
        duration_ms: u64,
        #[arg(long, default_value_t = 10)]
        interval_ms: u64,
    },
    /// Masked AOB search in a bounded memory range.
    Scan {
        address: String,
        size: usize,
        pattern: String,
        #[arg(long, default_value_t = 1)]
        alignment: usize,
    },
    /// Chunked search of readable process memory (writable regions by default).
    ScanAll {
        pattern: String,
        #[arg(long)]
        max_bytes: Option<u64>,
        #[arg(long)]
        duration_ms: Option<u64>,
        #[arg(long, default_value_t = 10000)]
        max_hits: usize,
        #[arg(long)]
        all_readable: bool,
    },
    /// Decode a live memory range.
    Disasm {
        address: String,
        size: usize,
        #[arg(long,default_value="intel",value_parser=["intel","masm","nasm","gas","att"])]
        syntax: String,
    },
    /// Resolve a live address in the selected Candlekeep database.
    CandlekeepAt { address: String },
    /// Report a live address's image digest and RVA for registration in Candlekeep.
    CandlekeepObserve {
        address: String,
        #[arg(long)]
        artifact: Option<PathBuf>,
    },
    /// Decode bytes without attaching to a process.
    DisasmBytes {
        address: String,
        bytes: String,
        #[arg(long,default_value="intel",value_parser=["intel","masm","nasm","gas","att"])]
        syntax: String,
    },
    /// Capture real hardware data-breakpoint hits.
    Watch {
        address: String,
        size: u64,
        #[arg(long, default_value_t = 5000)]
        duration_ms: u64,
        #[arg(long, default_value_t = 100)]
        max_hits: usize,
        #[arg(long)]
        read_write: bool,
        #[arg(
            long,
            value_name = "ADDRESS:SIZE[:rw]",
            help = "Watch another address at the same time; repeat up to three times"
        )]
        also: Vec<String>,
        #[arg(long)]
        ready_path: Option<PathBuf>,
        #[arg(long, default_value_t = 0)]
        stack_frames: usize,
        #[arg(
            long = "probe",
            help = "REGISTER:SIZE or REGISTER:SIGNED_OFFSET:SIZE; repeatable"
        )]
        probes: Vec<String>,
        #[arg(long = "when", help = "JSON breakpoint Condition")]
        condition: Option<String>,
    },
    /// Stop at an instruction without rewriting code, then resume with RF.
    Breakpoint {
        address: String,
        #[arg(
            long,
            value_name = "ADDRESS",
            help = "Break at another instruction, up to three more addresses"
        )]
        also: Vec<String>,
        #[arg(long, default_value_t = 5000)]
        duration_ms: u64,
        #[arg(long, default_value_t = 1)]
        max_hits: usize,
        #[arg(long, default_value_t = 16)]
        stack_frames: usize,
        #[arg(long)]
        ready_path: Option<PathBuf>,
        #[arg(long = "probe")]
        probes: Vec<String>,
        #[arg(long = "when")]
        condition: Option<String>,
    },
    /// Capture a suspended external thread stack using PE unwind metadata.
    Stack {
        tid: u32,
        #[arg(long, default_value_t = 64)]
        max_frames: usize,
    },
    /// Single-step one thread from an execution breakpoint.
    Trace {
        address: String,
        #[arg(long, default_value_t = 5000)]
        duration_ms: u64,
        #[arg(long, default_value_t = 10000)]
        max_steps: usize,
        #[arg(long)]
        until_return: bool,
        #[arg(long)]
        stop_at: Option<String>,
        #[arg(long)]
        ready_path: Option<PathBuf>,
        #[arg(long = "probe")]
        probes: Vec<String>,
        #[arg(long = "when")]
        condition: Option<String>,
    },
    /// Start stepping immediately after a matching memory access, within the same attach.
    WatchTrace {
        address: String,
        size: u64,
        #[arg(long, default_value_t = 5000)]
        duration_ms: u64,
        #[arg(long, default_value_t = 1000)]
        max_steps: usize,
        #[arg(long)]
        read_write: bool,
        #[arg(long)]
        ready_path: Option<PathBuf>,
        #[arg(long)]
        stop_at: Option<String>,
        #[arg(long = "probe")]
        probes: Vec<String>,
        #[arg(long = "when")]
        condition: Option<String>,
    },
    /// Determine live function bounds using the PE exception directory.
    FunctionAt { address: String },
    /// Inspect PE headers/sections without running the image.
    PeInfo { path: PathBuf },
    /// Enumerate normal PE imports and IAT RVAs.
    PeImports { path: PathBuf },
    /// Enumerate PE exports, aliases and forwarders.
    PeExports { path: PathBuf },
    /// Resolve disk PE runtime-function bounds from an RVA.
    FileFunctionAt { path: PathBuf, rva: String },
    /// Encode an exact typed value into little-endian bytes.
    Encode {
        kind: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Begin an immutable typed candidate generation in a new directory (range <=1MiB).
    ScanBegin {
        directory: PathBuf,
        address: String,
        size: usize,
        #[arg(long, default_value = "u32")]
        kind: String,
        #[arg(long, default_value_t = 1)]
        alignment: usize,
        #[arg(long, allow_hyphen_values = true)]
        value: Option<String>,
    },
    /// Refine surviving candidates into a new generation directory.
    ScanRefine {
        source: PathBuf,
        directory: PathBuf,
        mode: String,
        #[arg(long, allow_hyphen_values = true)]
        value: Option<String>,
    },
    /// Page saved typed candidates (not a fresh live read).
    ScanResults {
        source: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Stream a bounded all-region capture to a new directory.
    CaptureAll {
        directory: PathBuf,
        #[arg(long)]
        max_bytes: u64,
        #[arg(long)]
        all_readable: bool,
    },
    /// Assemble a source file using "bundled" or an absolute path to NASM.
    Assemble {
        executable: PathBuf,
        source: PathBuf,
        directory: PathBuf,
        address: String,
    },
    /// Read a named structure using layouts from --load.
    LayoutRead {
        name: String,
        address: String,
        #[arg(long, default_value_t = 4)]
        max_depth: usize,
    },
    /// Execute a complex JSON API request loaded from a file.
    RequestFile { path: PathBuf },
    /// Relocate a complete linear sequence of x64 instructions.
    Relocate {
        original: String,
        destination: String,
        bytes: String,
    },
    /// Prepare a register-preserving near/far branch artifact.
    EncodeBranch {
        from: String,
        to: String,
        #[arg(long)]
        call: bool,
    },
    /// Execute any JSON API request.
    Request { json: String },
    /// Run a JSONL file; use '-' for stdin. State persists between lines.
    Run { path: PathBuf },
}
impl Command {
    pub fn needs_write(&self) -> bool {
        matches!(self, Self::Write { .. } | Self::Freeze { .. })
    }
    pub fn into_request(self) -> crate::AppResult<Value> {
        Ok(match self {
            Self::Doctor => json!({"op":"doctor"}),
            Self::InspectFile {
                path,
                rva,
                function_size,
                save_listing,
                from_listing,
                project_dir,
                no_code,
                xrefs,
                java,
                installation,
                view,
            } => json!({"op":"inspect_file","path":path,"rva":rva,"project_dir":project_dir,
                       "function_size":function_size,
                       "save_listing":save_listing,"from_listing":from_listing,
                       "view":view, "code":no_code.then_some(false),"xrefs":xrefs,"java":java,"installation":installation}),
            Self::DecompileFile {
                binary,
                address,
                output,
                inline,
                java,
                installation,
                project_dir,
                project,
                function_size,
                reuse,
                timeout_ms,
            } => {
                let project_dir = project_dir
                    .or_else(|| output.as_ref().map(|p| p.with_extension("ghidra-project")))
                    .ok_or("--project-dir is required without an output file")?;
                json!({"op":"decompile","binary":binary,"address":address,"output":output,"inline":inline,
                    "java":java,"installation":installation,"project_dir":project_dir,"project":project,
                    "function_size":function_size,"reuse":reuse,"timeout_ms":timeout_ms})
            }
            Self::Context { tid } => json!({"op":"context","tid":tid}),
            Self::Signature {
                bytes,
                address,
                exact_relative,
                displacements,
                immediates,
            } => {
                json!({"op":"signature","bytes":bytes,"address":address,"relative":!exact_relative,"displacements":displacements,"immediates":immediates})
            }
            Self::EvidenceManifest {
                root,
                output,
                files,
                max_bytes,
            } => {
                json!({"op":"evidence_manifest","root":root,"output":output,"files":files,"max_bytes":max_bytes})
            }
            Self::EvidenceVerify {
                root,
                manifest,
                max_bytes,
            } => {
                json!({"op":"evidence_verify","root":root,"manifest":manifest,"max_bytes":max_bytes})
            }
            Self::Api { operation, full } => json!({"op":"help","operation":operation,"full":full}),
            Self::TraceSummary { path } => json!({"op":"trace_summary","path":path}),
            Self::DiffTraces {
                control,
                action,
                limit,
                control_sha256,
                action_sha256,
            } => json!({
                "op":"diff_traces", "control":control, "action":action, "limit":limit,
                "control_sha256":control_sha256, "action_sha256":action_sha256
            }),
            Self::ScanBegin {
                directory,
                address,
                size,
                kind,
                alignment,
                value,
            } => {
                json!({"op":"scan_begin","directory":directory,"address":address,"size":size,"type":kind,"alignment":alignment,"value":value})
            }
            Self::ScanRefine {
                source,
                directory,
                mode,
                value,
            } => {
                json!({"op":"scan_refine","source":source,"directory":directory,"mode":mode,"value":value})
            }
            Self::ScanResults {
                source,
                offset,
                limit,
            } => json!({"op":"scan_results","source":source,"offset":offset,"limit":limit}),
            Self::CaptureAll {
                directory,
                max_bytes,
                all_readable,
            } => {
                json!({"op":"capture_all","path":directory,"max_bytes":max_bytes,"writable_only":!all_readable})
            }
            Self::Assemble {
                executable,
                source,
                directory,
                address,
            } => {
                json!({"op":"assemble","executable":executable,"directory":directory,"address":address,"source":std::fs::read_to_string(source)?})
            }
            Self::LayoutRead {
                name,
                address,
                max_depth,
            } => json!({"op":"layout_read","name":name,"address":address,"max_depth":max_depth}),
            Self::RequestFile { path } => {
                if std::fs::metadata(&path)?.len() > 64 * 1024 * 1024 {
                    return Err("request file exceeds 64MiB".into());
                }
                serde_json::from_slice(&std::fs::read(path)?)?
            }
            Self::Processes => json!({"op":"processes"}),
            Self::CandlekeepAt { address } => json!({"op":"candlekeep_at","address":address}),
            Self::CandlekeepObserve { address, artifact } => {
                json!({"op":"candlekeep_observe","address":address,"artifact":artifact})
            }
            Self::Modules => json!({"op":"modules"}),
            Self::Regions => json!({"op":"regions"}),
            Self::Threads => json!({"op":"threads"}),
            Self::Read { address, size } => json!({"op":"read","address":address,"size":size}),
            Self::Write {
                address,
                expected,
                bytes,
            } => json!({"op":"write","address":address,"expected":expected,"bytes":bytes}),
            Self::Freeze {
                address,
                bytes,
                duration_ms,
                interval_ms,
            } => {
                json!({"op":"freeze","address":address,"bytes":bytes,"duration_ms":duration_ms,"interval_ms":interval_ms})
            }
            Self::Scan {
                address,
                size,
                pattern,
                alignment,
            } => {
                json!({"op":"scan","address":address,"size":size,"pattern":pattern,"alignment":alignment})
            }
            Self::ScanAll {
                pattern,
                max_hits,
                all_readable,
                max_bytes,
                duration_ms,
            } => {
                json!({"op":"scan_all","pattern":pattern,"max_hits":max_hits,"writable_only":!all_readable,"max_bytes":max_bytes,"duration_ms":duration_ms})
            }
            Self::Disasm {
                address,
                size,
                syntax,
            } => json!({"op":"disasm","address":address,"size":size,"syntax":syntax}),
            Self::DisasmBytes {
                address,
                bytes,
                syntax,
            } => json!({"op":"disasm_bytes","address":address,"bytes":bytes,"syntax":syntax}),
            Self::Watch {
                address,
                size,
                duration_ms,
                max_hits,
                read_write,
                also,
                ready_path,
                stack_frames,
                probes,
                condition,
            } => debug_request(
                json!({"op":"watch","address":address,"size":size,"duration_ms":duration_ms,"max_hits":max_hits,"read_write":read_write,"also":additional_watch_points(&also)?,"ready_path":ready_path,"stack_frames":stack_frames}),
                probes,
                condition,
            )?,
            Self::Breakpoint {
                address,
                also,
                duration_ms,
                max_hits,
                stack_frames,
                ready_path,
                probes,
                condition,
            } => debug_request(
                json!({"op":"breakpoint","address":address,"also":also.iter().map(|a| json!({"address": a})).collect::<Vec<_>>(),"duration_ms":duration_ms,"max_hits":max_hits,"stack_frames":stack_frames,"ready_path":ready_path}),
                probes,
                condition,
            )?,
            Self::Stack { tid, max_frames } => {
                json!({"op":"stack","tid":tid,"max_frames":max_frames})
            }
            Self::Trace {
                address,
                duration_ms,
                max_steps,
                until_return,
                stop_at,
                ready_path,
                probes,
                condition,
            } => debug_request(
                json!({"op":"trace","address":address,"duration_ms":duration_ms,"max_steps":max_steps,"until_return":until_return,"stop_at":stop_at,"ready_path":ready_path}),
                probes,
                condition,
            )?,
            Self::WatchTrace {
                address,
                size,
                duration_ms,
                max_steps,
                read_write,
                ready_path,
                stop_at,
                probes,
                condition,
            } => debug_request(
                json!({"op":"watch_trace","address":address,"size":size,"duration_ms":duration_ms,"max_steps":max_steps,"read_write":read_write,"ready_path":ready_path,"stop_at":stop_at}),
                probes,
                condition,
            )?,
            Self::FunctionAt { address } => json!({"op":"function_at","address":address}),
            Self::PeInfo { path } => json!({"op":"pe_info","path":path}),
            Self::PeImports { path } => json!({"op":"pe_imports","path":path}),
            Self::PeExports { path } => json!({"op":"pe_exports","path":path}),
            Self::FileFunctionAt { path, rva } => {
                json!({"op":"file_function_at","path":path,"rva":rva})
            }
            Self::Encode { kind, value } => json!({"op":"encode","type":kind,"value":value}),
            Self::Relocate {
                original,
                destination,
                bytes,
            } => {
                json!({"op":"relocate","original":original,"destination":destination,"bytes":bytes})
            }
            Self::EncodeBranch { from, to, call } => {
                json!({"op":"encode_branch","from":from,"to":to,"call":call})
            }
            Self::Request { json: request } => serde_json::from_str(&request)?,
            Self::Run { .. } => return Err("run is handled by the session reader".into()),
        })
    }
}
fn additional_watch_points(points: &[String]) -> crate::AppResult<Vec<Value>> {
    points
        .iter()
        .map(|point| {
            let parts: Vec<_> = point.split(':').collect();
            let (address, size, read_write) = match parts.as_slice() {
                [address, size] => (*address, *size, false),
                [address, size, "rw"] => (*address, *size, true),
                _ => return Err("also requires ADDRESS:SIZE or ADDRESS:SIZE:rw".into()),
            };
            Ok(json!({"address":address,"size":size,"read_write":read_write}))
        })
        .collect()
}

fn debug_request(
    mut request: Value,
    probes: Vec<String>,
    condition: Option<String>,
) -> crate::AppResult<Value> {
    let mut parsed = vec![];
    for probe in probes {
        let parts: Vec<_> = probe.split(':').collect();
        let (register, offset, size) = match parts.as_slice() {
            [register, size] => (*register, 0, gatekit_tadpole::numbers::unsigned(size)?),
            [register, offset, size] => (
                *register,
                gatekit_tadpole::numbers::signed(offset)?,
                gatekit_tadpole::numbers::unsigned(size)?,
            ),
            _ => return Err("probe requires REGISTER:SIZE or REGISTER:OFFSET:SIZE".into()),
        };
        parsed.push(json!({"register":register,"offset":offset,"size":size}));
    }
    request["memory_probes"] = json!(parsed);
    if let Some(condition) = condition {
        request["when"] = serde_json::from_str(&condition)?;
    }
    Ok(request)
}
