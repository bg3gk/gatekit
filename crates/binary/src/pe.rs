//! Bounded, seek-based AMD64 PE analysis. RVA and raw file offsets remain distinct.
use crate::{Result, error};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};
#[derive(Clone, Serialize)]
pub struct Section {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}
#[derive(Clone, Copy, Serialize)]
pub struct Directory {
    pub address: u32,
    pub size: u32,
    pub address_kind: &'static str,
}
#[derive(Serialize)]
pub struct PeInfo {
    pub image_base: u64,
    pub image_size: u32,
    pub headers_size: u32,
    pub file_size: u64,
    pub sections: Vec<Section>,
    pub directories: Vec<Directory>,
}
pub struct PeFile<R = File> {
    file: R,
    byte_cache: Option<(u64, Vec<u8>)>,
    pub info: PeInfo,
}
fn u16_at(b: &[u8], i: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        b.get(i..i + 2)
            .ok_or_else(|| error("truncated PE u16"))?
            .try_into()
            .unwrap(),
    ))
}
fn u32_at(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(i..i + 4)
            .ok_or_else(|| error("truncated PE u32"))?
            .try_into()
            .unwrap(),
    ))
}
fn u64_at(b: &[u8], i: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(
        b.get(i..i + 8)
            .ok_or_else(|| error("truncated PE u64"))?
            .try_into()
            .unwrap(),
    ))
}
impl PeFile {
    pub fn open(path: &Path) -> Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        Self::from_reader(options.open(path)?)
    }
}
impl<R: Read + Seek> PeFile<R> {
    /// Hash the same open image handle used for parsing.
    pub fn sha256(&mut self) -> Result<String> {
        use sha2::{Digest, Sha256};
        self.file.seek(SeekFrom::Start(0))?;
        let mut hash = Sha256::new();
        std::io::copy(&mut self.file, &mut hash)?;
        Ok(format!("{:x}", hash.finalize()))
    }

    pub fn from_reader(mut file: R) -> Result<Self> {
        let file_size = file.seek(SeekFrom::End(0))?;
        file.rewind()?;
        let mut dos = [0; 64];
        file.read_exact(&mut dos)?;
        if &dos[..2] != b"MZ" {
            return Err(error("not a DOS/PE image"));
        }
        let nt = u32_at(&dos, 0x3c)? as u64;
        if nt > 16 * 1024 * 1024 {
            return Err(error("PE header offset exceeds 16 MiB"));
        }
        file.seek(SeekFrom::Start(nt))?;
        let mut header = [0; 24];
        file.read_exact(&mut header)?;
        if &header[..4] != b"PE\0\0" || u16_at(&header, 4)? != 0x8664 {
            return Err(error("expected AMD64 PE image"));
        }
        let count = u16_at(&header, 6)? as usize;
        let optional_size = u16_at(&header, 20)? as usize;
        if count == 0 || count > 96 || !(112..=4096).contains(&optional_size) {
            return Err(error("unsupported PE header/section count"));
        }
        let mut optional = vec![0; optional_size];
        file.read_exact(&mut optional)?;
        if u16_at(&optional, 0)? != 0x20b {
            return Err(error("expected PE32+ optional header"));
        }
        let image_base = u64_at(&optional, 24)?;
        let image_size = u32_at(&optional, 56)?;
        let headers_size = u32_at(&optional, 60)?;
        if image_size == 0
            || headers_size as u64 > file_size
            || image_base.checked_add(image_size as u64).is_none()
        {
            return Err(error("invalid PE image/header extent"));
        }
        let directory_count = u32_at(&optional, 108)? as usize;
        if directory_count > (optional_size - 112) / 8 {
            return Err(error("data directories exceed optional header"));
        }
        let mut directories = vec![];
        for i in 0..directory_count {
            directories.push(Directory {
                address: u32_at(&optional, 112 + i * 8)?,
                address_kind: if i == 4 { "file_offset" } else { "rva" },
                size: u32_at(&optional, 116 + i * 8)?,
            });
        }
        let mut sections = vec![];
        for _ in 0..count {
            let mut b = [0; 40];
            file.read_exact(&mut b)?;
            let name = String::from_utf8_lossy(b[..8].split(|b| *b == 0).next().unwrap_or(&[]))
                .into_owned();
            let section = Section {
                name,
                rva: u32_at(&b, 12)?,
                virtual_size: u32_at(&b, 8)?,
                raw_offset: u32_at(&b, 20)?,
                raw_size: u32_at(&b, 16)?,
                characteristics: u32_at(&b, 36)?,
            };
            if section.raw_offset as u64 + section.raw_size as u64 > file_size
                || section.rva as u64 + section.virtual_size.max(section.raw_size) as u64
                    > image_size as u64
            {
                return Err(error("section exceeds file/image extent"));
            }
            sections.push(section);
        }
        Ok(Self {
            file,
            byte_cache: None,
            info: PeInfo {
                image_base,
                image_size,
                headers_size,
                file_size,
                sections,
                directories,
            },
        })
    }
    pub fn raw_span(&self, rva: u64) -> Result<(u64, u64)> {
        if rva >= self.info.image_size as u64 {
            return Err(error("RVA outside image"));
        }
        if rva < self.info.headers_size as u64 {
            return Ok((rva, self.info.headers_size as u64 - rva));
        }
        let matching: Vec<_> = self
            .info
            .sections
            .iter()
            .filter(|s| {
                rva >= s.rva as u64
                    && rva - (s.rva as u64) < (s.virtual_size.max(s.raw_size) as u64)
            })
            .collect();
        if matching.len() != 1 {
            return Err(error("RVA is unmapped or sections overlap"));
        }
        let section = matching[0];
        let delta = rva - section.rva as u64;
        if delta >= section.raw_size as u64 {
            return Err(error(
                "RVA is in zero-filled virtual data, without file bytes",
            ));
        }
        Ok((
            section.raw_offset as u64 + delta,
            section.raw_size as u64 - delta,
        ))
    }
    pub fn read_rva(&mut self, rva: u64, size: usize) -> Result<Vec<u8>> {
        if size > 64 * 1024 * 1024 {
            return Err(error("file read exceeds 64 MiB"));
        }
        if size == 0 {
            return Ok(vec![]);
        }
        let (offset, remaining) = self.raw_span(rva)?;
        if size as u64 > remaining {
            return Err(error("RVA read crosses raw-backed region"));
        }
        if size <= 4096 && offset / 4096 == (offset + size as u64 - 1) / 4096 {
            let page = offset / 4096 * 4096;
            let index = (offset - page) as usize;
            if let Some((cached, bytes)) = &self.byte_cache
                && *cached == page
            {
                return Ok(bytes[index..index + size].to_vec());
            }
            let mut bytes = vec![0; (self.info.file_size - page).min(4096) as usize];
            self.file.seek(SeekFrom::Start(page))?;
            self.file.read_exact(&mut bytes)?;
            let result = bytes[index..index + size].to_vec();
            self.byte_cache = Some((page, bytes));
            return Ok(result);
        }
        self.file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; size];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    fn string(&mut self, rva: u64) -> Result<String> {
        let (_, remaining) = self.raw_span(rva)?;
        let bytes = self.read_rva(rva, remaining.min(4096) as usize)?;
        let end = bytes
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| error("unterminated PE string (limit 4096)"))?;
        Ok(String::from_utf8_lossy(&bytes[..end]).into_owned())
    }
    fn directory(&self, index: usize) -> Directory {
        self.info
            .directories
            .get(index)
            .copied()
            .unwrap_or(Directory {
                address: 0,
                size: 0,
                address_kind: "rva",
            })
    }
    pub fn function_at(&mut self, rva: u64) -> Result<DiskFunction> {
        if self.directory(3).size == 0 {
            return Err(error("no exception directory"));
        }
        self.function_overlapping(rva..rva.saturating_add(1))?
            .ok_or_else(|| error("RVA has no runtime-function record"))
    }
    /// Find the first runtime-function record intersecting a half-open RVA range.
    /// A gap in the exception directory does not establish instruction boundaries.
    pub fn function_overlapping(
        &mut self,
        range: std::ops::Range<u64>,
    ) -> Result<Option<DiskFunction>> {
        if range.is_empty() || range.end > u64::from(self.info.image_size) {
            return Err(error("invalid function search range"));
        }
        let directory = self.directory(3);
        if directory.size == 0 {
            return Ok(None);
        }
        let entries = self.read_rva(directory.address as u64, directory.size as usize)?;
        let (records, remainder) = entries.as_chunks::<12>();
        for entry in records {
            let begin = u32_at(entry, 0)?;
            let end = u32_at(entry, 4)?;
            if u64::from(begin) < range.end && range.start < u64::from(end) {
                if begin >= end || end > self.info.image_size {
                    return Err(error("invalid runtime-function bounds"));
                }
                let (raw_offset, _) = self.raw_span(begin as u64)?;
                return Ok(Some(DiskFunction {
                    begin_rva: begin,
                    end_rva: end,
                    unwind_rva: u32_at(entry, 8)?,
                    raw_offset,
                    decompiler_address: self.info.image_base + begin as u64,
                    provenance: "disk PE exception directory; funclets may be separate; leaf/dynamic functions may be absent",
                }));
            }
        }
        if !remainder.is_empty() {
            return Err(error("truncated runtime-function record"));
        }
        Ok(None)
    }
    pub fn imports(&mut self) -> Result<Vec<Import>> {
        let dir = self.directory(1);
        if dir.address == 0 || dir.size == 0 {
            return Ok(vec![]);
        }
        let mut result = vec![];
        for descriptor in 0..(dir.size as usize / 20).min(4096) {
            let b = self.read_rva(dir.address as u64 + (descriptor * 20) as u64, 20)?;
            if b.iter().all(|v| *v == 0) {
                return Ok(result);
            }
            let original = u32_at(&b, 0)?;
            let iat = u32_at(&b, 16)?;
            let table = if original == 0 { iat } else { original };
            let dll = self.string(u32_at(&b, 12)? as u64)?;
            let mut terminated = false;
            for index in 0..1_000_000u64 {
                let raw = self.read_rva(table as u64 + index * 8, 8)?;
                let value = u64_at(&raw, 0)?;
                if value == 0 {
                    terminated = true;
                    break;
                }
                let (name, ordinal) = if value & (1 << 63) != 0 {
                    (None, Some((value & 0xffff) as u16))
                } else {
                    if value > u32::MAX as u64 {
                        return Err(error(
                            "import name RVA exceeds u32; bound-only IAT unsupported",
                        ));
                    }
                    (
                        Some(
                            self.string(
                                value
                                    .checked_add(2)
                                    .ok_or_else(|| error("import RVA overflow"))?,
                            )?,
                        ),
                        None,
                    )
                };
                result.push(Import {
                    dll: dll.clone(),
                    name,
                    ordinal,
                    iat_rva: iat as u64 + index * 8,
                });
                if result.len() > 1_000_000 {
                    return Err(error("import limit exceeded"));
                }
            }
            if !terminated {
                return Err(error("unterminated import lookup table"));
            }
        }
        Err(error("unterminated import descriptor list"))
    }
    pub fn exports(&mut self) -> Result<Vec<Export>> {
        let dir = self.directory(0);
        if dir.address == 0 || dir.size == 0 {
            return Ok(vec![]);
        }
        let b = self.read_rva(dir.address as u64, 40)?;
        let base = u32_at(&b, 16)?;
        let functions = u32_at(&b, 20)? as usize;
        let names = u32_at(&b, 24)? as usize;
        if functions > 1_000_000 || names > 1_000_000 {
            return Err(error("export count limit exceeded"));
        }
        let addresses = self.read_rva(u32_at(&b, 28)? as u64, functions * 4)?;
        let name_rvas = self.read_rva(u32_at(&b, 32)? as u64, names * 4)?;
        let ordinals = self.read_rva(u32_at(&b, 36)? as u64, names * 2)?;
        let mut labels: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for i in 0..names {
            let index = u16_at(&ordinals, i * 2)? as usize;
            if index >= functions {
                return Err(error("export name ordinal outside EAT"));
            }
            labels
                .entry(index)
                .or_default()
                .push(self.string(u32_at(&name_rvas, i * 4)? as u64)?);
        }
        let mut result = vec![];
        for i in 0..functions {
            let rva = u32_at(&addresses, i * 4)?;
            if rva == 0 {
                continue;
            }
            let forwarded =
                if rva >= dir.address && (rva as u64) < dir.address as u64 + dir.size as u64 {
                    Some(self.string(rva as u64)?)
                } else {
                    None
                };
            result.push(Export {
                ordinal: base
                    .checked_add(i as u32)
                    .ok_or_else(|| error("export ordinal overflow"))?,
                rva,
                names: labels.remove(&i).unwrap_or_default(),
                forwarded,
            });
        }
        Ok(result)
    }
}
#[derive(Serialize)]
pub struct DiskFunction {
    pub begin_rva: u32,
    pub end_rva: u32,
    pub unwind_rva: u32,
    pub raw_offset: u64,
    pub decompiler_address: u64,
    pub provenance: &'static str,
}
#[derive(Serialize)]
pub struct Import {
    pub dll: String,
    pub name: Option<String>,
    pub ordinal: Option<u16>,
    pub iat_rva: u64,
}
#[derive(Serialize)]
pub struct Export {
    pub ordinal: u32,
    pub rva: u32,
    pub names: Vec<String>,
    pub forwarded: Option<String>,
}

#[derive(Serialize)]
pub struct FunctionList {
    pub functions: Vec<DiskFunction>,
    pub chained_excluded: usize,
    pub truncated: bool,
}
impl<R: Read + Seek> PeFile<R> {
    pub fn functions(
        &mut self,
        start: u64,
        end: u64,
        limit: usize,
        include_chained: bool,
    ) -> Result<FunctionList> {
        if start >= end || end > self.info.image_size as u64 || limit == 0 || limit > 1_000_000 {
            return Err(error("function range/limit invalid"));
        }
        let directory = self.directory(3);
        if directory.size == 0 {
            return Ok(FunctionList {
                functions: vec![],
                chained_excluded: 0,
                truncated: false,
            });
        }
        let data = self.read_rva(directory.address as u64, directory.size as usize)?;
        let mut result = FunctionList {
            functions: vec![],
            chained_excluded: 0,
            truncated: false,
        };
        for entry in data.as_chunks::<12>().0 {
            let begin = u32_at(entry, 0)?;
            let finish = u32_at(entry, 4)?;
            let unwind = u32_at(entry, 8)?;
            if (begin as u64) < start || (begin as u64) >= end {
                continue;
            }
            if begin >= finish || finish > self.info.image_size {
                return Err(error("invalid runtime-function bounds"));
            }
            let chained = self.read_rva(unwind as u64, 1)?[0] >> 3 & 4 != 0;
            if chained && !include_chained {
                result.chained_excluded += 1;
                continue;
            }
            let (raw_offset, _) = self.raw_span(begin as u64)?;
            result.functions.push(DiskFunction{begin_rva:begin,end_rva:finish,unwind_rva:unwind,raw_offset,decompiler_address:self.info.image_base+begin as u64,provenance:"disk PE runtime-function table; chained records excluded unless explicitly enabled"});
            if result.functions.len() >= limit {
                result.truncated = true;
                break;
            }
        }
        Ok(result)
    }
}
