use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs::{File, OpenOptions},
    io::{self, Read},
    ops::Range,
    os::windows::fs::OpenOptionsExt,
};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_SHARE_READ,
    System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess},
};

use super::present_stack::Image;

const STOCK: &str = include_str!("../../game/fixtures/stock-bin-25605617.sha256");
const HEADER_LIMIT: usize = 65536;
const MAX_IMAGE_SIZE: u64 = 256 * 1024 * 1024;

pub(super) const MAX_LENGTH: u32 = 512;

#[derive(Default)]
pub(super) struct Reader(Option<PinnedImage>);

struct PinnedImage {
    _file: File,
    digest: &'static str,
    dos: [u8; 64],
    pe: [u8; 84],
    text: Range<u32>,
}

impl Reader {
    pub(super) fn report(&mut self, image: Image, rva: u32, length: u32) -> String {
        let mut output = format!(
            "executed=read-image\nimage=bg3.exe\nscope=current-process-primary-text\nrva={rva:x}\nlength={length}\nprocess_creation_filetime={}\n",
            image.creation
        );
        match self.read(image, rva, length) {
            Ok((digest, bytes)) => {
                writeln!(output, "observed=readable\nimage_sha256={digest}")
                    .expect("format to string");
                output.push_str("hex=");
                for byte in bytes {
                    write!(output, "{byte:02x}").expect("format to string");
                }
                output.push('\n');
            }
            Err(error) => {
                let message: String = error
                    .to_string()
                    .chars()
                    .take(160)
                    .map(|char| if char.is_control() { ' ' } else { char })
                    .collect();
                writeln!(output, "observed=unavailable\ndiagnostic={message}")
                    .expect("format to string");
            }
        }
        output
    }

    fn read(&mut self, image: Image, rva: u32, length: u32) -> io::Result<(&'static str, Vec<u8>)> {
        if self.0.is_none() {
            // Only a successful pin is retained. A fresh request can retry if the
            // file could not be opened or qualified during the previous request.
            self.0 = Some(PinnedImage::open(image, rva, length)?);
        }
        self.0
            .as_ref()
            .expect("verified stock image is pinned")
            .read(image, rva, length)
    }
}

impl PinnedImage {
    fn open(image: Image, rva: u32, length: u32) -> io::Result<Self> {
        let digest = STOCK
            .lines()
            .find_map(|line| line.strip_suffix(" bg3.exe"))
            .ok_or_else(|| io::Error::other("No stock Vulkan image pin"))?;
        let path = std::env::current_exe()?;
        if path.file_name().and_then(|name| name.to_str()) != Some("bg3.exe") {
            return Err(io::Error::other("Unexpected primary image name"));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)?;
        if file.metadata()?.len() > MAX_IMAGE_SIZE {
            return Err(io::Error::other("Primary image exceeds read limit"));
        }
        let mut header = Vec::new();
        (&mut file)
            .take(HEADER_LIMIT as u64)
            .read_to_end(&mut header)?;
        let text = text_range(&header, image.size)
            .ok_or_else(|| io::Error::other("Primary .text section is unavailable"))?;
        require_range(&text, rva, length)?;
        let mut hash = Sha256::new();
        hash.update(&header);
        io::copy(&mut file, &mut hash)?;
        if format!("{:x}", hash.finalize()) != digest {
            return Err(io::Error::other(
                "Primary image differs from the stock Vulkan build",
            ));
        }
        let dos = header[..64].try_into().expect("validated DOS header");
        let pe_offset = pe_offset(&dos);
        let pe = header[pe_offset..pe_offset + 84]
            .try_into()
            .expect("validated PE header");
        Ok(Self {
            _file: file,
            digest,
            dos,
            pe,
            text,
        })
    }

    fn read(&self, image: Image, rva: u32, length: u32) -> io::Result<(&'static str, Vec<u8>)> {
        require_range(&self.text, rva, length)?;
        let mut loaded_header = [0; 64];
        read_local(image.base, &mut loaded_header)?;
        if loaded_header != self.dos {
            return Err(io::Error::other(
                "Loaded DOS header differs from the stock file",
            ));
        }
        let mut loaded_pe = [0; 84];
        let pe_address = image
            .base
            .checked_add(pe_offset(&self.dos))
            .ok_or_else(|| io::Error::other("PE header address overflow"))?;
        read_local(pe_address, &mut loaded_pe)?;
        validate_loaded_pe(&loaded_pe, &self.pe, image.entry_rva, image.size)?;
        let mut bytes = vec![0; length as usize];
        let address = image
            .base
            .checked_add(rva as usize)
            .ok_or_else(|| io::Error::other("Address overflow"))?;
        read_local(address, &mut bytes)?;
        Ok((self.digest, bytes))
    }
}

fn pe_offset(dos: &[u8; 64]) -> usize {
    u32::from_le_bytes(dos[60..64].try_into().expect("DOS header")) as usize
}

fn validate_loaded_pe(
    loaded: &[u8; 84],
    disk: &[u8],
    entry_rva: usize,
    size: usize,
) -> io::Result<()> {
    // Compare stable PE metadata instead of the raw optional-header span,
    // which also includes the preferred ImageBase and unrelated fields.
    for (field, range) in [
        ("signature-and-machine", 0..6),
        ("timestamp", 8..12),
        ("optional-magic", 24..26),
        ("entry-rva", 40..44),
        ("image-size", 80..84),
    ] {
        if loaded[range.clone()] != disk[range.clone()] {
            return Err(io::Error::other(format!(
                "Loaded PE {field} differs from the stock file"
            )));
        }
    }
    let value =
        |at| u32::from_le_bytes(loaded[at..at + 4].try_into().expect("fixed PE field")) as usize;
    if value(40) != entry_rva || value(80) != size || entry_rva == 0 {
        return Err(io::Error::other(
            "Loaded PE size or entry point disagrees with loader metadata",
        ));
    }
    Ok(())
}

fn read_local(address: usize, buffer: &mut [u8]) -> io::Result<()> {
    let mut count = 0;
    // The pseudohandle addresses this process. The checked image range is
    // passed to Windows as an address and is never dereferenced by Rust.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as _,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut count,
        )
    } != 0;
    if !ok {
        return Err(io::Error::last_os_error());
    }
    if count != buffer.len() {
        return Err(io::Error::other("Incomplete local image read"));
    }
    Ok(())
}

fn require_range(text: &Range<u32>, rva: u32, length: u32) -> io::Result<()> {
    if !(1..=MAX_LENGTH).contains(&length)
        || rva < text.start
        || rva.checked_add(length).is_none_or(|end| end > text.end)
    {
        return Err(io::Error::other(
            "Requested range does not fit the primary .text section",
        ));
    }
    Ok(())
}

fn text_range(data: &[u8], image_size: usize) -> Option<Range<u32>> {
    if data.get(..2)? != b"MZ" {
        return None;
    }
    let word = |at| Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?));
    let dword = |at| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let pe = dword(60)? as usize;
    if !(64..=HEADER_LIMIT - 84).contains(&pe) || data.get(pe..pe + 6)? != b"PE\0\0\x64\x86" {
        return None;
    }
    let optional_size = usize::from(word(pe + 20)?);
    if optional_size < 60 || word(pe + 24)? != 0x20b || dword(pe + 80)? as usize != image_size {
        return None;
    }
    let section_start = pe + 24 + optional_size;
    let count = usize::from(word(pe + 6)?);
    let sections = data
        .get(section_start..section_start + count * 40)?
        .as_chunks::<40>()
        .0
        .iter();
    let mut text = sections.clone().filter(|row| &row[..8] == b".text\0\0\0");
    let row = text.next()?;
    if row[39] & 0xa0 != 0x20 || text.next().is_some() {
        return None;
    }
    let bounds = |row: &[u8]| {
        let field = |at| u32::from_le_bytes(row[at..at + 4].try_into().expect("section field"));
        let start = field(12);
        Some(start..start.checked_add(field(8))?)
    };
    let extent = bounds(row)?;
    if extent.is_empty() || extent.end as usize > image_size {
        return None;
    }
    for other in sections.filter(|other| &other[..8] != b".text\0\0\0") {
        let other = bounds(other)?;
        if !other.is_empty() && other.start < extent.end && extent.start < other.end {
            return None;
        }
    }
    Some(extent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_text_extent_and_reads_exact_local_bytes() -> io::Result<()> {
        let mut header = [0u8; 208];
        header[..2].copy_from_slice(b"MZ");
        header[60..64].copy_from_slice(&64u32.to_le_bytes());
        header[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        header[70..72].copy_from_slice(&1u16.to_le_bytes());
        header[84..86].copy_from_slice(&80u16.to_le_bytes());
        header[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        header[144..148].copy_from_slice(&0x4000u32.to_le_bytes());
        header[168..176].copy_from_slice(b".text\0\0\0");
        header[176..180].copy_from_slice(&0x200u32.to_le_bytes());
        header[180..184].copy_from_slice(&0x1000u32.to_le_bytes());
        header[207] = 0x60;
        let text = text_range(&header, 0x4000).expect("valid text section");
        assert!(require_range(&text, 0x1100, 256).is_ok());
        assert!(require_range(&text, 0x1101, 256).is_err());
        assert!(require_range(&text, 0x1000, 513).is_err());
        assert!(text_range(&header, 0x5000).is_none());
        header[207] |= 0x80;
        assert!(text_range(&header, 0x4000).is_none());
        let mut out = [0; 8];
        read_local(header[168..].as_ptr() as usize, &mut out)?;
        assert_eq!(&out, b".text\0\0\0");
        Ok(())
    }

    #[test]
    fn checks_stable_pe_metadata_across_relocation() -> io::Result<()> {
        let mut disk = [0; 84];
        disk[40..44].copy_from_slice(&0x1200u32.to_le_bytes());
        disk[80..84].copy_from_slice(&0x4000u32.to_le_bytes());
        let mut loaded = disk;
        loaded[48..56].copy_from_slice(&0x140000000u64.to_le_bytes());
        validate_loaded_pe(&loaded, &disk, 0x1200, 0x4000)?;
        assert!(validate_loaded_pe(&loaded, &disk, 0x1100, 0x4000).is_err());
        loaded[8] = 1;
        assert!(validate_loaded_pe(&loaded, &disk, 0x1200, 0x4000).is_err());
        Ok(())
    }
}
