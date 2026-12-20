//! Windows process identification fixtures and inactive renderer diagnostics.
use super::*;
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::{self, Child, ChildStdout},
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{JobObjects::*, LibraryLoader::*, Threading::GetCurrentProcess};

struct Peer(Child, BufReader<ChildStdout>);

pub(super) fn surface(
    workspace: &Path,
    session: &str,
    pid: u32,
    window: usize,
    restore: bool,
) -> Result<Value> {
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::*,
    };
    struct Search(u32, Vec<usize>);
    unsafe extern "system" fn collect(hwnd: HWND, data: isize) -> i32 {
        let search = unsafe { &mut *(data as *mut Search) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        if owner == search.0 {
            search.1.push(hwnd as usize);
        }
        1
    }
    let target = gatekit_game::Target::open(pid, workspace)?;
    let result = target.on_inactive_desktop(session, || {
        let inspect=|id:usize| {
            let handle=id as HWND;
            if target.check_window(handle).is_err(){return json!({"id":id,"expired":true});}
            let mut name=[0;128];
            let mut rect=RECT::default();
            unsafe {
                let len=GetClassNameW(handle,name.as_mut_ptr(),name.len() as i32);
                let valid=GetClientRect(handle,&mut rect)!=0;
                json!({"id":id,"class":String::from_utf16_lossy(&name[..len as usize]),
                    "owned":!GetWindow(handle,GW_OWNER).is_null(),"valid_rect":valid,
                    "pixels":[rect.right,rect.bottom],"minimized":IsIconic(handle)!=0,
                    "visible":IsWindowVisible(handle)!=0})
            }
        };
        let mut implicit=Search(pid,vec![]);
        let mut explicit=Search(pid,vec![]);
        unsafe{
            let desk=GetThreadDesktop(GetCurrentThreadId());
            if EnumWindows(Some(collect),(&raw mut implicit) as isize)==0 ||
                EnumDesktopWindows(desk,Some(collect),(&raw mut explicit) as isize)==0 {
                return Err(io::Error::last_os_error());
            }
        }
        let renderer=gatekit_game::session_window::renderer(pid).map(|h|h as usize).map_err(|e|e.to_string());
        let previous = inspect(window);
        if restore {
            if renderer != Ok(window) || !explicit.1.contains(&window) || previous["minimized"] != true {
                return Err(io::Error::other("Expected the same minimized renderer on this private desktop"));
            }
            let hwnd=window as HWND;
            target.check_window(hwnd)?;
            // Post once on the pinned desktop. An independent observation must
            // verify the new client rectangle and presentation generation.
            if unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) } == 0 {
                return Err(io::Error::last_os_error());
            }
            target.check_window(hwnd)?;
        }
        Ok(json!({"previous":previous,"requested_restore":restore,"implicit":implicit.1,
            "explicit":explicit.1.into_iter().map(inspect).collect::<Vec<_>>(),"renderer":renderer}))
    })?;
    Ok(result)
}
impl Peer {
    fn spawn(role: &str, n: usize) -> Result<Self> {
        let mut child = fixture(role)?
            .arg(n.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let output = child.stdout.take().ok_or("Missing fixture pipe")?;
        Ok(Self(child, BufReader::new(output)))
    }
    fn receive(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.1.read_line(&mut line)? == 0 {
            return Err("Fixture closed before its reply".into());
        }
        Ok(serde_json::from_str(&line)?)
    }
    fn send(&mut self, id: u32) -> Result<()> {
        writeln!(self.0.stdin.as_mut().ok_or("Closed fixture pipe")?, "{id}")?;
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        self.0.stdin.take();
        if !self.0.wait()?.success() {
            return Err("Fixture exited unsuccessfully".into());
        }
        Ok(())
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.0.stdin.take();
        let _ = self.0.wait();
    }
}
fn emit(value: Value) -> Result<()> {
    println!("{value}");
    Ok(io::stdout().flush()?)
}
fn request() -> Result<Option<u32>> {
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().parse()?))
}

fn private_job() -> Result<OwnedHandle> {
    // Only the calling fixture joins this unnamed job. Its children inherit membership.
    unsafe {
        let handle = CreateJobObjectW(null_mut(), null_mut());
        if handle.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let job = OwnedHandle::from_raw_handle(handle);
        if AssignProcessToJobObject(handle, GetCurrentProcess()) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(job)
    }
}
fn members(job: &OwnedHandle) -> Result<BTreeSet<u32>> {
    // JOBOBJECT_BASIC_PROCESS_ID_LIST has a trailing ULONG_PTR array.
    // These fixtures have up to four members: host, broker, and two clients.
    #[derive(Default)]
    #[repr(C)]
    struct Members {
        assigned: u32,
        used: u32,
        ids: [usize; 4],
    }
    let mut list = Members::default();
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicProcessIdList,
            (&raw mut list).cast(),
            size_of::<Members>() as u32,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if list.used != list.assigned || list.used as usize > list.ids.len() {
        return Err("Incomplete fixture group".into());
    }
    Ok(list.ids[..list.used as usize]
        .iter()
        .map(|id| *id as u32)
        .collect())
}

fn host_pid() -> Result<u32> {
    use std::os::windows::ffi::OsStrExt;
    let path = env::current_dir()?.join("GateKit.dll");
    let stage = path.parent().ok_or("Missing lab stage")?;
    if stage
        .parent()
        .ok_or("Missing build directory")?
        .canonicalize()?
        != Path::new(ROOT).join("target").canonicalize()?
        || !stage
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("gatekit-lab-"))
        || gatekit_game::digest(&path)? != env::var("LAB_EXTENSION_SHA256")?
    {
        return Err("Use the sessions command with its own freshly built test extension".into());
    }
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // The lab owns the test DLL and its no-argument export. Keep this mapping
    // for the lifetime of this single controller, including child creation.
    unsafe {
        let dll = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let pid: unsafe extern "system" fn() -> u32 = std::mem::transmute(
            GetProcAddress(dll, c"GateKitHostPid".as_ptr().cast()).ok_or("Missing lab export")?,
        );
        Ok(pid())
    }
}

pub(super) fn role(role: &str, count: usize) -> Result<()> {
    if count > 2 {
        return Err("Expected zero to two matching clients in this fixture".into());
    }
    // A broken pipe protocol must not leave fixture children waiting forever.
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(30));
        process::exit(124)
    });
    let me = process::id();
    match role {
        "trial" => emit(trial()?)?,
        "client" => {
            let loaded =
                !unsafe { GetModuleHandleW(windows_sys::core::w!("GateKit.dll")) }.is_null();
            emit(json!({"client":me,"hasLibrary":loaded,"request":"hostPID"}))?;
            if let Some(id) = request()? {
                emit(json!({"client":me,"received":id}))?;
                request()?;
            }
        }
        "broker" => {
            let mut clients = (0..count)
                .map(|_| Peer::spawn("client", 1))
                .collect::<Result<Vec<_>>>()?;
            emit(json!(
                clients
                    .iter_mut()
                    .map(Peer::receive)
                    .collect::<Result<Vec<_>>>()?
            ))?;
            if let Some(id) = request()? {
                for c in &mut clients {
                    c.send(id)?
                }
                emit(json!(
                    clients
                        .iter_mut()
                        .map(Peer::receive)
                        .collect::<Result<Vec<_>>>()?
                ))?;
                request()?;
            }
            for c in &mut clients {
                c.close()?
            }
        }
        "host" => {
            let job = private_job()?;
            let pid = host_pid()?;
            if pid != me {
                return Err("Test library executed outside its expected process".into());
            }
            let mut broker = Peer::spawn("broker", count)?;
            let launcher = broker.0.id();
            emit(json!({"host":pid,"launcher":launcher,"requests":broker.receive()?}))?;
            if request()?.is_some() {
                let group = members(&job)?;
                let candidates: Vec<_> = group
                    .iter()
                    .copied()
                    .filter(|id| *id != me && *id != launcher)
                    .collect();
                let mut response = json!([]);
                let selected = if let [id] = candidates[..] {
                    broker.send(pid)?;
                    response = broker.receive()?;
                    Some(id)
                } else {
                    None
                };
                emit(json!({"group":group,"selected":selected,"response":response}))?;
                request()?;
            }
            broker.close()?;
        }
        "silent" => {
            request()?;
        }
        "short" => {
            // The orphan inherits the read end held open by the controller.
            let leaf = fixture("silent")?
                .stdin(Stdio::inherit())
                .stdout(Stdio::null())
                .spawn()?;
            emit(json!(leaf.id()))?;
            drop(leaf);
        }
        "orphan" => {
            let job = private_job()?;
            let mut launcher = Peer::spawn("short", 1)?;
            let expected = pid(&launcher.receive()?)?;
            // Child::wait would close stdin. Retain it until membership is observed.
            let writer = launcher.0.stdin.take();
            launcher.close()?;
            let group = members(&job)?;
            if group != BTreeSet::from([me, expected]) {
                return Err("Orphan identity mismatch".into());
            }
            drop(writer);
            let until = Instant::now() + Duration::from_secs(5);
            while members(&job)?.contains(&expected) {
                if Instant::now() > until {
                    return Err("Silent client did not exit on EOF".into());
                }
                thread::sleep(Duration::from_millis(10));
            }
            emit(
                json!({"host":me,"exitedLauncher":launcher.0.id(),"groupAfterExit":group,"silentClient":expected,"removedAfterExit":true}),
            )?;
        }
        _ => return Err("Unknown fixture role".into()),
    }
    Ok(())
}

fn pid(v: &Value) -> Result<u32> {
    Ok(v.as_u64().ok_or("Missing fixture PID")?.try_into()?)
}

fn trial() -> Result<Value> {
    let mut old = Peer::spawn("client", 1)?;
    let already = pid(&old.receive()?["client"])?;
    let mut runs = Vec::new();
    for count in [1, 1, 2, 0] {
        let mut host = Peer::spawn("host", count)?;
        let info = host.receive()?;
        runs.push((host, count, info));
    }
    let mut outside = Peer::spawn("broker", 1)?;
    let foreign = pid(&outside.receive()?[0]["client"])?;
    let mut seen = BTreeSet::from([already, foreign, outside.0.id()]);
    let mut reports = Vec::new();
    for (host, count, info) in &mut runs {
        host.send(1)?;
        let reply = host.receive()?;
        let mut expected = BTreeSet::from([host.0.id(), pid(&info["launcher"])?]);
        if info["host"] != host.0.id()
            || info["requests"]
                .as_array()
                .is_none_or(|a| a.len() != *count)
        {
            return Err("Unexpected session handshake".into());
        }
        for req in info["requests"].as_array().unwrap() {
            let client = pid(&req["client"])?;
            if req["hasLibrary"] != false || req["request"] != "hostPID" || !expected.insert(client)
            {
                return Err("Unexpected client handshake".into());
            }
            if *count == 1
                && (reply["selected"] != client
                    || reply["response"] != json!([{"client":client,"received":host.0.id()}]))
            {
                return Err("Child received an incorrect response".into());
            }
        }
        if !seen.is_disjoint(&expected)
            || reply["group"] != json!(expected)
            || (*count != 1 && (!reply["selected"].is_null() || reply["response"] != json!([])))
        {
            return Err("Ambiguous or overlapping fixture selection".into());
        }
        seen.extend(expected);
        info.as_object_mut()
            .unwrap()
            .extend(reply.as_object().ok_or("Invalid session reply")?.clone());
        reports.push(info.clone());
    }
    let mut orphan = Peer::spawn("orphan", 1)?;
    let closed = orphan.receive()?;
    orphan.close()?;
    for (mut host, _, _) in runs {
        host.close()?
    }
    old.close()?;
    outside.close()?;
    Ok(
        json!({"alreadyRunning":already,"outOfTree":foreign,"sessions":reports,"earlyLauncherExit":closed}),
    )
}

pub(super) fn run(root: &Path) -> Result<Value> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/launcher");
    let dll = root.join("GateKit.dll");
    let direct = root.join("DirectLab.exe");
    for (file, target, kind) in [
        ("test_extension.rs", &dll, "cdylib"),
        ("direct_lab.rs", &direct, "bin"),
    ] {
        output(
            Command::new("rustc")
                .current_dir(ROOT)
                .args(["--edition=2024", "--crate-type", kind])
                .arg(src.join(file))
                .arg("-o")
                .arg(target),
        )?;
    }
    let mut direct_runs = Vec::new();
    let mut trials = Vec::new();
    let digest = gatekit_game::digest(&dll)?;
    for n in 0..3 {
        let dir = root.join(format!("two installs {n}"));
        fs::create_dir(&dir)?;
        let copy = dir.join("DirectLab.exe");
        fs::copy(&direct, &copy)?;
        let reply = output(Command::new(copy).current_dir(&dir))?;
        let mut pids = BTreeSet::new();
        let mut rows = Vec::new();
        for line in reply.lines() {
            let parts: Vec<_> = line.split_whitespace().collect();
            let [install, renderer, id, time] = parts[..] else {
                return Err("Invalid direct reply".into());
            };
            if !pids.insert(id) {
                return Err("Direct fixture reused a live PID".into());
            }
            rows.push(json!({"install":install,"renderer":renderer,"pid":id,"creationTime":time}));
        }
        if rows.len() != 5 {
            return Err("Unexpected number of direct launches".into());
        }
        direct_runs.push(rows);
        let report = output(
            fixture("trial")?
                .current_dir(root)
                .env("LAB_EXTENSION_SHA256", &digest),
        )?;
        trials.push(serde_json::from_str::<Value>(&report)?);
    }
    Ok(json!({"direct":direct_runs,"launcher":trials}))
}
