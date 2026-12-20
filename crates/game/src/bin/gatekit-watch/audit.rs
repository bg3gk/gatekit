//! Capture paths, never registry payloads or command lines. This diagnostic
//! requires a fresh trace before launching the named executable.
use super::*;
use std::collections::HashSet;
use std::sync::Arc;

pub(super) const KERNEL_REGISTRY: GUID = GUID::from_u128(0xae53722e_c863_11d2_8659_00c04fa321a1);
pub(super) const REGISTRY: GUID = GUID::from_u128(0x70eb4f03_c1de_4f73_a051_33d13d5413bd);
pub(super) const PROCESS: GUID = GUID::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);

fn unicode(data: &[u8]) -> Option<(String, &[u8])> {
    let mut text = Vec::new();
    for &pair in data.as_chunks::<2>().0 {
        let ch = u16::from_le_bytes(pair);
        if ch == 0 {
            let rest = &data[(text.len() + 1) * 2..];
            return Some((String::from_utf16(&text).ok()?, rest));
        }
        text.push(ch);
    }
    None
}

fn dword(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn image_name(record: &EVENT_RECORD) -> Option<String> {
    let desc = PROPERTY_DATA_DESCRIPTOR {
        PropertyName: windows_sys::core::w!("ImageName") as u64,
        ArrayIndex: u32::MAX,
        Reserved: 0,
    };
    let mut size = 0;
    // The ProcessStart SID has variable length. TDH locates the following string.
    unsafe {
        if TdhGetPropertySize(record, 0, null(), 1, &desc, &mut size) != 0 || size > 65536 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if TdhGetProperty(record, 0, null(), 1, &desc, size, data.as_mut_ptr()) != 0 {
            return None;
        }
        Some(unicode(&data)?.0)
    }
}

type PathName = Arc<str>;
type Key = (u32, &'static str, u32, PathName);

struct DeferredKey {
    pid: u32,
    operation: &'static str,
    status: u32,
    suffix: String,
    time: i64,
}

pub(super) struct Audit {
    name: String,
    pub(super) session: Option<u32>,
    targets: HashSet<u32>,
    seen: HashSet<u32>,
    files: HashMap<u64, PathName>,
    names: HashMap<u64, PathName>,
    registry: HashMap<u64, PathName>,
    kcb: HashMap<u64, PathName>,
    deferred: HashMap<u64, Vec<DeferredKey>>,
    deferred_bytes: usize,
    rundown: [u64; 4],
    kernel_events: u64,
    missing_kernel_names: u64,
    pending: HashMap<u64, (u32, PathName)>,
    rows: BTreeMap<Key, (u64, i64, i64)>,
    bytes: usize,
    unresolved: usize,
    counts: [u64; 3],
}

impl Audit {
    pub fn new(name: String) -> io::Result<Self> {
        let name = name.to_lowercase();
        if !name.ends_with(".exe")
            || name.contains(['\\', '/', ':', '\t', '\n', '\r'])
            || name.len() > 255
        {
            return Err(io::Error::other("Specify a single executable basename"));
        }
        Ok(Self {
            name,
            session: None,
            targets: Default::default(),
            seen: Default::default(),
            files: Default::default(),
            names: Default::default(),
            registry: Default::default(),
            kcb: Default::default(),
            deferred: Default::default(),
            deferred_bytes: 0,
            rundown: [0; 4],
            kernel_events: 0,
            missing_kernel_names: 0,
            pending: Default::default(),
            rows: Default::default(),
            bytes: 0,
            unresolved: 0,
            counts: [0; 3],
        })
    }

    fn add(
        &mut self,
        pid: u32,
        op: &'static str,
        code: u32,
        name: PathName,
        time: i64,
    ) -> Option<()> {
        let key = (pid, op, code, name);
        if !self.rows.contains_key(&key) {
            self.bytes += key.3.len() + 128;
            if self.bytes > 64 * 1024 * 1024 {
                return None;
            }
        }
        let row = self.rows.entry(key).or_insert((0, time, time));
        row.0 += 1;
        row.1 = row.1.min(time);
        row.2 = row.2.max(time);
        Some(())
    }

    // Some systems enumerate long-lived keys only on logger shutdown.
    // Never carry a pending reference across a KCB deletion or reuse.
    fn resolve_key(&mut self, object: u64, base: Option<&str>) -> Option<()> {
        for request in self.deferred.remove(&object).unwrap_or_default() {
            self.deferred_bytes -= request.suffix.len() + 80;
            if base.is_some() {
                self.missing_kernel_names -= 1;
            }
            let path = format!("{}{}", base.unwrap_or("<unresolved>"), request.suffix);
            self.add(
                request.pid,
                request.operation,
                request.status,
                path.into(),
                request.time,
            )?;
        }
        Some(())
    }

    pub fn record(&mut self, record: &EVENT_RECORD, data: &[u8]) -> Option<()> {
        let h = &record.EventHeader;
        let e = h.EventDescriptor;
        let time = h.TimeStamp;
        let pid = h.ProcessId;
        let width = if u32::from(h.Flags) & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 {
            4
        } else {
            8
        };
        let ptr = |pos: usize| -> Option<u64> {
            let mut buf = [0; 8];
            buf[..width].copy_from_slice(data.get(pos..pos + width)?);
            Some(u64::from_le_bytes(buf))
        };
        if same(h.ProviderId, PROCESS) {
            match e.Id {
                1 => {
                    let child = dword(data, 0)?;
                    let parent = dword(
                        data,
                        match e.Version {
                            0..=2 => 12,
                            3 | 4 => 20,
                            _ => return None,
                        },
                    )?;
                    if let Some(session) = self.session {
                        let offset = match e.Version {
                            0..=2 => 16,
                            3 | 4 => 32,
                            _ => return None,
                        };
                        if dword(data, offset)? != session {
                            return Some(());
                        }
                    }
                    let image = image_name(record)?;
                    if !self.targets.contains(&parent)
                        && image.rsplit('\\').next()?.to_lowercase() != self.name
                    {
                        return Some(());
                    }
                    if self.seen.len() >= 4096 || !self.seen.insert(child) {
                        return None;
                    }
                    self.targets.insert(child);
                    self.counts[0] += 1;
                    self.add(child, "start", parent, image.into(), time)?
                }
                2 => {
                    let child = dword(data, 0)?;
                    if self.targets.remove(&child) {
                        self.add(child, "exit", 0, "".into(), time)?;
                    }
                }
                5 | 6 => {
                    let child = dword(data, 2 * width)?;
                    if self.targets.contains(&child) {
                        self.add(
                            child,
                            if e.Id == 5 { "module" } else { "unload" },
                            0,
                            image_name(record)?.into(),
                            time,
                        )?;
                    }
                }
                _ => {}
            }
            return Some(());
        }
        if same(h.ProviderId, KERNEL_REGISTRY) {
            let op = e.Opcode;
            if !(10..=29).contains(&op) {
                return Some(());
            }
            if !(22..=25).contains(&op) && !self.targets.contains(&pid) {
                return Some(());
            }
            if e.Version != 2 {
                return None;
            }
            let object = ptr(16)?;
            if (22..=25).contains(&op) {
                self.rundown[(op - 22) as usize] += 1;
            }
            if op == 22 || op == 23 {
                self.resolve_key(object, None)?;
                self.kcb.remove(&object);
            }
            if op == 23 {
                return Some(());
            }
            let mut name = unicode(data.get(16 + width..)?)?.0;
            if matches!(op, 22 | 24 | 25) {
                if object == 0 || !name.starts_with('\\') {
                    return Some(());
                }
                if self.kcb.len() >= MAX_OBJECTS * 4 || name.len() > 32768 {
                    return None;
                }
                if op == 24 || op == 25 {
                    self.resolve_key(object, Some(&name))?;
                }
                self.kcb.insert(object, name.into());
                return Some(());
            }
            if op == 27 {
                return Some(());
            }
            self.kernel_events += 1;
            let action = match op {
                10 => "kernel-create",
                11 => "kernel-open",
                12 => "kernel-delete",
                13 => "kernel-query",
                14 => "kernel-set-value",
                15 => "kernel-delete-value",
                16 => "kernel-query-value",
                17 => "kernel-enum",
                18 => "kernel-enum-value",
                19 => "kernel-query-multiple",
                20 => "kernel-set-info",
                21 => "kernel-flush",
                26 => "kernel-virtualize",
                28 => "kernel-set-security",
                29 => "kernel-query-security",
                _ => return None,
            };
            if matches!(op, 14..=16) || !name.starts_with('\\') {
                let suffix = if matches!(op, 14..=16) {
                    format!(" [value={name}]")
                } else if name.is_empty() {
                    String::new()
                } else {
                    format!(r"\{name}")
                };
                if let Some(base) = self.kcb.get(&object) {
                    name = format!("{base}{suffix}");
                } else {
                    self.missing_kernel_names += 1;
                    self.deferred_bytes += suffix.len() + 80;
                    if self.deferred_bytes > 16 * 1024 * 1024 {
                        return None;
                    }
                    self.deferred.entry(object).or_default().push(DeferredKey {
                        pid,
                        operation: action,
                        status: dword(data, 8)?,
                        suffix,
                        time,
                    });
                    return Some(());
                }
            }
            return self.add(pid, action, dword(data, 8)?, name.into(), time);
        }
        if same(h.ProviderId, REGISTRY) {
            let selected = self.targets.contains(&pid);
            if !(1..=15).contains(&e.Id) || !selected && !matches!(e.Id, 1 | 2 | 13) {
                return Some(());
            }
            if e.Version != 0 {
                return None;
            }
            // Kernel and service opens can supply a base key used by a later
            // target event. Keep names in memory only while objects are live.
            let base = ptr(0)?;
            if selected {
                self.counts[1] += 1;
            }
            if !selected && e.Id == 13 {
                self.registry.remove(&base);
                return Some(());
            }
            let (op, status, mut path, value) = registry(e.Id, width, data)?;
            if !path.starts_with('\\') {
                if let Some(parent) = self.registry.get(&base) {
                    if path.is_empty() {
                        path = parent.to_string()
                    } else {
                        path = format!(r"{parent}\{path}")
                    }
                } else if selected && e.Id != 13 {
                    self.unresolved += 1;
                }
            }
            // A registry value can itself be named after an absolute path.
            // Only the key can identify where Windows actually wrote it.
            if let Some(name) = value {
                if path.is_empty() {
                    path.push_str("<unresolved>")
                }
                path.push_str(" [value=");
                path.push_str(&name);
                path.push(']');
            }
            if e.Id == 11 {
                path.push_str(&format!(" [information_class={}]", dword(data, width + 4)?));
            }
            let path: PathName = path.into();
            if e.Id <= 2 && status == 0 {
                let key = ptr(width)?;
                self.registry.remove(&key);
                if self.registry.len() >= MAX_OBJECTS || path.len() > 32768 {
                    return None;
                }
                if key != 0 && path.starts_with('\\') {
                    self.registry.insert(key, path.clone());
                }
            } else if e.Id == 13 {
                self.registry.remove(&base);
            }
            if !selected {
                return Some(());
            }
            return self.add(pid, op, status, path, time);
        }
        if !same(h.ProviderId, PROVIDER) {
            return Some(());
        }
        // FileKey names also cover handles opened by a parent or by the
        // kernel before the first target event. Emit only target operations.
        if e.Id == 10 || e.Id == 11 {
            if e.Version != 0 {
                return None;
            }
            let key = ptr(0)?;
            if e.Id == 11 {
                self.names.remove(&key);
            } else if key != 0 {
                let (name, _) = unicode(data.get(width..)?)?;
                if self.names.len() >= MAX_OBJECTS || name.len() > 32768 {
                    return None;
                }
                self.names.insert(key, name.into());
            }
            return Some(());
        }
        if e.Id == 24 {
            if let Some((source, path)) = self.pending.remove(&ptr(0)?) {
                self.add(source, "open-result", dword(data, width * 2)?, path, time)?;
            }
            return Some(());
        }
        let selected = self.targets.contains(&pid);
        if !selected && !matches!(e.Id, 12 | 14 | 30) {
            return Some(());
        }
        if !(12..=34).contains(&e.Id) {
            return Some(());
        }
        let offset = match e.Version {
            0 => width * 2,
            1 => width,
            _ => return None,
        } + if matches!(e.Id, 15 | 16) { 8 } else { 0 };
        let object = ptr(offset)?;
        if e.Id == 14 {
            self.files.remove(&object);
            return Some(());
        }
        if selected {
            self.counts[2] += 1;
        }
        let op = match e.Id {
            12 => "open",
            13 => "cleanup",
            15 => "read",
            16 => "write",
            17 => "set-info",
            18 => "set-delete",
            19 | 29 => "rename",
            20 => "enumerate",
            21 => "flush",
            22 => "query",
            23 => "fsctl",
            25 => "notify",
            26 => "delete-path",
            27 => "rename-path",
            28 => "link-path",
            30 => "new",
            31 => "set-security",
            32 => "query-security",
            33 => "set-ea",
            34 => "query-ea",
            _ => return None,
        };
        let (path, code) = match e.Id {
            12 | 30 => {
                let args = offset + width + if e.Version == 0 { 0 } else { 4 };
                let path: PathName = unicode(data.get(args + 12..)?)?.0.into();
                if self.files.len() >= MAX_OBJECTS || self.pending.len() >= MAX_OBJECTS {
                    return None;
                }
                if object != 0 {
                    self.files.insert(object, path.clone());
                }
                if !selected {
                    return Some(());
                }
                if path.is_empty() {
                    self.unresolved += 1;
                }
                let irp = ptr(0)?;
                if irp != 0 && e.Id == 12 && self.pending.insert(irp, (pid, path.clone())).is_some()
                {
                    return None;
                }
                (path, dword(data, args)?)
            }
            26..=28 => {
                let pos = offset + 3 * width + if e.Version == 0 { 4 } else { 8 };
                (unicode(data.get(pos..)?)?.0.into(), 0)
            }
            _ => match self
                .files
                .get(&object)
                .filter(|p| !p.is_empty())
                .or_else(|| self.names.get(&ptr(offset + width)?))
                .filter(|p| !p.is_empty())
            {
                Some(name) => (name.clone(), 0),
                None => {
                    if e.Id != 13 {
                        self.unresolved += 1
                    }
                    ("<unresolved>".into(), 0)
                }
            },
        };
        self.add(pid, op, code, path, time)
    }

    pub fn finish(&mut self, log: &mut File) -> io::Result<()> {
        for object in self.deferred.keys().copied().collect::<Vec<_>>() {
            self.resolve_key(object, None)
                .ok_or_else(|| io::Error::other("Too many kernel events"))?;
        }
        writeln!(
            log,
            "pid\toperation\tcode_hex\tcount\tfirst_filetime\tlast_filetime\tpath"
        )?;
        for ((pid, op, code, name), (n, begin, end)) in &self.rows {
            let path = serde_json::to_string(&**name)?;
            writeln!(log, "{pid}\t{op}\t{code:08x}\t{n}\t{begin}\t{end}\t{path}")?;
        }
        writeln!(
            log,
            "processes={} registry={} files={} alive={} unresolved={} pending={}",
            self.counts[0],
            self.counts[1],
            self.counts[2],
            self.targets.len(),
            self.unresolved,
            self.pending.len()
        )?;
        writeln!(
            log,
            "kernel_registry={} unresolved_kernel_registry={} kcb_create={} kcb_delete={} rundown_begin={} rundown_end={}",
            self.kernel_events,
            self.missing_kernel_names,
            self.rundown[0],
            self.rundown[1],
            self.rundown[2],
            self.rundown[3]
        )?;
        if self.kernel_events == 0
            || self.missing_kernel_names != 0
            || self.counts.contains(&0)
            || !self.targets.is_empty()
            || self.unresolved != 0
            || !self.pending.is_empty()
        {
            return Err(io::Error::other("Incomplete application trace"));
        }
        Ok(())
    }
}

fn registry(id: u16, w: usize, data: &[u8]) -> Option<(&'static str, u32, String, Option<String>)> {
    let status = dword(data, if id <= 2 { 2 * w } else { w })?;
    let op = match id {
        1 if status == 0 && dword(data, 2 * w + 4)? == 1 => "reg-create",
        1 | 2 => "reg-open",
        3 => "reg-delete",
        4 => "reg-query",
        5 => "reg-set-value",
        6 => "reg-delete-value",
        7 => "reg-query-value",
        8 => "reg-enum-key",
        9 => "reg-enum-value",
        10 => "reg-query-multiple",
        11 => "reg-set-info",
        12 => "reg-flush",
        13 => "reg-close",
        14 => "reg-query-security",
        15 => "reg-set-security",
        _ => return None,
    };
    let offset = match id {
        1 | 2 => 2 * w + 8,
        4 | 5 | 7 | 10 | 11 => w + 12,
        8 | 9 => w + 16,
        _ => w + 4,
    };
    let (mut key, rest) = unicode(data.get(offset..)?)?;
    let value = if (5..=7).contains(&id) {
        Some(unicode(rest)?.0)
    } else {
        None
    };
    if id <= 2 {
        let other = unicode(rest)?.0;
        if !key.is_empty() && !other.is_empty() {
            key.push('\\');
        }
        key.push_str(&other);
    }
    Some((op, status, key, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[test]
    fn kernel_opens_can_explain_relative_target_lookups() {
        let mut audit = Audit::new("GateKit.exe".into()).unwrap();
        audit.targets.insert(17);
        let mut event = EVENT_RECORD::default();
        event.EventHeader.ProviderId = REGISTRY;
        event.EventHeader.EventDescriptor.Id = 2;
        event.EventHeader.ProcessId = 4;
        let mut data = vec![0; 24];
        data[8] = 62;
        data.extend(wide(r"\REGISTRY\MACHINE"));
        data.extend(wide("Software"));
        audit.record(&event, &data).unwrap();
        assert!(audit.rows.is_empty());
        event.EventHeader.ProcessId = 17;
        event.EventHeader.EventDescriptor.Id = 7;
        let mut value = vec![0; 20];
        value[0] = 62;
        value.extend(wide(""));
        value.extend(wide("Example"));
        audit.record(&event, &value).unwrap();
        assert_eq!(audit.unresolved, 0);
        assert_eq!(
            audit.rows.keys().next().unwrap().3.as_ref(),
            r"\REGISTRY\MACHINE\Software [value=Example]"
        );
        event.EventHeader.ProcessId = 4;
        event.EventHeader.EventDescriptor.Id = 13;
        audit.record(&event, &value).unwrap();
        event.EventHeader.ProcessId = 17;
        event.EventHeader.EventDescriptor.Id = 7;
        audit.record(&event, &value).unwrap();
        assert_eq!(audit.unresolved, 1);
    }
    #[test]
    fn kernel_rundown_identifies_values_named_after_images() {
        let mut audit = Audit::new("GateKit.exe".into()).unwrap();
        audit.targets.insert(17);
        let mut e = EVENT_RECORD::default();
        e.EventHeader.ProviderId = KERNEL_REGISTRY;
        e.EventHeader.EventDescriptor.Version = 2;
        e.EventHeader.EventDescriptor.Opcode = 24;
        let mut data = vec![0; 24];
        data[16] = 9;
        data.extend(wide(r"\REGISTRY\MACHINE\Example"));
        audit.record(&e, &data).unwrap();
        assert!(audit.rows.is_empty());
        e.EventHeader.ProcessId = 17;
        e.EventHeader.EventDescriptor.Opcode = 14;
        data.truncate(24);
        data.extend(wide(r"\Device\Volume\GateKit.exe"));
        audit.record(&e, &data).unwrap();
        assert_eq!(
            audit.rows.keys().next().unwrap().3.as_ref(),
            r"\REGISTRY\MACHINE\Example [value=\Device\Volume\GateKit.exe]"
        );
        e.EventHeader.EventDescriptor.Opcode = 23;
        audit.record(&e, &data).unwrap();
        e.EventHeader.EventDescriptor.Opcode = 14;
        audit.record(&e, &data).unwrap();
        assert_eq!(audit.missing_kernel_names, 1);
        e.EventHeader.EventDescriptor.Opcode = 25;
        data.truncate(24);
        data.extend(wide(r"\REGISTRY\MACHINE\Second"));
        audit.record(&e, &data).unwrap();
        assert_eq!(audit.missing_kernel_names, 0);
        assert_eq!(audit.rows.len(), 2);
    }

    #[test]
    fn value_names_never_supply_missing_registry_keys() {
        let mut audit = Audit::new("GateKit.exe".into()).unwrap();
        audit.targets.insert(17);
        let mut event = EVENT_RECORD::default();
        event.EventHeader.ProviderId = REGISTRY;
        event.EventHeader.EventDescriptor.Id = 5;
        event.EventHeader.ProcessId = 17;
        let mut data = vec![0; 20];
        data.extend(wide(""));
        data.extend(wide(r"\Device\Volume\GateKit.exe"));
        audit.record(&event, &data).unwrap();
        assert_eq!(audit.unresolved, 1);
        assert!(
            audit
                .rows
                .keys()
                .next()
                .unwrap()
                .3
                .starts_with("<unresolved>")
        );
    }

    #[test]
    fn parses_key_and_value_without_recording_payloads() {
        for w in [4, 8] {
            let mut bytes = vec![0; w + 12];
            bytes.extend(wide("Private"));
            bytes.extend(wide("Setting"));
            bytes.extend(wide("secret"));
            assert_eq!(
                registry(5, w, &bytes),
                Some(("reg-set-value", 0, "Private".into(), Some("Setting".into())))
            );
            let mut bytes = vec![0; 2 * w + 8];
            bytes[2 * w + 4] = 1;
            bytes.extend(wide("A"));
            bytes.extend(wide("B"));
            assert_eq!(
                registry(1, w, &bytes),
                Some(("reg-create", 0, r"A\B".into(), None))
            );
            bytes[2 * w + 4] = 2;
            assert_eq!(registry(1, w, &bytes).unwrap().0, "reg-open");
            bytes.pop();
            assert!(registry(1, w, &bytes).is_none());
        }
    }
}
