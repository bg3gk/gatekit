//! BG3 27290467 can close a failed UDP bind twice, before trying its next
//! port. Set the game's own ForcePort in the private profile before startup.
use crate::{appcontainer::Container, fail, profile, validate_private_handle};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
    net::{Ipv4Addr, UdpSocket},
    os::windows::{
        fs::OpenOptionsExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, GetLastError, SetLastError},
    NetworkManagement::IpHelper::{GetExtendedUdpTable, MIB_UDP6ROW, MIB_UDPROW, UDP_TABLE_BASIC},
    Networking::WinSock::{AF_INET, AF_INET6},
    Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ},
    System::Threading::CreateMutexW,
};

#[must_use = "Keep the port claim until BG3 exits"]
pub(super) struct Claim {
    pub(super) port: u16,
    _handle: OwnedHandle,
}

// A wildcard bind can prompt Windows Firewall for each newly built worker.
// Read both tables to include sockets bound to specific network interfaces.
fn occupied() -> io::Result<HashSet<u16>> {
    let mut ports = HashSet::new();
    let mut buffer = vec![0u32; 1024];
    for (family, stride, offset) in [
        (
            AF_INET,
            size_of::<MIB_UDPROW>(),
            std::mem::offset_of!(MIB_UDPROW, dwLocalPort),
        ),
        (
            AF_INET6,
            size_of::<MIB_UDP6ROW>(),
            std::mem::offset_of!(MIB_UDP6ROW, dwLocalPort),
        ),
    ] {
        loop {
            let mut bytes = size_of_val(buffer.as_slice()) as u32;
            // Both BASIC tables are DWORD-aligned, with a count followed by rows.
            let code = unsafe {
                GetExtendedUdpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut bytes,
                    0,
                    family.into(),
                    UDP_TABLE_BASIC,
                    0,
                )
            };
            if code == ERROR_INSUFFICIENT_BUFFER
                && buffer.len() < (bytes as usize).div_ceil(4)
                && bytes <= 16 << 20
            {
                buffer.resize((bytes as usize).div_ceil(4), 0);
                continue;
            }
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let rows = buffer[1..].chunks_exact(stride / 4);
            if buffer[0] as usize > rows.len() {
                return Err(fail("Truncated Windows UDP endpoint table"));
            }
            for row in rows.take(buffer[0] as usize) {
                ports.insert(u16::from_be(row[offset / 4] as u16));
            }
            break;
        }
    }
    Ok(ports)
}

fn candidates(workspace: &str, private_network: bool) -> impl Iterator<Item = u16> + use<> {
    const FIRST: u32 = 1024;
    const COUNT: u32 = 49152 - FIRST;
    let hash = Sha256::digest(workspace);
    let start = u32::from_le_bytes(hash[..4].try_into().unwrap()) % COUNT;
    // BG3 uses 23253 for a LAN address without a port. The direct connection
    // field can truncate a full IPv4 address followed by a five-digit port.
    private_network.then_some(23253).into_iter().chain(
        (0..COUNT)
            .map(move |step| (FIRST + (start + step) % COUNT) as u16)
            .filter(|port| !(23253..=23262).contains(port)),
    )
}

// A named object closes the race between GateKit launchers while BG3 starts.
// There is no socket handoff to BG3, so unrelated software can still race it.
fn claim(workspace: &str, private_network: bool) -> io::Result<Claim> {
    let taken = occupied()?;
    for port in candidates(workspace, private_network) {
        if taken.contains(&port) {
            continue;
        }
        let name: Vec<_> = format!("Global\\GateKit.BG3.UDP.{port}\0")
            .encode_utf16()
            .collect();
        // Only handle lifetime matters. No thread owns or waits on the mutex.
        let (raw, status) = unsafe {
            SetLastError(0);
            let raw = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (raw, GetLastError())
        };
        if raw.is_null() {
            let err = io::Error::from_raw_os_error(status as i32);
            if err.kind() == io::ErrorKind::PermissionDenied {
                continue;
            }
            return Err(err);
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        if status == ERROR_ALREADY_EXISTS {
            continue;
        }
        // Excluded ranges need not appear in the endpoint tables. Probe only
        // the loopback address, never a public or private network interface.
        match UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(_) => {
                return Ok(Claim {
                    port,
                    _handle: handle,
                });
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Err(fail(
        "No free non-dynamic UDP port for this private BG3 instance",
    ))
}

pub(super) fn assign(ac: &Container, private_network: bool) -> io::Result<Claim> {
    // Container::open verifies package ownership. Never accept a caller's
    // settings path or fall back to the user's LocalAppData.
    let local = ac
        .base()
        .join("Home/AppData/Local/Packages")
        .join(ac.name())
        .join("AC");
    if ac.local() != local || super::BUILD != 27290467 {
        return Err(fail("Unexpected private BG3 profile or build"));
    }
    let profile = ac.player().join("PlayerProfiles/Public");
    let claim = claim(ac.name(), private_network)?;
    publish(&profile, claim.port)?;
    Ok(claim)
}

const LIMIT: usize = 1 << 20;

fn publish(dir: &Path, port: u16) -> io::Result<()> {
    let _route = super::hold_route(dir)?;
    let path = dir.join("config.lsf");
    let old = match File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(&path)
    {
        Ok(file) => {
            validate_private_handle(&file, &path)?;
            if file.metadata()?.len() > LIMIT as u64 {
                return Err(fail("Private config.lsf exceeds the supported size"));
            }
            Some(file)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut data = Vec::new();
    if let Some(file) = old.as_ref() {
        file.take(LIMIT as u64 + 1).read_to_end(&mut data)?;
    } else {
        data = fresh();
    }
    let next = configure(&data, port)
        .ok_or_else(|| fail("Unknown or damaged private config.lsf. No settings changed."))?;
    if next == data {
        return Ok(());
    }
    let stage = dir.join(format!(".gatekit-{}.tmp", profile::unique()?));
    let mut output = File::create_new(&stage)?;
    let result = (|| {
        output.write_all(&next)?;
        output.sync_all()?;
        drop(output);
        if old.is_some() {
            fs::rename(&stage, &path)
        } else {
            crate::move_new(&stage, &path)
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

// Uncompressed LSOF v7 with extended metadata. Names are referenced by
// (bucket << 16 | index). The game's buckets can differ from LSLib's.
const PREFIX: &[u8] = b"LSOF\x07\0\0\0\xbc\x02\0\0\0\0\x04\x02";
const NAMES: [(u16, &[u8]); 6] = [
    (6, b"ConfigEntry"),
    (47, b"Type"),
    (93, b"MapKey"),
    (122, b"Value"),
    (245, b"Config"),
    (293, b"Version64"),
];
const END: u32 = u32::MAX;
const PORT: &[u8] = b"ForcePort\0";
const INT: u32 = (4 << 6) | 4;
const VERSION: u32 = (8 << 6) | 32;

fn words(out: &mut Vec<u8>, fields: &[u32]) {
    for field in fields {
        out.extend(field.to_le_bytes());
    }
}

fn fresh() -> Vec<u8> {
    let mut out = PREFIX.to_vec();
    words(&mut out, &[0, 0, 0, 0, 16, 0, 16, 0, 8, 0, 0, 1, 512]);
    for bucket in 0..512 {
        if let Some((_, name)) = NAMES.iter().find(|(id, _)| *id == bucket) {
            out.extend(1u16.to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend_from_slice(name);
        } else {
            out.extend(0u16.to_le_bytes());
        }
    }
    let size = (out.len() - 64) as u32;
    out[16..20].copy_from_slice(&size.to_le_bytes());
    words(&mut out, &[245 << 16, END, END, 0]);
    words(&mut out, &[293 << 16, VERSION, END, 0]);
    out.extend(36_169_534_507_319_298u64.to_le_bytes());
    out
}

fn number(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn ids(mut table: &[u8]) -> Option<[u32; 6]> {
    let buckets = number(table, 0)?;
    table = &table[4..];
    if buckets != 512 {
        return None;
    }
    let mut ids = [END; 6];
    for bucket in 0..buckets {
        let count = u16::from_le_bytes(table.split_off(..2)?.try_into().ok()?);
        for index in 0..count {
            let len = u16::from_le_bytes(table.split_off(..2)?.try_into().ok()?) as usize;
            let text = table.split_off(..len)?;
            if let Some(slot) = NAMES.iter().position(|(_, name)| *name == text) {
                if ids[slot] != END {
                    return None;
                }
                ids[slot] = bucket << 16 | u32::from(index);
            }
        }
    }
    (table.is_empty() && !ids.contains(&END)).then_some(ids)
}

// Accept only the flat, keyed Config layout emitted by this game. Verify
// every link and value extent before replacing four bytes or appending a
// record. Other settings, including unknown value types, stay byte-identical.
fn configure(data: &[u8], port: u16) -> Option<Vec<u8>> {
    if data.len() > LIMIT
        || !data.starts_with(PREFIX)
        || number(data, 60)? != 1
        || [20, 28, 36, 44, 52, 56]
            .into_iter()
            .any(|i| number(data, i) != Some(0))
    {
        return None;
    }
    let mut rest = data.get(64..)?;
    let names = rest.split_off(..number(data, 16)? as usize)?;
    let [entry, ty, key, value, config, version] = ids(names)?;
    let nodes = rest.split_off(..number(data, 32)? as usize)?;
    let attrs = rest.split_off(..number(data, 40)? as usize)?;
    let values = rest.split_off(..number(data, 48)? as usize)?;
    let keys = rest.split_off(..number(data, 24)? as usize)?;
    let count = keys.len() / 8;
    if !rest.is_empty()
        || keys.len() != count * 8
        || nodes.len() != (count + 1) * 16
        || attrs.len() != (count * 3 + 1) * 16
        || values.len() < 8
    {
        return None;
    }
    let row = |bytes: &[u8], i: usize| -> Option<[u32; 4]> {
        let start = i * 16;
        Some([
            number(bytes, start)?,
            number(bytes, start + 4)?,
            number(bytes, start + 8)?,
            number(bytes, start + 12)?,
        ])
    };
    if row(nodes, 0)? != [config, END, END, 0] || row(attrs, 0)? != [version, VERSION, END, 0] {
        return None;
    }
    let mut offset = 8;
    let mut found = None;
    for i in 0..count {
        let node = (i + 1) as u32;
        let sibling = if i + 1 == count { END } else { node + 1 };
        let first = 1 + i * 3;
        let [name, kind, next, at] = row(attrs, first)?;
        if row(nodes, i + 1)? != [entry, 0, sibling, first as u32]
            || number(keys, i * 8)? != node
            || number(keys, i * 8 + 4)? != key
            || name != key
            || kind & 63 != 22
            || next != first as u32 + 1
            || at as usize != offset
        {
            return None;
        }
        let text = values.get(offset..offset + (kind >> 6) as usize)?;
        if text.strip_suffix(&[0])?.contains(&0) {
            return None;
        }
        offset += text.len();
        if row(attrs, first + 1)? != [ty, INT, first as u32 + 2, offset as u32] {
            return None;
        }
        let [name, kind, next, at] = row(attrs, first + 2)?;
        if name != value || next != END || at as usize != offset + 4 {
            return None;
        }
        if text == PORT {
            if kind != INT || number(values, offset)? != 0 || found.is_some() {
                return None;
            }
            found = Some(64 + names.len() + nodes.len() + attrs.len() + offset + 4);
        }
        offset += 4 + (kind >> 6) as usize;
    }
    if offset != values.len() {
        return None;
    }
    if let Some(at) = found {
        let mut out = data.to_vec();
        out[at..at + 4].copy_from_slice(&u32::from(port).to_le_bytes());
        return Some(out);
    }

    let mut out = data[..64 + names.len() + nodes.len()].to_vec();
    for (field, extra) in [(24, 8), (32, 16), (40, 48), (48, 18)] {
        out[field..field + 4].copy_from_slice(&(number(data, field)? + extra).to_le_bytes());
    }
    let node = count as u32 + 1;
    if count > 0 {
        let at = out.len() - 8;
        out[at..at + 4].copy_from_slice(&node.to_le_bytes());
    }
    let first = (attrs.len() / 16) as u32;
    let offset = offset as u32;
    words(&mut out, &[entry, 0, END, first]);
    out.extend(attrs);
    words(&mut out, &[key, (10 << 6) | 22, first + 1, offset]);
    words(&mut out, &[ty, INT, first + 2, offset + 10]);
    words(&mut out, &[value, INT, END, offset + 14]);
    out.extend(values);
    out.extend(PORT);
    words(&mut out, &[0, u32::from(port)]);
    out.extend(keys);
    words(&mut out, &[node, key]);
    (out.len() <= LIMIT).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_independent_lslib_profile_that_bound_in_bg3() {
        let bytes = configure(&fresh(), 23254).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "7a3cab8d06011f95dab04c83a1601c373e639f68b3eb2edde60eed822ffb6fa6"
        );
        assert_eq!(configure(&bytes, 23254).unwrap(), bytes);
        assert_eq!(configure(&bytes, 30001), configure(&fresh(), 30001));
    }

    #[test]
    #[ignore = "Read-only replay of a game-written GATEKIT_TEST_CONFIG_LSF fixture"]
    fn accepts_game_written_settings() -> io::Result<()> {
        let path = std::env::var_os("GATEKIT_TEST_CONFIG_LSF")
            .ok_or_else(|| fail("Set GATEKIT_TEST_CONFIG_LSF to a private test config.lsf"))?;
        let mut original = Vec::new();
        File::open(path)?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut original)?;
        let assigned = configure(&original, 24001).unwrap();
        assert_eq!(configure(&assigned, 24001).unwrap(), assigned);
        let updated = configure(&assigned, 24002).unwrap();
        assert_eq!(configure(&updated, 24001).unwrap(), assigned);
        Ok(())
    }

    #[test]
    fn preserves_unknown_settings_and_validates_the_entire_chain() {
        let mut data = configure(&fresh(), 23254).unwrap();
        let at = data.windows(PORT.len()).position(|s| s == PORT).unwrap();
        data[at..at + 10].copy_from_slice(b"FutureKey\0");
        let appended = configure(&data, 25000).unwrap();
        let changed = configure(&appended, 25001).unwrap();
        assert_eq!(
            appended
                .iter()
                .zip(&changed)
                .filter(|(a, b)| a != b)
                .count(),
            1
        );
        assert!(changed.windows(18).any(|s| s == &data[at..at + 18]));
        let mut duplicate = appended;
        let at = duplicate
            .windows(10)
            .position(|s| s == b"FutureKey\0")
            .unwrap();
        duplicate[at..at + 10].copy_from_slice(PORT);
        assert!(configure(&duplicate, 30001).is_none());
        let mut broken = changed;
        let at = 64 + number(&broken, 16).unwrap() as usize + 16 + 8;
        broken[at] = 1;
        assert!(configure(&broken, 30001).is_none());
        for length in 0..data.len() {
            assert!(configure(&data[..length], 30001).is_none());
        }
        for i in [4, 16, 20, 24, 32, 40, 48, 56, 60, 64] {
            let mut invalid = data.clone();
            invalid[i..i + 4].fill(0xff);
            assert!(configure(&invalid, 30001).is_none());
        }
    }

    #[test]
    fn rejects_aliases_and_leaves_unknown_files_untouched() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("gatekit-port-{}", profile::unique()?));
        fs::create_dir(&dir)?;
        let file = dir.join("config.lsf");
        publish(&dir, 25000)?;
        publish(&dir, 25001)?;
        let expected = configure(&fresh(), 25001).unwrap();
        assert_eq!(fs::read(&file)?, expected);
        let link = dir.join("alias.lsf");
        fs::hard_link(&file, &link)?;
        assert!(publish(&dir, 25002).is_err());
        assert_eq!(fs::read(&link)?, expected);
        fs::remove_file(link)?;
        fs::write(&file, b"unsupported")?;
        assert!(publish(&dir, 25003).is_err());
        assert_eq!(fs::read(&file)?, b"unsupported");
        fs::remove_file(file)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn lan_prefers_the_default_port_then_uses_the_private_sequence() {
        let mut lan = candidates("example", true);
        assert_eq!(lan.next(), Some(23253));
        assert!(lan.eq(candidates("example", false)));
        assert!(!candidates("example", false).any(|p| (23253..=23262).contains(&p)));
    }

    #[test]
    fn skips_claimed_bound_and_default_ports() -> io::Result<()> {
        let workspace = profile::unique()?;
        let a = claim(&workspace, false)?;
        let b = claim(&workspace, false)?;
        assert_ne!(a.port, b.port);
        assert!((1024..49152).contains(&a.port));
        assert!(!(23253..=23262).contains(&a.port));
        let preferred = a.port;
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, preferred))?;
        assert!(occupied()?.contains(&preferred));
        drop(a);
        let c = claim(&workspace, false)?;
        assert_ne!(c.port, preferred);
        assert_ne!(c.port, b.port);
        drop(socket);
        let v6 = UdpSocket::bind((std::net::Ipv6Addr::LOCALHOST, preferred))?;
        assert!(occupied()?.contains(&preferred));
        assert_ne!(claim(&workspace, false)?.port, preferred);
        drop(v6);
        assert_eq!(claim(&workspace, false)?.port, preferred);
        Ok(())
    }
}
