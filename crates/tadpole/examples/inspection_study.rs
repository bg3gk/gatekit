//! Reproduce output sizes and per-stage latencies using the public Rust API.
//! Run beside the matching Tadpole executable and its packaged tools.
use clap::Parser;
use gatekit_tadpole::{Result, inspect, protocol::Session};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, time::Instant};

#[derive(Parser)]
struct Options {
    #[arg(long)]
    image: PathBuf,
    #[arg(long)]
    catalog: PathBuf,
    #[arg(long)]
    project_dir: PathBuf,
    #[arg(long, default_value_t = 3, value_parser=clap::value_parser!(u32).range(1..=20))]
    repeats: u32,
    /// Function start RVAs, decimal or 0x-prefixed.
    #[arg(required = true)]
    rvas: Vec<String>,
}

fn measure(text: &str) -> Value {
    json!({"bytes":text.len(),"lines":text.lines().count(),"sha256":format!("{:x}",Sha256::digest(text.as_bytes()))})
}

fn main() -> Result<()> {
    let options = Options::parse();
    let mut plain = Session::default();
    let mut named = Session::default();
    named.execute(json!({"op":"candlekeep_open","path":options.catalog}))?;
    for trial in 0..options.repeats {
        for (index, rva) in options.rvas.iter().enumerate() {
            let mut request = json!({"op":"inspect_file","path":options.image,
                "project_dir":options.project_dir,"rva":rva,"code":false});
            let quick = plain.execute(request.clone())?;
            let mut order = [false, true];
            if !(index + trial as usize).is_multiple_of(2) {
                order.reverse();
            }
            let mut reports = json!({});
            for annotate in order {
                request["code"] = true.into();
                request["xrefs"] = annotate.into();
                let session = if annotate { &mut named } else { &mut plain };
                let start = Instant::now();
                let value = session.execute(request.clone())?;
                let wall = start.elapsed().as_micros();
                for key in [
                    "hex", "sha256", "assembly", "accesses", "calls", "size", "rva",
                ] {
                    if value[key] != quick[key] {
                        return Err(format!("Image or decoder changed at {rva} ({key})").into());
                    }
                }
                let Some(code) = value["code"].as_str() else {
                    return Err(format!("No code for {rva}. {}", value["warnings"]).into());
                };
                if annotate
                    && (!value["candlekeep"]["catalog_revision"].is_i64()
                        || value["candlekeep"]["image_sha256"] != quick["sha256"]
                        || value["candlekeep"]["entry_rva"] != quick["rva"])
                {
                    return Err(format!("Missing catalog snapshot for {rva}").into());
                }
                let header = value["candlekeep"]["header_bytes"]
                    .as_u64()
                    .unwrap_or_default() as usize;
                let body = code.get(header..).ok_or("Invalid header size")?;
                let mut views = json!({});
                for view in ["code", "asm", "rust", "fields", "report"] {
                    let text = inspect::render(&value, view)?;
                    views[view] = measure(&text);
                }
                let named_symbols = value["candlekeep"]["symbols"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|s| s["status"] == "named")
                    .collect::<Vec<_>>();
                let replacements: usize = named_symbols
                    .iter()
                    .filter_map(|s| s["originals"].as_array())
                    .map(Vec::len)
                    .sum();
                reports[if annotate { "catalog" } else { "plain" }] = json!({
                    "views":views, "json_bytes":serde_json::to_vec(&value)?.len(),
                    "body":measure(body), "notes_bytes":header,
                    "named":named_symbols.len(), "replacements":replacements,
                    "xref_count":value["xrefs"]["hits"].as_array().map(Vec::len),
                    "xref_truncated":value["xrefs"]["truncated"], "timing_us":value["timing_us"],
                    "request_us":wall, "reuse":value["reused_project"],"warnings":value["warnings"]
                });
            }
            println!(
                "{}",
                json!({"trial":trial,"rva":rva,"sha256":quick["sha256"],
                "bytes":quick["size"],"instructions":measure(quick["assembly"].as_str().unwrap()),
                "accesses":quick["accesses"].as_array().unwrap().len(),
                "calls":quick["calls"].as_array().unwrap().len(),
                "quick_us":quick["timing_us"]["total"],"catalog_first":order[0],"views":reports})
            );
        }
    }
    Ok(())
}
