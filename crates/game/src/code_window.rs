use std::{
    io::{self, Write},
    path::Path,
    process::Command,
};

use crate::{
    loader_identity::preferred_text_address,
    profile_shot::{pin, pin_profile, verify_image},
};

const STOCK: &str = include_str!("../../session/fixtures/stock-bin-27290467.sha256");

fn parse_card(card: &str) -> io::Result<(&str, u32)> {
    let invalid = || io::Error::other("Expected a sampled-frame card ID");
    let (digest, rva) = card
        .strip_prefix("sampled-frame.")
        .and_then(|value| value.split_once('.'))
        .ok_or_else(invalid)?;
    if digest.len() != 64
        || rva.len() != 8
        || !digest
            .bytes()
            .chain(rva.bytes())
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid());
    }
    Ok((digest, u32::from_str_radix(rva, 16).map_err(|_| invalid())?))
}

pub fn print_code_window(
    profile: &Path,
    renderer: &str,
    card: &str,
    length: u32,
    objdump: &Path,
) -> io::Result<()> {
    let image = match renderer {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Err(io::Error::other("Expected renderer dx11 or vulkan")),
    };
    if !(1..=4096).contains(&length) {
        return Err(io::Error::other("Expected 1–4096 bytes"));
    }
    if !objdump.is_absolute()
        || objdump
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.eq_ignore_ascii_case("objdump.exe"))
        || !objdump.is_file()
    {
        return Err(io::Error::other(
            "Expected an absolute path to GNU objdump.exe",
        ));
    }
    let (card_digest, rva) = parse_card(card)?;
    if !STOCK
        .lines()
        .any(|line| line.split_once(' ') == Some((card_digest, image)))
    {
        return Err(io::Error::other(
            "Card does not target the stock primary renderer",
        ));
    }
    let (profile, held) = pin_profile(profile)?;
    let path = profile.join("Game/bin").join(image);
    let (_, digest, _held) = verify_image(&profile, held, &path)?;
    if digest != card_digest {
        return Err(io::Error::other(
            "Card build disagrees with the pinned renderer",
        ));
    }
    let start = preferred_text_address(pin(&path, false)?, rva, length)?;
    let stop = start
        .checked_add(u64::from(length))
        .ok_or_else(|| io::Error::other("Code window overflows preferred address"))?;
    let report = Command::new(objdump)
        .args(["-d", "-j", ".text", "-M", "intel"])
        .arg(format!("--start-address=0x{start:x}"))
        .arg(format!("--stop-address=0x{stop:x}"))
        .arg("--")
        .arg(&path)
        .output()?;
    if !report.status.success() {
        let stderr = String::from_utf8_lossy(&report.stderr);
        return Err(io::Error::other(format!(
            "GNU objdump exited {}: {}",
            report.status,
            stderr.chars().take(512).collect::<String>().trim()
        )));
    }
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "schema=gatekit-code-window-v1\nrenderer={renderer}\nimage={image}\nimage_sha256={digest}\ncard={card}\nsection=.text\nrva=0x{rva:x}\nlength={length}\npreferred_va_start=0x{start:x}\npreferred_va_end_exclusive=0x{stop:x}\n"
    )?;
    output.write_all(&report.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_canonical_frame_cards() -> io::Result<()> {
        let digest = "a".repeat(64);
        let canonical = format!("sampled-frame.{digest}.02109e40");
        assert_eq!(parse_card(&canonical)?, (digest.as_str(), 0x2109e40));
        assert!(parse_card(&canonical.replace("02109e40", "0x2109e40")).is_err());
        assert!(parse_card(&canonical.replace("sampled-frame", "arbitrary-address")).is_err());
        Ok(())
    }
}
