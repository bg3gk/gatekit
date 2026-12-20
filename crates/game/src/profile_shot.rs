use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HWND, WAIT_TIMEOUT},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        QueryFullProcessImageNameW, WaitForSingleObject,
    },
    UI::WindowsAndMessaging::GetWindowThreadProcessId,
};

pub(crate) use gatekit_session::{drive_path, pin, pin_profile};
pub struct Target {
    profile: PathBuf,
    pid: u32,
    renderer: &'static str,
    image_sha256: String,
    process: OwnedHandle,
    _held: Vec<File>,
}

/// Verified loader metadata with a live pin on the stock file.
pub struct StockDllModule<'a> {
    observed: crate::loader_identity::Observation,
    digest: &'static str,
    _file: File,
    _target: &'a Target,
}

impl StockDllModule<'_> {
    pub fn base(&self) -> u64 {
        self.observed.base
    }
    pub fn size(&self) -> u32 {
        self.observed.size
    }
    pub fn digest(&self) -> &str {
        self.digest
    }
    pub fn creation_filetime(&self) -> u64 {
        self.observed.created
    }
}

impl Target {
    pub(crate) fn creation_filetime(&self) -> io::Result<u64> {
        crate::launch::creation_time(self.process.as_raw_handle())
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
    /// Pin one ordinary file directly beneath the already pinned private bin.
    pub fn pin_bin_file(&self, name: &str) -> io::Result<File> {
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(Component::Normal(_)))
            || components.next().is_some()
            || name.contains([':', '/', '\\'])
        {
            return Err(io::Error::other("Expected one private bin filename"));
        }
        let file = pin(&self.profile.join("Game/bin").join(name), false)?;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
        };
        let mut info = FILE_STANDARD_INFO::default();
        // The pinned file handle stays valid while Windows fills its fixed-size record.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if info.NumberOfLinks != 1 {
            return Err(io::Error::other("Private bin file has another hard link"));
        }
        Ok(file)
    }
    pub fn image_sha256(&self) -> &str {
        &self.image_sha256
    }
    pub fn renderer(&self) -> &str {
        self.renderer
    }
    pub fn validate_primary_text_range(&self, rva: u32, len: u32) -> io::Result<()> {
        let image = if self.renderer == "dx11" {
            "bg3_dx11.exe"
        } else {
            "bg3.exe"
        };
        crate::loader_identity::validate_text_range(self.pin_bin_file(image)?, rva, len)
    }
    pub fn verify_loader_session(&self, id: &str) -> io::Result<u64> {
        self.observe_loader_session(id, crate::loader_identity::ReadRequest::Identity)
            .map(|(observed, _)| observed.created)
    }

    fn observe_loader_session(
        &self,
        id: &str,
        request: crate::loader_identity::ReadRequest,
    ) -> io::Result<(
        crate::loader_identity::Observation,
        crate::loader_identity::ReadResult,
    )> {
        if id.len() > 96
            || !id.starts_with("gatekit-run-")
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::other("Invalid session ID"));
        }
        let sessions = self.profile.join("Sessions");
        let _held = pin(&sessions, true)?;
        let mut record = pin(&sessions.join(format!("{id}.game")), false)?;
        let written = record.metadata()?.last_write_time();
        let mut text = String::new();
        if (&mut record).take(16385).read_to_string(&mut text)? > 16384 {
            return Err(io::Error::other("Oversized game session record"));
        }
        let field = |name: &str| -> io::Result<&str> {
            let mut values = text
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter_map(|(key, val)| (key == name).then_some(val));
            let first = values
                .next()
                .ok_or_else(|| io::Error::other("Missing session field"))?;
            if values.next().is_some() {
                return Err(io::Error::other("Duplicate session field"));
            }
            Ok(first)
        };
        if !text.ends_with("record_complete=true\n")
            || field("session")? != id
            || field("game_pid")? != self.pid.to_string()
            || field("renderer")? != self.renderer
            || field("executable_sha256")? != self.image_sha256
        {
            return Err(io::Error::other("Session disagrees with verified renderer"));
        }
        let started: u128 = field("started_unix_ns")?
            .parse()
            .map_err(io::Error::other)?;
        let exe = if self.renderer == "dx11" {
            "bg3_dx11.exe"
        } else {
            "bg3.exe"
        };
        let path = self.profile.join("Game/bin").join(exe);
        let (observed, data) = crate::loader_identity::observe_image(self.pid, &path, request)?;
        // The initial Target reference pins the process object throughout; another
        // live process cannot reuse this PID. FILETIME counts 100ns units since 1601.
        let created = observed
            .created
            .checked_sub(116444736000000000)
            .ok_or_else(|| io::Error::other("Invalid process creation time"))?;
        if u128::from(created) * 100 < started || observed.created > written {
            return Err(io::Error::other(
                "Renderer creation time outside session admission interval",
            ));
        }
        Ok((observed, data))
    }

    pub(crate) fn report_loader_identity(
        &self,
        id: &str,
        request: crate::loader_identity::ReadRequest,
    ) -> io::Result<()> {
        let (observed, data) = self.observe_loader_session(id, request)?;
        self.report_image(id, observed, data, None)
    }

    pub(crate) fn report_image_card(
        &self,
        id: &str,
        digest: &str,
        rva: u32,
        len: u32,
    ) -> io::Result<()> {
        use crate::loader_identity::{ReadRequest, stock_dll_for_digest};
        let request = ReadRequest::Section { rva, len };
        if digest == self.image_sha256 {
            return self.report_loader_identity(id, request);
        }
        let name = stock_dll_for_digest(digest)
            .ok_or_else(|| io::Error::other("Card does not identify a unique pinned stock DLL"))?;
        let (module, data) = self.observe_stock_dll(id, name, request)?;
        self.report_image(id, module.observed, data, Some((name, digest)))
    }

    /// Observe a complete pinned primary .text range via the read-only external provider.
    pub fn read_primary_code(
        &self,
        session: &str,
        digest: &str,
        rva: u32,
        len: u32,
    ) -> io::Result<(u64, Vec<u8>)> {
        use crate::loader_identity::{ReadRequest, ReadResult};
        if self.image_sha256 != digest || !(1..=512).contains(&len) {
            return Err(io::Error::other(
                "Expected the pinned primary image and 1–512 bytes",
            ));
        }
        self.validate_primary_text_range(rva, len)?;
        let (identity, result) =
            self.observe_loader_session(session, ReadRequest::Section { rva, len })?;
        let ReadResult::Section { name, spans } = result else {
            return Err(io::Error::other("Missing code section"));
        };
        if name != ".text" {
            return Err(io::Error::other("Expected primary .text"));
        }
        let mut bytes = Vec::with_capacity(len as usize);
        for span in spans {
            let piece = span
                .bytes
                .ok_or_else(|| io::Error::other("Code range is partially unreadable"))?;
            if rva.checked_add(bytes.len() as u32) != Some(span.start)
                || piece.len() != span.len as usize
            {
                return Err(io::Error::other("Code range is discontinuous"));
            }
            bytes.extend(piece);
        }
        if bytes.len() != len as usize {
            return Err(io::Error::other("Code range is incomplete"));
        }
        Ok((identity.created, bytes))
    }

    pub fn observe_stock_dll_module(
        &self,
        name: &str,
        session: &str,
    ) -> io::Result<StockDllModule<'_>> {
        self.observe_stock_dll(session, name, crate::loader_identity::ReadRequest::Identity)
            .map(|(module, _)| module)
    }

    fn observe_stock_dll(
        &self,
        id: &str,
        name: &str,
        request: crate::loader_identity::ReadRequest,
    ) -> io::Result<(StockDllModule<'_>, crate::loader_identity::ReadResult)> {
        use crate::loader_identity::{observe_module, stock_dll};
        let (digest, name) =
            stock_dll(name).ok_or_else(|| io::Error::other("Expected a stock DLL name"))?;
        let created = self.verify_loader_session(id)?;
        let mut file = self.pin_bin_file(name)?;
        let mut hash = Sha256::new();
        if file.metadata()?.len() > 128 * 1024 * 1024 {
            return Err(io::Error::other("Stock DLL exceeds diagnostic size limit"));
        }
        io::copy(&mut file, &mut hash)?;
        if format!("{:x}", hash.finalize()) != digest {
            return Err(io::Error::other(
                "Private DLL bytes differ from the stock manifest",
            ));
        }
        let path = self.profile.join("Game/bin").join(name);
        let (observed, data) = observe_module(self.pid, &path, request, Some(name))?;
        if observed.created != created {
            return Err(io::Error::other(
                "Renderer lifetime changed during module read",
            ));
        }
        Ok((
            StockDllModule {
                observed,
                digest,
                _file: file,
                _target: self,
            },
            data,
        ))
    }

    fn report_image(
        &self,
        id: &str,
        observed: crate::loader_identity::Observation,
        data: crate::loader_identity::ReadResult,
        module: Option<(&str, &str)>,
    ) -> io::Result<()> {
        use crate::loader_identity::ReadResult;
        let schema = match &data {
            ReadResult::Identity => "gatekit-loader-identity-v1",
            ReadResult::DosHeader(_) => "gatekit-image-snapshot-v1",
            ReadResult::Section { .. } => "gatekit-image-range-v1",
        };
        println!(
            "schema={schema}\nsession={id}\npid={}\nrenderer={}\nexecutable_sha256={}\nprocess_creation_filetime={}\nsize_of_image={}\nentrypoint_rva_matches=true",
            self.pid, self.renderer, self.image_sha256, observed.created, observed.size
        );
        if let Some((name, digest)) = module {
            println!("module={name}\nmodule_sha256={digest}");
        }
        if let ReadResult::DosHeader(bytes) = &data {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            println!(
                "captured_unix_ns={}\nimage_range=0..64\nmatch_disk=true\ndos_magic=MZ\npe_header_offset={}\nhex={hex}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_nanos(),
                u32::from_le_bytes(bytes[60..64].try_into().unwrap())
            );
        }
        if let ReadResult::Section { name, spans } = data {
            println!(
                "captured_unix_ns={}\nsection={name}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_nanos()
            );
            for span in spans {
                match span.bytes {
                    None => println!("rva={:#x} len={} unreadable", span.start, span.len),
                    Some(bytes) => {
                        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                        println!("rva={:#x} len={} hex={hex}", span.start, span.len);
                        for (index, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
                            println!(
                                "rva={:#x} u32le={:#010x}",
                                span.start + index as u32 * 4,
                                u32::from_le_bytes(*chunk)
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
    pub fn open(pid: u32, path: &Path) -> io::Result<Self> {
        // OpenProcess returns one owned non-inheritable reference to this PID's
        // process object, even if it subsequently terminates. No memory access.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut buf = [0u16; 32768];
        let mut len = buf.len() as u32;
        // The UTF-16 buffer outlives the call; the returned count excludes NUL.
        if unsafe { QueryFullProcessImageNameW(raw, 0, buf.as_mut_ptr(), &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let image = PathBuf::from(OsString::from_wide(&buf[..len as usize]));
        let (profile, held) = pin_profile(path)?;
        let (renderer, image_sha256, held) = verify_image(&profile, held, &drive_path(&image)?)?;
        Ok(Self {
            profile,
            pid,
            renderer,
            image_sha256,
            process,
            _held: held,
        })
    }

    #[allow(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque window identifier validated by USER32"
    )]
    pub fn check_window(&self, window: HWND) -> io::Result<()> {
        let mut owner = 0;
        // The process reference stays owned; the HWND is revalidated before
        // and after PrintWindow because window handles can be recycled.
        unsafe {
            GetWindowThreadProcessId(window, &mut owner);
            if owner != self.pid
                || WaitForSingleObject(self.process.as_raw_handle(), 0) != WAIT_TIMEOUT
            {
                return Err(io::Error::other(
                    "Target window or process lifetime changed",
                ));
            }
        }
        Ok(())
    }

    pub fn save(&self, bmp: &[u8]) -> io::Result<PathBuf> {
        write_bmp(
            &self.profile.join("GateKit/screenshots"),
            self.renderer,
            self.pid,
            bmp,
        )
    }

    pub(crate) fn session_desktop(&self, id: &str) -> io::Result<String> {
        self.capture_desktop(id)?
            .ok_or_else(|| io::Error::other("Expected a private desktop session"))
    }

    pub(crate) fn is_alive(&self) -> bool {
        // The process handle remains pinned for the lifetime of the target.
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    pub(crate) fn capture_desktop(&self, id: &str) -> io::Result<Option<String>> {
        if !id.starts_with("gatekit-run-")
            || id.len() > 96
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(io::Error::other("Invalid private session ID"));
        }
        let sessions = self.profile.join("Sessions");
        let _held = pin(&sessions, true)?;
        let mut record = String::new();
        let receipt = pin(&sessions.join(format!("{id}.game")), false)?;
        let written = receipt.metadata()?.last_write_time();
        if receipt.take(16385).read_to_string(&mut record)? > 16384 {
            return Err(io::Error::other("Oversized session record"));
        }
        let field = |key: &str| -> io::Result<&str> {
            let mut values = record
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter(|(name, _)| *name == key)
                .map(|(_, value)| value);
            let value = values
                .next()
                .ok_or_else(|| io::Error::other("Missing session field"))?;
            if values.next().is_some() {
                return Err(io::Error::other("Duplicate session field"));
            }
            Ok(value)
        };
        // Check the pinned process birth time against the same receipt before
        // accepting its PID, which Windows can reuse between sessions.
        let creation = crate::launch::creation_time(self.process.as_raw_handle())?;
        if record
            .lines()
            .any(|line| line.starts_with("process_creation_filetime="))
            && field("process_creation_filetime")?.parse::<u64>().ok() != Some(creation)
        {
            return Err(io::Error::other("Session process was replaced"));
        }
        let started: u128 = field("started_unix_ns")?
            .parse()
            .map_err(io::Error::other)?;
        if !record.ends_with("record_complete=true\n")
            || field("session")? != id
            || field("game_pid")? != self.pid.to_string()
            || field("renderer")? != self.renderer
            || field("executable_sha256")? != self.image_sha256
            || !self.is_alive()
            || creation > written
            || !creation
                .checked_sub(116_444_736_000_000_000)
                .is_some_and(|value| u128::from(value) * 100 + 99 >= started)
        {
            return Err(io::Error::other(
                "Session record disagrees with pinned target or desktop scope",
            ));
        }
        if !record.lines().any(|line| {
            line.starts_with("desktop=") || line.starts_with("desktop_input_at_launch=")
        }) {
            return Ok(None);
        }
        if field("desktop_input_at_launch")? != "false" {
            return Err(io::Error::other("Expected an inactive desktop"));
        }
        let desktop = field("desktop")?
            .strip_prefix(r"WinSta0\")
            .ok_or_else(|| io::Error::other("Unexpected window station"))?;
        let (owner, epoch) = desktop
            .strip_prefix("GateKit-Private-")
            .and_then(|s| s.split_once('-'))
            .ok_or_else(|| io::Error::other("Invalid private desktop name"))?;
        let pid = |s: &str| {
            s.parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| io::Error::other("Invalid process identity"))
        };
        let owner = pid(owner)?;
        let launcher = pid(field("launcher_pid")?)?;
        if !epoch.parse::<u128>().is_ok_and(|n| n != 0) {
            return Err(io::Error::other("Expected a GateKit private desktop"));
        }
        if launcher != owner {
            return Err(io::Error::other(
                "Private desktop owner disagrees with renderer ancestry",
            ));
        }
        Ok(Some(desktop.to_owned()))
    }

    pub(crate) fn trace_desktop(&self, id: &str) -> io::Result<String> {
        if !id.starts_with("trace-")
            || id.len() > 96
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || b"trace-".contains(&byte))
        {
            return Err(io::Error::other("Invalid trace session ID"));
        }
        let sessions = self.profile.join("Sessions");
        let _sessions = pin(&sessions, true)?;
        let trace = sessions.join(id);
        let _trace = pin(&trace, true)?;
        let mut record = String::new();
        let receipt = pin(&trace.join("renderer.txt"), false)?;
        let written = receipt.metadata()?.last_write_time();
        if receipt.take(16385).read_to_string(&mut record)? > 16384 {
            return Err(io::Error::other("Oversized trace receipt"));
        }
        let mut fields = std::collections::BTreeMap::new();
        for line in record.lines() {
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| io::Error::other("Malformed trace receipt"))?;
            if fields.insert(key, value).is_some() {
                return Err(io::Error::other("Duplicate trace receipt field"));
            }
        }
        let field = |key| {
            fields
                .get(key)
                .copied()
                .ok_or_else(|| io::Error::other("Missing trace receipt field"))
        };
        let number = |value: &str| {
            value
                .parse::<u32>()
                .ok()
                .filter(|pid| *pid > 0)
                .ok_or_else(|| io::Error::other("Invalid trace process identity"))
        };
        let started = field("started_unix_ns")?;
        let launcher = field("launcher_pid")?;
        if record.lines().last() != Some("record_complete=true")
            || field("schema")? != "gatekit-startup-trace-v1"
            || field("observed")? != "renderer-identity"
            || field("renderer")? != self.renderer
            || field("executable_sha256")? != self.image_sha256
            || number(field("renderer_pid")?)? != self.pid
            || id != format!("trace-{started}-{launcher}")
        {
            return Err(io::Error::other(
                "Trace receipt disagrees with the pinned renderer",
            ));
        }
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        let raw = self.process.as_raw_handle();
        // This is the process held by Target, and each out parameter is a separate FILETIME.
        if unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let creation = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        let started: u128 = started.parse().map_err(io::Error::other)?;
        if field("process_creation_filetime")?.parse::<u64>().ok() != Some(creation)
            || creation > written
            || !creation
                .checked_sub(116_444_736_000_000_000)
                .is_some_and(|value| u128::from(value) * 100 + 99 >= started)
            || unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT
        {
            return Err(io::Error::other("Trace receipt process lifetime changed"));
        }
        let desktop = field("desktop")?
            .strip_prefix(r"WinSta0\")
            .ok_or_else(|| io::Error::other("Unexpected window station"))?;
        let (owner, epoch) = desktop
            .strip_prefix("GateKit-Private-")
            .and_then(|name| name.split_once('-'))
            .ok_or_else(|| io::Error::other("Invalid private trace desktop name"))?;
        if !epoch.parse::<u128>().is_ok_and(|value| value > 0)
            || !worker_chain(
                self.pid,
                number(launcher)?,
                number(owner)?,
                number(field("wrapper_pid")?)?,
            )?
        {
            return Err(io::Error::other(
                "Trace wrapper or private desktop ancestry changed",
            ));
        }
        Ok(desktop.to_owned())
    }
}

fn worker_chain(game: u32, worker: u32, outer: u32, wrapper: u32) -> io::Result<bool> {
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::*,
    };
    // The snapshot is read-only. Its owned handle and the caller's pinned
    // game process remain open while both generations are checked.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut row = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // row provides the initialized record length and writable output storage.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut row) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let (mut game_matches, mut worker_matches, mut outer_matches) = (false, false, false);
    let mut wrapper_matches = false;
    loop {
        let is_launcher = || {
            let end = row
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(row.szExeFile.len());
            String::from_utf16_lossy(&row.szExeFile[..end]).eq_ignore_ascii_case("gatekit.exe")
        };
        if row.th32ProcessID == game {
            game_matches = row.th32ParentProcessID == wrapper;
        }
        if row.th32ProcessID == wrapper {
            let end = row
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(row.szExeFile.len());
            wrapper_matches = row.th32ParentProcessID == worker
                && String::from_utf16_lossy(&row.szExeFile[..end])
                    .eq_ignore_ascii_case("drrun.exe");
        }
        if row.th32ProcessID == worker {
            worker_matches = row.th32ParentProcessID == outer && is_launcher();
        }
        if row.th32ProcessID == outer {
            outer_matches = is_launcher();
        }
        if game_matches && worker_matches && outer_matches && wrapper_matches {
            return Ok(true);
        }
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut row) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(false)
            } else {
                Err(error)
            };
        }
    }
}

pub(crate) fn verify_image(
    profile: &Path,
    mut held: Vec<File>,
    image: &Path,
) -> io::Result<(&'static str, String, Vec<File>)> {
    let (exe, renderer, index) = match image.file_name().and_then(|s| s.to_str()) {
        Some("bg3_dx11.exe") => ("bg3_dx11.exe", "dx11", 2),
        Some("bg3.exe") => ("bg3.exe", "vulkan", 3),
        _ => {
            return Err(io::Error::other(
                "Target process image is not a BG3 renderer",
            ));
        }
    };
    let game = profile.join("Game");
    let bin = game.join("bin");
    held.push(pin(&game, true)?);
    held.push(pin(&bin, true)?);
    let expected = bin.join(exe);
    if expected != image {
        return Err(io::Error::other(
            "Target renderer belongs to a different profile",
        ));
    }
    let mut manifest = String::new();
    pin(&profile.join("shared-install.txt"), false)?
        .take(4096)
        .read_to_string(&mut manifest)?;
    let mut stock = pin(&expected, false)?;
    let mut hash = Sha256::new();
    io::copy(&mut stock, &mut hash)?;
    let digest = format!("{:x}", hash.finalize());
    if manifest.lines().next() != Some("gatekit-shared-install-v1")
        || manifest.lines().nth(index) != Some(&digest)
    {
        return Err(io::Error::other(
            "Renderer image disagrees with the profile build pin",
        ));
    }
    held.push(stock);
    held.push(pin(&profile.join("GateKit"), true)?);
    Ok((renderer, digest, held))
}

fn write_bmp(dir: &Path, renderer: &str, pid: u32, bmp: &[u8]) -> io::Result<PathBuf> {
    match fs::create_dir(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let _directory = pin(dir, true)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    for attempt in 0..100 {
        let path = dir.join(format!(
            "window-readback-{renderer}-{pid}-{timestamp}-{attempt}.bmp"
        ));
        let mut file = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)
        {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        file.write_all(bmp)?;
        file.sync_all()?;
        return Ok(path);
    }
    Err(io::Error::other(
        "Cannot allocate a unique screenshot filename",
    ))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

    /// Use the original handle of a test child without making an inert test
    /// executable impersonate BG3 on a machine running a real session.
    pub(crate) fn inert_window(pid: u32, process: &OwnedHandle) -> io::Result<Target> {
        Ok(Target {
            profile: PathBuf::new(),
            pid,
            renderer: "fixture",
            image_sha256: String::new(),
            process: process.try_clone()?,
            _held: Vec::new(),
        })
    }

    #[test]
    fn session_pins_its_route_but_allows_retiring_a_sibling() -> io::Result<()> {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/manager-tmp");
        fs::create_dir_all(&target)?;
        let root = target
            .canonicalize()?
            .join(format!("route-{}", crate::profile::unique()?));
        fs::create_dir(&root)?;
        let profiles = root.join("Profiles");
        let active = profiles.join("Active/AC/view");
        let sibling = profiles.join("Stopped");
        fs::create_dir_all(&active)?;
        fs::create_dir(&sibling)?;
        fs::write(sibling.join("session.lock"), [])?;
        let (_, held) = pin_profile(&active)?;
        assert!(fs::rename(&active, root.join("other")).is_err());
        assert!(fs::rename(&profiles, root.join("moved")).is_err());
        let retired = profiles.join(".gatekit-retiring-stopped");
        let result = fs::rename(&sibling, &retired).and_then(|_| fs::remove_dir_all(&retired));
        drop(held);
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn ordinary_window_readback_and_private_output() -> io::Result<()> {
        crate::private_fixture::run(|_| check_window_readback())
    }

    pub(crate) fn check_window_readback() -> io::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .canonicalize()?;
        // Use an ordinary drive spelling for the qualified local path.
        let root = PathBuf::from(root.display().to_string().trim_start_matches(r"\\?\"));
        let (root, _held) = pin_profile(&root)?;
        let run = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let fixture = root.join(format!("capture-fixture-{}-{run}", std::process::id()));
        fs::create_dir(&fixture)?;
        let _fixture = pin(&fixture, true)?;
        let bin = fixture.join("Game/bin");
        fs::create_dir_all(&bin)?;
        fs::create_dir(fixture.join("GateKit"))?;
        fs::write(bin.join("bg3.exe"), b"renderer fixture")?;
        let digest = Sha256::digest(b"renderer fixture");
        fs::write(
            fixture.join("shared-install.txt"),
            format!("gatekit-shared-install-v1\nfixture\nunused\n{digest:x}\n"),
        )?;
        assert_eq!(
            verify_image(&fixture, Vec::new(), &bin.join("bg3.exe"))?.0,
            "vulkan"
        );
        let wrong = root.join("another-profile/Game/bin/bg3.exe");
        assert!(
            matches!(verify_image(&fixture,Vec::new(),&wrong),Err(e) if e.to_string().contains("different profile"))
        );
        fs::write(bin.join("bg3.exe"), b"changed fixture")?;
        assert!(
            matches!(verify_image(&fixture,Vec::new(),&bin.join("bg3.exe")),Err(e) if e.to_string().contains("build pin"))
        );
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let null = std::ptr::null_mut();
        // The built-in class creates a window owned by this test's GUI thread.
        let hwnd = unsafe {
            CreateWindowExW(
                windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP | windows_sys::Win32::UI::WindowsAndMessaging::WS_VISIBLE,
                0,
                0,
                64,
                48,
                null,
                null,
                null,
                null,
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = crate::screenshot(hwnd, 64, 48);
        unsafe {
            DestroyWindow(hwnd);
        }
        let bmp = result?;
        let dir = fixture.join("screenshots");
        let path = write_bmp(&dir, "test", std::process::id(), &bmp)?;
        let again = write_bmp(&dir, "test", std::process::id(), &bmp)?;
        assert_ne!(path, again);
        assert_eq!(fs::read(&path)?, bmp);
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(
            u32::from_le_bytes(bmp[2..6].try_into().unwrap()),
            (54 + 64 * 48 * 4) as u32
        );
        assert_eq!(&bmp[18..22], &64u32.to_le_bytes());
        assert_eq!(&bmp[22..26], &48u32.to_le_bytes());
        assert_eq!(bmp[28], 32);
        println!("Readback fixture: {}", path.display());
        assert!(
            matches!(Target::open(std::process::id(),&fixture),Err(e) if e.to_string().contains("not a BG3 renderer"))
        );
        Ok(())
    }
}
