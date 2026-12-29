use clap::{Parser, Subcommand};
use gatekit_candlekeep::{
    Candidate, Image, IndexReport, Location, PortableSummary, RenameConflict, Result, Store, Symbol,
};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
#[command(
    version,
    about = "Explore a live catalog of named machine-code locations"
)]
struct Cli {
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an empty local catalog or check its schema.
    Init,
    /// Record an ordered group of subjects, observations and reviews atomically.
    Record { file: PathBuf },
    /// Resolve an exact subject identifier or any of its recorded names.
    Subjects { query: String },
    /// Show a subject's complete revision history.
    Findings { subject: String },
    /// Look up an attached receipt and the observation's current operation reviews.
    Receipt {
        subject: String,
        /// Use finding.fact.receipt.key from JSON findings. For observations
        /// without a receipt, use findings SUBJECT and match finding.fact.key.
        key: String,
        /// Verify the exact private receipt without printing its contents.
        #[arg(long, value_name = "FILE")]
        check_private: Option<PathBuf>,
    },
    /// List registered executable images.
    Images,
    /// Record the identity and build metadata of an executable.
    RegisterImage {
        path: PathBuf,
        #[arg(long)]
        product: String,
        #[arg(long)]
        build: String,
        #[arg(long)]
        variant: String,
    },
    /// Prepare a local function index without registering the image.
    Index {
        path: PathBuf,
        #[arg(long)]
        product: String,
        #[arg(long)]
        build: String,
        #[arg(long)]
        variant: String,
    },
    /// Locate a catalog image by digest and prepare its index on demand.
    SelectImage { path: PathBuf },
    /// Create or find a symbol at an exact image and RVA.
    Symbolize {
        image: String,
        #[arg(value_parser = parse_rva)]
        rva: u32,
        #[arg(long, default_value = "function")]
        kind: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        author: String,
    },
    /// Find all identities attached to an exact address, including folded functions.
    At {
        image: String,
        #[arg(value_parser = parse_rva)]
        rva: u32,
    },
    /// Inspect a symbol, including notes, aliases, evidence and known addresses.
    Show { id: String },
    /// Search names and aliases by substring.
    Search {
        query: String,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Resolve an exact symbol ID, name, or alias. Returns every match.
    Resolve {
        query: String,
        #[arg(long)]
        image: Option<String>,
    },
    /// Find correspondence candidates. Review proposals before using bind to add them.
    Match {
        image: String,
        #[arg(value_parser = parse_rva)]
        rva: u32,
        #[arg(long)]
        target: Option<String>,
        /// Select a known local image before matching. Repeat for each peer.
        #[arg(long)]
        local: Vec<PathBuf>,
    },
    /// Rename only if the expected symbol revision is current.
    Rename {
        id: String,
        name: String,
        #[arg(long)]
        expect: i64,
        #[arg(long)]
        author: String,
    },
    /// Add another spelling without changing the displayed name.
    Alias {
        id: String,
        name: String,
        #[arg(long)]
        author: String,
    },
    /// Attach an observation or comment.
    Note {
        id: String,
        text: String,
        #[arg(long)]
        author: String,
    },
    /// Attach a reviewed address to a symbol, plus evidence for that address.
    Bind {
        id: String,
        image: String,
        #[arg(value_parser = parse_rva)]
        rva: u32,
        #[arg(long, value_parser = parse_rva)]
        length: Option<u32>,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        author: String,
    },
    /// Withdraw an address while preserving its evidence and exclusion.
    Unbind {
        id: String,
        image: String,
        #[arg(value_parser = parse_rva)]
        rva: u32,
        #[arg(long)]
        author: String,
    },
    /// Follow committed catalog changes. JSON output uses one record per line.
    Watch {
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long)]
        once: bool,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u64).range(10..=10000))]
        interval_ms: u64,
    },
    /// Write a single consistent snapshot to stdout as JSON Lines.
    Export,
    /// Stream durable catalog records and revision history, without the function index.
    ExportPortable,
    /// Check that a shared export includes the local history without applying it.
    CheckShared { file: PathBuf },
    /// Restore a portable JSON Lines file or reconcile a later revision of the same catalog.
    ImportPortable { file: PathBuf },
}

fn parse_rva(input: &str) -> std::result::Result<u32, String> {
    input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
        .map_or_else(|| input.parse(), |value| u32::from_str_radix(value, 16))
        .map_err(|e| e.to_string())
}

fn location(image_sha256: String, rva: u32) -> Location {
    Location { image_sha256, rva }
}

trait Human {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()>;
}

impl<T: Human> Human for Vec<T> {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()> {
        if self.is_empty() {
            return writeln!(out, "No results.");
        }
        for item in self {
            item.write_human(out)?;
        }
        Ok(())
    }
}

impl Human for Symbol {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "{}  {}  ({}, revision {})",
            self.id,
            self.name.as_deref().unwrap_or("(unnamed)"),
            self.kind,
            self.revision
        )?;
        for alias in &self.aliases {
            writeln!(out, "  Alias  {alias}")?;
        }
        for binding in &self.bindings {
            let loc = &binding.location;
            writeln!(
                out,
                "  {}+0x{:x}  {}",
                loc.image_sha256, loc.rva, binding.method
            )?;
            if let Some(length) = binding.length {
                writeln!(out, "    Length  {length} bytes")?;
            }
            if !binding.evidence.is_empty() && binding.method == "matched" {
                writeln!(out, "    Match evidence  {}", binding.evidence)?;
            }
            for observation in &binding.observations {
                writeln!(out, "    {}  {}", observation.author, observation.text)?;
            }
        }
        for note in &self.notes {
            writeln!(
                out,
                "  Note by {} (revision {})  {}",
                note.author, note.revision, note.text
            )?;
        }
        Ok(())
    }
}

impl Human for Image {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "{}  {}  {}  {}  {}",
            self.sha256, self.name, self.product, self.build, self.variant
        )
    }
}

impl Human for IndexReport {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()> {
        self.image.write_human(out)?;
        writeln!(
            out,
            "{} {} functions with {}. Skipped {}. Cache uses {} bytes. Evicted {} entries.",
            if self.reused { "Reused" } else { "Indexed" },
            self.indexed,
            self.algorithm,
            self.skipped,
            self.cache_bytes,
            self.evicted.len()
        )
    }
}

impl Human for PortableSummary {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "Catalog revision {}, {} records, SHA-256 {}",
            self.revision, self.records, self.sha256
        )
    }
}

impl Human for Candidate {
    fn write_human(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "{}+0x{:x}  {}  {}  ({} supporting references, {} contradictory)",
            self.location.image_sha256,
            self.location.rva,
            self.method,
            if self.strong {
                "strong candidate"
            } else {
                "review required"
            },
            self.agreeing_anchors,
            self.conflicting_anchors
        )
    }
}

fn write_json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

fn report(json: bool, value: &(impl Serialize + Human)) -> Result<()> {
    let mut out = io::stdout().lock();
    if json {
        write_json(&mut out, value)?;
    } else {
        value.write_human(&mut out)?;
    }
    out.flush()?;
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    let json = cli.json;
    let path = cli
        .db
        .as_deref()
        .ok_or_else(|| std::io::Error::other("specify --db <DB>"))?;
    match cli.command {
        Command::Init => {
            Store::open(path)?;
            if json {
                write_json(
                    &mut io::stdout().lock(),
                    &serde_json::json!({"database":path}),
                )?;
            } else {
                println!("Candlekeep catalog ready at {}", path.display());
            }
            Ok(())
        }
        Command::Record { file } => {
            let entries = std::fs::read_to_string(file)?
                .lines()
                .map(serde_json::from_str)
                .collect::<serde_json::Result<Vec<_>>>()?;
            if entries.is_empty() {
                return Err("expected at least one finding".into());
            }
            let saved = Store::open(path)?.record_findings(&entries)?;
            for entry in saved {
                if json {
                    write_json(&mut io::stdout().lock(), &entry)?;
                } else {
                    println!(
                        "{} {} {}",
                        entry.revision, entry.finding.subject, entry.digest
                    );
                }
            }
            Ok(())
        }
        Command::Subjects { query } => {
            let subjects = Store::open_read_only(path)?.subjects(&query)?;
            if json {
                write_json(&mut io::stdout().lock(), &subjects)?;
            } else {
                for subject in subjects {
                    println!("{subject}");
                }
            }
            Ok(())
        }
        Command::Findings { subject } => {
            let history = Store::open_read_only(path)?.findings(&subject)?;
            for entry in history {
                write_json(&mut io::stdout().lock(), &entry)?;
            }
            Ok(())
        }
        Command::Receipt {
            subject,
            key,
            check_private,
        } => {
            let receipt = Store::open_read_only(path)?.receipt(&subject, &key)?;
            if let Some(file) = check_private {
                let body = receipt.private_body(io::BufReader::new(std::fs::File::open(file)?))?;
                return write_json(
                    &mut io::stdout().lock(),
                    &serde_json::json!({
                        "observation_sha256":receipt.observation.digest,
                        "private_receipt_verified":true,
                        "bytes":body.len(),
                    }),
                );
            }
            write_json(&mut io::stdout().lock(), &receipt)
        }
        Command::Images => report(json, &Store::open_read_only(path)?.images()?),
        Command::RegisterImage {
            path: image,
            product,
            build,
            variant,
        } => report(
            json,
            &Store::open(path)?.register_image(&image, &product, &build, &variant)?,
        ),
        Command::Index {
            path: image,
            product,
            build,
            variant,
        } => report(
            json,
            &Store::open_read_only(path)?.index_image(&image, &product, &build, &variant)?,
        ),
        Command::SelectImage { path: image } => {
            report(json, &Store::open_read_only(path)?.select_image(&image)?)
        }
        Command::Symbolize {
            image,
            rva,
            kind,
            name,
            author,
        } => report(
            json,
            &Store::open(path)?.symbolize(
                &location(image, rva),
                &kind,
                name.as_deref(),
                &author,
            )?,
        ),
        Command::At { image, rva } => report(
            json,
            &Store::open_read_only(path)?.at(&location(image, rva))?,
        ),
        Command::Show { id } => report(json, &Store::open_read_only(path)?.show(&id)?),
        Command::Search { query, limit } => {
            report(json, &Store::open_read_only(path)?.search(&query, limit)?)
        }
        Command::Resolve { query, image } => report(
            json,
            &Store::open_read_only(path)?.resolve(&query, image.as_deref())?,
        ),
        Command::Match {
            image,
            rva,
            target,
            local,
        } => {
            let store = Store::open_read_only(path)?;
            for file in local {
                let selected = store.select_image(&file)?;
                let sha = selected.image.sha256;
                if let Some(peer) = &target
                    && !sha.eq_ignore_ascii_case(&image)
                    && !sha.eq_ignore_ascii_case(peer)
                {
                    return Err(io::Error::other(format!(
                        "selected image {sha} is outside the requested comparison"
                    ))
                    .into());
                }
            }
            report(
                json,
                &store.match_location(&location(image, rva), target.as_deref())?,
            )
        }
        Command::Rename {
            id,
            name,
            expect,
            author,
        } => report(
            json,
            &Store::open(path)?.rename(&id, &name, &author, expect)?,
        ),
        Command::Alias { id, name, author } => {
            report(json, &Store::open(path)?.add_alias(&id, &name, &author)?)
        }
        Command::Note { id, text, author } => {
            report(json, &Store::open(path)?.note(&id, &text, &author)?)
        }
        Command::Bind {
            id,
            image,
            rva,
            length,
            evidence,
            author,
        } => report(
            json,
            &Store::open(path)?.bind(&id, &location(image, rva), length, &evidence, &author)?,
        ),
        Command::Unbind {
            id,
            image,
            rva,
            author,
        } => report(
            json,
            &Store::open(path)?.unbind(&id, &location(image, rva), &author)?,
        ),
        Command::Watch {
            mut after,
            once,
            interval_ms,
        } => {
            let db = Store::open_read_only(path)?;
            loop {
                let changes = db.changes_since(after, 1000)?;
                for change in &changes {
                    let mut out = io::stdout().lock();
                    if json {
                        write_json(&mut out, change)?;
                    } else {
                        writeln!(
                            out,
                            "{} {} {} {}",
                            change.revision,
                            change.kind,
                            change.symbol_id.as_deref().unwrap_or("-"),
                            change.author
                        )?;
                    }
                    out.flush()?;
                    after = change.revision;
                }
                if changes.len() == 1000 {
                    continue;
                }
                if once {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(interval_ms));
            }
        }
        Command::Export => {
            let mut out = io::BufWriter::new(io::stdout().lock());
            Store::open_read_only(path)?.export_jsonl(&mut out)?;
            out.flush()?;
            Ok(())
        }
        Command::ExportPortable => {
            let mut out = io::BufWriter::new(io::stdout().lock());
            Store::open_read_only(path)?.export_portable(&mut out)?;
            out.flush()?;
            Ok(())
        }
        Command::CheckShared { file } => {
            let reader = io::BufReader::new(std::fs::File::open(file)?);
            report(json, &Store::open_read_only(path)?.check_shared(reader)?)
        }
        Command::ImportPortable { file } => {
            let reader = io::BufReader::new(std::fs::File::open(file)?);
            report(json, &Store::open(path)?.import_portable(reader)?)
        }
    }
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match run(cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if let Some(io) = error.downcast_ref::<io::Error>()
                && io.kind() == io::ErrorKind::BrokenPipe
            {
                return std::process::ExitCode::SUCCESS;
            }
            if let Some(conflict) = error.downcast_ref::<RenameConflict>() {
                if json {
                    eprintln!(
                        "{}",
                        serde_json::json!({"error":"revision_conflict","current":conflict.current})
                    );
                } else {
                    eprintln!("{conflict}");
                }
                return std::process::ExitCode::from(2);
            }
            if json {
                eprintln!("{}", serde_json::json!({"error":error.to_string()}));
            } else {
                eprintln!("{error}");
            }
            std::process::ExitCode::from(1)
        }
    }
}
