use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
};

const DEPOTS: [(&str, &str); 2] = [
    (
        "1086941_9107361107911897782.manifest",
        "4f5070aff4ff47f9d542f1de1e6133d47990b3f32eea7ae58c3fc7483f97528d",
    ),
    (
        "1086946_4711894647199488055.manifest",
        "e58a8a072b3b3976bc115824cfd67170233fc6ae5b5466d24fc127f6fe6b3c5f",
    ),
];

fn integer(bytes: &mut &[u8]) -> Result<u64> {
    let mut n = 0;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = bytes.split_first().ok_or("Truncated integer")?;
        *bytes = rest;
        if shift == 63 && b > 1 {
            return Err("Invalid integer".into());
        }
        n |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(n);
        }
    }
    Err("Integer overflow".into())
}

fn block<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let size = usize::try_from(integer(bytes)?)?;
    let (data, rest) = bytes.split_at_checked(size).ok_or("Truncated block")?;
    *bytes = rest;
    Ok(data)
}

// Read only the file mappings from the pinned plaintext depot payloads.
fn entries(cache: &Path) -> Result<BTreeMap<String, (u64, [u8; 20])>> {
    let mut mapping = BTreeMap::new();
    for (name, sha) in DEPOTS {
        let mut data = Vec::new();
        fs::File::open(gatekit_game::profile::resolve(&cache.join(name))?)?
            .take(8 << 20)
            .read_to_end(&mut data)?;
        if format!("{:x}", Sha256::digest(&data)) != sha
            || !data.starts_with(&[0xd0, 0x17, 0xf6, 0x71])
        {
            return Err(format!("Unverified manifest {name}").into());
        }
        let size = u32::from_le_bytes(data[4..8].try_into()?) as usize;
        let mut payload = data.get(8..8 + size).ok_or("Invalid payload size")?;
        while !payload.is_empty() {
            if integer(&mut payload)? != 10 {
                return Err("Expected file mapping".into());
            }
            let mut record = block(&mut payload)?;
            let (mut path, mut size, mut content) = (None, None, None);
            while !record.is_empty() {
                let tag = integer(&mut record)?;
                match tag {
                    10 => path = Some(std::str::from_utf8(block(&mut record)?)?.replace('\\', "/")),
                    16 => size = Some(integer(&mut record)?),
                    42 => content = Some(block(&mut record)?),
                    _ if tag & 7 == 0 => {
                        integer(&mut record)?;
                    }
                    _ if tag & 7 == 2 => {
                        block(&mut record)?;
                    }
                    _ => return Err("Unexpected manifest wire type".into()),
                }
            }
            if let (Some(path), Some(len), Some(sha)) = (path, size, content)
                && let Some(pak) = path.strip_prefix("Data/")
                && pak.ends_with(".pak")
                && mapping
                    .insert(pak.to_owned(), (len, sha.try_into()?))
                    .is_some()
            {
                return Err(format!("Duplicate depot file {path}").into());
            }
        }
    }
    Ok(mapping)
}

pub(super) fn verify(game: &Path, cache: &Path, output: &Path) -> Result<Value> {
    let mapping = entries(cache)?;
    let mut catalog = String::new();
    let mut buffer = vec![0; 4 << 20];
    let mut total = 0;
    for name in include_str!("../../../../session/fixtures/stock-data.txt")
        .lines()
        .chain(["Localization/Russian/Russian.pak"])
    {
        let (len, expected) = mapping
            .get(name)
            .ok_or_else(|| format!("Missing reference for {name}"))?;
        let path = gatekit_game::profile::resolve(&game.join("Data").join(name))?;
        let mut file = fs::File::options().read(true).share_mode(1).open(path)?;
        if file.metadata()?.len() != *len {
            return Err(format!("Size mismatch for {name}").into());
        }
        let mut legacy = sha1_smol::Sha1::new();
        let mut hash = Sha256::new();
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            legacy.update(&buffer[..read]);
            hash.update(&buffer[..read]);
        }
        if legacy.digest().bytes() != *expected {
            return Err(format!("Depot mismatch for {name}").into());
        }
        catalog.push_str(&format!("{:x} {len} {name}\n", hash.finalize()));
        total += len;
        eprintln!("Verified {name} ({total} bytes cumulative)");
    }
    let mut dest = fs::File::create_new(output)?;
    dest.write_all(catalog.as_bytes())?;
    dest.sync_all()?;
    Ok(
        json!({"files":catalog.lines().count(),"bytes":total,"catalog":gatekit_game::digest(output)?}),
    )
}
