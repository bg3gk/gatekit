use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{self, Command},
    time::{SystemTime, UNIX_EPOCH},
};

// These identities qualify saved receipts only. Live reads are pinned by
// the producing session and its renderer.
const STOCK: &[(&str, &str)] = &[
    (
        "25605617",
        include_str!("../../fixtures/stock-bin-25605617.sha256"),
    ),
    (
        "27290467",
        include_str!("../../../session/fixtures/stock-bin-27290467.sha256"),
    ),
];

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [mode, receipt, objdump] = args.as_slice()
        && mode == "--live"
    {
        return print_live_window(Path::new(receipt), Path::new(objdump), false);
    }
    if let [mode, receipt, output] = args.as_slice()
        && mode == "--raw"
    {
        return print_live_window(Path::new(receipt), Path::new(output), true);
    }
    if let [mode, receipt, card, output] = args.as_slice()
        && mode == "--raw-range"
    {
        let mut text = String::new();
        if fs::File::open(receipt)?
            .take(65537)
            .read_to_string(&mut text)?
            > 65536
        {
            return Err(io::Error::other("Image range report exceeds 64 KiB"));
        }
        let card = card
            .to_str()
            .ok_or_else(|| io::Error::other("Invalid card spelling"))?;
        let bytes = gatekit_game::captured_primary_text(&text, card)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        println!(
            "source=captured-external-readonly-bytes\nreceipt_sha256={:x}\nbytes_sha256={:x}\ncard={card}\nlength={}\ninstruction_boundary=unqualified",
            Sha256::digest(text.as_bytes()),
            Sha256::digest(&bytes),
            bytes.len()
        );
        return Ok(());
    }
    let [profile, renderer, card, length, objdump] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected PROFILE RENDERER CARD LENGTH OBJDUMP, --live RECEIPT OBJDUMP, --raw RECEIPT NEW_BINARY or --raw-range RECEIPT CARD NEW_BINARY",
        ));
    };
    let renderer = renderer
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid renderer"))?;
    let card = card
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid card"))?;
    let length = length
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid length"))?
        .parse()
        .map_err(io::Error::other)?;
    gatekit_game::print_code_window(
        Path::new(profile),
        renderer,
        card,
        length,
        Path::new(objdump),
    )
}

fn print_live_window(path: &Path, tool_or_output: &Path, export_raw: bool) -> io::Result<()> {
    const RECEIPT_LIMIT: u64 = 4096;
    let mut raw = Vec::new();
    fs::File::open(path)?
        .take(RECEIPT_LIMIT + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > RECEIPT_LIMIT {
        return Err(io::Error::other("Receipt exceeds 4096 bytes"));
    }
    let receipt = std::str::from_utf8(&raw).map_err(io::Error::other)?;
    let mut fields = BTreeMap::new();
    for line in receipt.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| io::Error::other("Invalid receipt row"))?;
        if key.is_empty() || value.is_empty() || fields.insert(key, value).is_some() {
            return Err(io::Error::other("Empty or repeated receipt field"));
        }
    }
    let (source, required): (_, &[_]) = match fields.get("schema").copied() {
        Some("gatekit-status-v1") => (
            "captured-live-bytes",
            &[
                ("accepted", "true"),
                ("executed", "read-image"),
                ("observed", "readable"),
                ("scope", "current-process-primary-text"),
                ("image", "bg3.exe"),
            ],
        ),
        Some("gatekit-external-code-observation-v1") => (
            "captured-external-readonly-bytes",
            &[
                ("observation", "external-readonly-primary-text"),
                ("image", "bg3_dx11.exe"),
                ("renderer", "dx11"),
                ("record_complete", "true"),
            ],
        ),
        _ => return Err(io::Error::other("Unrecognized live code receipt schema")),
    };
    for (field, expected) in required {
        if fields.get(field) != Some(expected) {
            return Err(io::Error::other(format!(
                "Receipt has an unexpected {field}"
            )));
        }
    }
    let image = fields["image"];
    let renderer = match image {
        "bg3.exe" => "vulkan",
        "bg3_dx11.exe" => "dx11",
        _ => return Err(io::Error::other("Unsupported primary image")),
    };
    let digest = fields.get("image_sha256").copied().unwrap_or_default();
    let build = STOCK
        .iter()
        .find_map(|(build, stock)| {
            stock
                .lines()
                .any(|line| line.split_once(' ') == Some((digest, image)))
                .then_some(*build)
        })
        .ok_or_else(|| io::Error::other("Receipt does not identify the exact stock image"))?;
    if fields
        .get("renderer")
        .is_some_and(|&value| value != renderer)
        || fields.get("build").is_some_and(|&value| value != build)
        || fields
            .get("record_outcome")
            .is_some_and(|&value| value != "success")
        || fields
            .get("record_complete")
            .is_some_and(|&value| value != "true")
    {
        return Err(io::Error::other(
            "Receipt scope or completion disagrees with the captured image",
        ));
    }
    let rva = fields
        .get("rva")
        .and_then(|text| u32::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16).ok())
        .ok_or_else(|| io::Error::other("Invalid receipt RVA"))?;
    let length = usize::try_from(positive_integer(&fields, "length")?).map_err(io::Error::other)?;
    if length > 512 || rva.checked_add(length as u32).is_none() {
        return Err(io::Error::other("Invalid receipt extent"));
    }
    let card = format!("sampled-frame.{digest}.{rva:08x}");
    if fields.get("card").copied() != Some(card.as_str()) {
        return Err(io::Error::other("Receipt card disagrees with image or RVA"));
    }
    let reference = if source == "captured-live-bytes" {
        let request = fields.get("request").copied().unwrap_or_default();
        if request.len() != 32 || !request.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(io::Error::other("Invalid receipt request ID"));
        }
        format!("request={request}")
    } else {
        let session = fields
            .get("session")
            .copied()
            .filter(|value| {
                value.starts_with("gatekit-run-")
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            .ok_or_else(|| io::Error::other("Invalid DX11 session label"))?;
        format!("session={session}")
    };
    let pid = positive_integer(&fields, "pid")?;
    if pid > u32::MAX as u64 {
        return Err(io::Error::other("Receipt PID exceeds Windows u32"));
    }
    let process_creation = positive_integer(&fields, "process_creation_filetime")?;
    let encoded = fields.get("hex").copied().unwrap_or_default();
    if encoded.len() != 2 * length || !encoded.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other(
            "Receipt bytes do not match the bounded extent",
        ));
    }
    let bytes = (0..encoded.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&encoded[index..index + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    if export_raw {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(tool_or_output)?;
        output.write_all(&bytes)?;
        output.sync_all()?;
        println!(
            "source={source}\nreceipt_sha256={:x}\nbytes_sha256={:x}",
            Sha256::digest(&raw),
            Sha256::digest(&bytes)
        );
        println!("{reference}\npid={pid}\nprocess_creation_filetime={process_creation}");
        println!(
            "build={build}\nrenderer={renderer}\nimage={image}\nimage_sha256={digest}\ncard={card}\nrva={rva:#x}\nlength={length}\ninstruction_boundary=unqualified"
        );
        return Ok(());
    }
    let objdump = tool_or_output;
    if !objdump.is_absolute() || !objdump.is_file() {
        return Err(io::Error::other("Supply the absolute path to GNU objdump"));
    }
    let tool = Command::new(objdump).arg("--version").output()?;
    if !tool.status.success() || !tool.stdout.starts_with(b"GNU objdump ") {
        return Err(io::Error::other(
            "Disassembler did not identify itself as GNU objdump",
        ));
    }

    let temp = OwnedInput::create(path, &bytes)?;
    let decoded = Command::new(objdump)
        .args(["-D", "-b", "binary", "-m", "i386:x86-64"])
        .arg(format!("--adjust-vma={rva:#x}"))
        .arg(&temp.0)
        .output()?;
    if !decoded.status.success() {
        return Err(io::Error::other(format!(
            "objdump failed: {}",
            String::from_utf8_lossy(&decoded.stderr)
        )));
    }
    let assembly = String::from_utf8(decoded.stdout).map_err(io::Error::other)?;
    let (_, instructions) = assembly
        .split_once("Disassembly of section .data:")
        .ok_or_else(|| io::Error::other("objdump did not decode the raw .data section"))?;
    println!("source={source}");
    println!("receipt_sha256={:x}", Sha256::digest(&raw));
    println!("{reference}\npid={pid}\nprocess_creation_filetime={process_creation}");
    println!(
        "build={build}\nrenderer={renderer}\nimage={image}\nimage_sha256={digest}\ncard={card}"
    );
    println!("rva={rva:#x}\nlength={length}\nhex={encoded}");
    println!("instruction_boundary=unqualified");
    println!("Disassembly of captured bytes:{instructions}");
    Ok(())
}

fn positive_integer(fields: &BTreeMap<&str, &str>, name: &str) -> io::Result<u64> {
    fields
        .get(name)
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|value| *value != 0)
        .ok_or_else(|| io::Error::other(format!("Invalid receipt {name}")))
}

struct OwnedInput(PathBuf);

impl OwnedInput {
    fn create(receipt: &Path, bytes: &[u8]) -> io::Result<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let path = receipt.with_file_name(format!(
            "gatekit-code-window-{}-{}.bin",
            process::id(),
            now.as_nanos()
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let input = Self(path);
        let result = file.write_all(bytes);
        drop(file);
        result?;
        Ok(input)
    }
}

impl Drop for OwnedInput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_code_requires_exact_build_renderer_address_and_lifetime() -> io::Result<()> {
        let base = env::current_exe()?.with_file_name(format!("receipt-test-{}", process::id()));
        fs::create_dir(&base)?;
        let input = base.join("receipt.txt");
        let output = base.join("output.bin");
        for &(build, stock) in STOCK {
            for image in ["bg3.exe", "bg3_dx11.exe"] {
                let digest = stock
                    .lines()
                    .find_map(|s| s.strip_suffix(&format!(" {image}")))
                    .unwrap();
                let header = if image == "bg3.exe" {
                    "schema=gatekit-status-v1\naccepted=true\nrequest=1234567890abcdef1234567890abcdef\nexecuted=read-image\nobserved=readable\nscope=current-process-primary-text"
                } else {
                    "schema=gatekit-external-code-observation-v1\nobservation=external-readonly-primary-text\nrenderer=dx11\nsession=gatekit-run-test\nrecord_outcome=success\nrecord_complete=true"
                };
                let source = format!(
                    "{header}\nimage={image}\npid=123\nprocess_creation_filetime=134403371223719169\nimage_sha256={digest}\nrva=2109030\nlength=2\nhex=4883\ncard=sampled-frame.{digest}.02109030\n"
                );
                fs::write(&input, &source)?;
                print_live_window(&input, &output, true)?;
                assert_eq!(fs::read(&output)?, [0x48, 0x83]);
                assert!(print_live_window(&input, &output, true).is_err());
                fs::remove_file(&output)?;
                for bad in [
                    source.replace(digest, &"0".repeat(64)),
                    source.replace("02109030", "02109031"),
                    source.replace(
                        image,
                        if image == "bg3.exe" {
                            "bg3_dx11.exe"
                        } else {
                            "bg3.exe"
                        },
                    ),
                    source.replace("134403371223719169", "0"),
                    source.replace("4883", "48"),
                    format!("{source}build={build}1\n"),
                    format!("{source}pid=123\n"),
                    format!("{source}record_outcome=error\n"),
                    format!("{source}record_complete=false\n"),
                ] {
                    fs::write(&input, bad)?;
                    assert!(print_live_window(&input, &output, true).is_err());
                    assert!(!output.try_exists()?);
                }
            }
        }
        fs::remove_file(input)?;
        fs::remove_dir(base)?;
        Ok(())
    }
}
