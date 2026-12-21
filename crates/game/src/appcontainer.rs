//! One Windows AppContainer identity per Player workspace. AppContainer alone
//! is not evidence of store isolation. The caller owns profile admission,
//! view verification and the process lease.
use crate::{checked, inactive, player, profile, project, validate_tree, validate_writable_file};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        *,
    },
    Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::{SystemServices::ACCESS_ALLOWED_ACE_TYPE, Threading::GetCurrentProcess},
};
mod platform;
mod registration;
use gatekit_session::player_name;
use platform::*;
pub(crate) use registration::Registration;

use gatekit_session::saves::{PLAYER, VIEW};
const MODIFY: u32 = 0x1301bf;

/// The display process never owns profile mutations. Its parent services
/// typed operations over two private anonymous pipes.
pub struct DisplayProcess {
    pub requests: io::PipeReader,
    pub replies: io::PipeWriter,
    process: std::os::windows::io::OwnedHandle,
}

impl AsRawHandle for DisplayProcess {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.process.as_raw_handle()
    }
}

impl DisplayProcess {
    pub fn restricted() -> bool {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::OpenProcessToken;
        let mut token = std::ptr::null_mut();
        // Take ownership of a query-only handle on success.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let token = OwnedHandle::from_raw_handle(token);
            IsTokenRestricted(token.as_raw_handle()) != 0
        }
    }
    pub fn start() -> io::Result<Self> {
        use std::hash::{BuildHasher, RandomState};
        let id = RandomState::new().hash_one(std::process::id());
        let scope = Package::scope("GateKit display", id)?;
        let token = restrict(scope.sid, true)?;
        let image = std::env::current_exe()?;
        let dir = image
            .parent()
            .ok_or_else(|| io::Error::other("Missing display directory"))?;
        let (incoming, replies) = io::pipe()?;
        let (requests, outgoing) = io::pipe()?;
        let (errors, diagnostics) = io::pipe()?;
        platform::diagnostics(errors)?;
        let process = spawn_with_io(
            &image,
            "GateKit.exe __display",
            dir,
            Boundary::Restricted(&token),
            &[],
            None,
            &[
                incoming.as_raw_handle(),
                outgoing.as_raw_handle(),
                diagnostics.as_raw_handle(),
            ],
        )?;
        Ok(Self {
            requests,
            replies,
            process,
        })
    }
    pub fn finish(self) -> io::Result<()> {
        use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::*};
        drop(self.replies);
        drop(self.requests);
        let handle = self.process.as_raw_handle();
        let mut code = 0;
        // The process handle remains owned through both calls. EOF from
        // stdout may precede completion of process teardown.
        unsafe {
            if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            check(GetExitCodeProcess(handle, &mut code))?;
        }
        if code != 0 {
            return Err(io::Error::other(format!(
                "Display process exited with {code:#x}"
            )));
        }
        Ok(())
    }
}

pub struct Container {
    name: String,
    package: Package,
    sid: String,
    _routes: Vec<File>,
    base: PathBuf,
    home: PathBuf,
    local: PathBuf,
}

// Creation and reopening use the same policy. Pin the directory first to
// prevent replacement between checking the DACL and preparing the view.
fn pin_directory(path: &Path, owner: &str, package: &str, writable: bool) -> io::Result<File> {
    pin_access(path, owner, &[package], writable)
}

fn pin_access(path: &Path, owner: &str, readers: &[&str], writable: bool) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "Container route is not a private directory",
        ));
    }
    let mut actual_owner = std::ptr::null_mut();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    let invalid = || {
        io::Error::other(format!(
            "Unexpected container owner or permissions at {}",
            path.display()
        ))
    };
    // GetSecurityInfo provides an OS-owned, self-relative descriptor containing
    // both referenced objects. Keep the allocation live through the ACE walk.
    unsafe {
        let code = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut actual_owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        struct Descriptor(PSECURITY_DESCRIPTOR);
        impl Drop for Descriptor {
            fn drop(&mut self) {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
        let _allocation = Descriptor(descriptor);
        let mut control = 0;
        let mut revision = 0;
        check(GetSecurityDescriptorControl(
            descriptor,
            &mut control,
            &mut revision,
        ))?;
        if sid_string(actual_owner)? != owner
            || control & SE_DACL_PROTECTED == 0
            || dacl.is_null()
            || IsValidAcl(dacl) == 0
        {
            return Err(invalid());
        }
        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ,
            GenericExecute: FILE_GENERIC_EXECUTE,
            GenericWrite: FILE_GENERIC_WRITE,
            GenericAll: FILE_ALL_ACCESS,
        };
        let access = if writable {
            MODIFY
        } else {
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE
        };
        let mut expected = vec![("S-1-5-18", FILE_ALL_ACCESS), (owner, FILE_ALL_ACCESS)];
        expected.extend(readers.iter().map(|sid| (*sid, access)));
        for index in 0..u32::from((*dacl).AceCount) {
            let mut ace = std::ptr::null_mut();
            check(GetAce(dacl, index, &mut ace))?;
            let header = &*ace.cast::<ACE_HEADER>();
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
                || u32::from(header.AceFlags) != OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
                || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>()
            {
                return Err(invalid());
            }
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            let sid = sid_string((&raw mut (*ace).SidStart).cast())?;
            let mut mask = (*ace).Mask;
            MapGenericMask(&mut mask, &mapping);
            let position = expected
                .iter()
                .position(|&(key, rights)| key == sid && rights == mask)
                .ok_or_else(invalid)?;
            expected.swap_remove(position);
        }
        if !expected.is_empty() {
            return Err(invalid());
        }
    }
    Ok(file)
}

fn lock_view(base: &Path) -> io::Result<Option<File>> {
    let view = base.join(VIEW);
    match fs::symlink_metadata(&view) {
        Ok(_) => profile::lock(&view).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn owner_proof(name: &str, sid: &str) -> String {
    format!("GateKit Player\n{name}\n{sid}\n")
}

fn workspace_name(root: &Path, user: &str) -> io::Result<String> {
    let id = root.join("workspace.id");
    validate_writable_file(&id)?;
    let id = fs::read_to_string(id)?;
    let path = root
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid workspace path"))?;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(io::Error::other("Invalid workspace identity"));
    }
    // This hash domain is part of the Windows package identity. Changing
    // it would select another SID and another private home.
    let key = format!("GateKit Player v1\n{user}\n{path}\n{id}");
    let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
    Ok(format!("gatekit.player.{}", &hash[..24]))
}

/// Permit the exact controller-owned nested game view only. A general
/// nested workspace must never gain access to another profile.
pub(crate) fn owns_view(root: &Path, destination: &Path, game: &Path) -> io::Result<bool> {
    if !destination.ends_with(VIEW) || shared_source(root)? != game {
        return Ok(false);
    }
    let ac = Container::reopen(root)?;
    Ok(ac.base().join(VIEW) == destination)
}

pub(crate) fn shared_source(root: &Path) -> io::Result<PathBuf> {
    let path = root.join("shared-install.txt");
    validate_writable_file(&path)?;
    let pin = fs::read_to_string(path)?;
    let mut lines = pin.lines();
    if lines.next() != Some(crate::profile::INSTALL_MARKER) {
        return Err(io::Error::other("Unknown shared installation record"));
    }
    let source = Path::new(
        lines
            .next()
            .ok_or_else(|| io::Error::other("Missing installation path"))?,
    );
    if !source.is_absolute() || source != profile::resolve(source)? {
        return Err(io::Error::other("Installation path is not canonical"));
    }
    Ok(source.into())
}

fn local_path(path: &Path) -> io::Result<&Path> {
    let dos = path
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .filter(|s| s.as_bytes().get(1..3) == Some(b":\\") && s.as_bytes()[0].is_ascii_alphabetic())
        .ok_or_else(|| io::Error::other("Expected a canonical local drive path"))?;
    let dos = Path::new(dos);
    if profile::resolve(dos)? != path || !same_file::is_same_file(dos, path)? {
        return Err(io::Error::other("Local path identity mismatch"));
    }
    Ok(dos)
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    if let Err(err) = fs::create_dir(path)
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err);
    }
    if !checked(path)?.is_dir() {
        return Err(io::Error::other("Expected a private directory"));
    }
    Ok(())
}

impl Container {
    /// Provision the local folder while holding the workspace lease.
    /// Windows registration is limited to the running game.
    pub fn open(root: &Path) -> io::Result<Self> {
        let source = profile::verify(root)?;
        if shared_source(root)? != source {
            return Err(io::Error::other("Installation path changed"));
        }
        Self::bind(
            root,
            &source,
            true,
            identity(unsafe { GetCurrentProcess() }, false)?,
        )
    }

    /// Read-only lookup for UI operations. Never authorizes game startup.
    pub fn reopen(root: &Path) -> io::Result<Self> {
        Self::reopen_for(root, identity(unsafe { GetCurrentProcess() }, false)?)
    }

    /// The network service verifies the same private directories while
    /// impersonating the pipe client. The process token belongs to SCM.
    pub(crate) fn reopen_for(root: &Path, owner: String) -> io::Result<Self> {
        Self::bind(root, &shared_source(root)?, false, owner)
    }

    /// Recovery runs under the view lock before the named workspace can be
    /// opened. Derive Home only from the fixed view layout and OS identity.
    /// Never accept a destination or a registration name from a journal.
    pub(crate) fn from_view(view: &Path) -> io::Result<Option<Self>> {
        let Some(base) = view.parent().and_then(Path::parent) else {
            return Ok(None);
        };
        if !view.ends_with(VIEW) {
            return Ok(None);
        }
        let Some(storage) = base.parent().filter(|p| p.ends_with("AC")) else {
            return Err(io::Error::other("Missing game view owner"));
        };
        let root = storage
            .parent()
            .ok_or_else(|| io::Error::other("Missing private profile owner"))?;
        let ac = Self::reopen(root)?;
        if ac.base != base || profile::resolve(view)? != view {
            return Err(io::Error::other("Unexpected container installation route"));
        }
        local_path(view)?;
        Ok(Some(ac))
    }

    fn bind(root: &Path, source: &Path, provision: bool, owner: String) -> io::Result<Self> {
        let workspace = profile::resolve(root)?;
        let name = workspace_name(&workspace, &owner)?;
        local_path(source)?;
        local_path(&workspace)?;
        let storage = workspace.join("AC");
        if !checked(&storage)?.is_dir() {
            return Err(io::Error::other("Missing isolated profile storage"));
        }
        for dir in ["Home", "Game", "Temp"] {
            match fs::symlink_metadata(workspace.join(dir)) {
                Ok(_) => return Err(io::Error::other("Multiple data roots in one profile")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let mut routes = player::hold_route(&storage)?;
        let base = storage.join(&name["gatekit.player.".len()..]);
        let fresh = provision && !base.try_exists()?;
        let package = Package::ephemeral(&name)?;
        let sid = unsafe { sid_string(package.sid)? };
        let marker = base.join("owner.txt");
        let proof = owner_proof(&name, &sid);
        let home = base.join("Home");
        if fresh {
            directory(&base, &owner, &format!("(A;OICI;GRGX;;;{sid})"))?;
        }
        routes.push(pin_directory(&base, &owner, &sid, false)?);
        if fresh {
            let mut file = File::create_new(&marker)?;
            file.write_all(proof.as_bytes())?;
            file.sync_all()?;
        }
        if profile::resolve(&base)? != base {
            return Err(io::Error::other("Unexpected container route"));
        }
        validate_writable_file(&marker)?;
        if fs::metadata(&marker)?.len() != proof.len() as u64
            || fs::read_to_string(marker)? != proof
        {
            return Err(io::Error::other("Container ownership mismatch"));
        }
        for (name, writable) in [("Code", false), ("GameView", true)] {
            match pin_directory(&base.join(name), &owner, &sid, writable) {
                Ok(file) => routes.push(file),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        // A previous Player can have exited while its renderer and lease are
        // still active. This view has its own workspace identity and job.
        let _view = if provision { lock_view(&base)? } else { None };
        if provision && !home.try_exists()? {
            directory(&home, &owner, &format!("(A;OICI;{MODIFY:#x};;;{sid})"))?;
        }
        routes.push(pin_directory(&home, &owner, &sid, true)?);
        let local = local_data(&home)?;
        let result = Self {
            name,
            package,
            sid,
            _routes: routes,
            base,
            home,
            local,
        };
        if provision {
            validate_tree(&result.home, true)?;
            result.prepare_home()?;
        }
        if profile::resolve(&result.player())? != result.player() {
            return Err(io::Error::other("Unexpected player data route"));
        }
        Ok(result)
    }

    fn prepare_home(&self) -> io::Result<()> {
        // Windows resolves LocalAppData and LocalLow inside Packages/<name>/AC.
        for target in [
            self.home.join("Temp"),
            self.home.join("Documents"),
            self.home.join("AppData/Roaming"),
            self.home.join("AppData/LocalLow"),
            self.local.join("Temp"),
            self.player().join("PlayerProfiles/Public/Savegames/Story"),
            self.player().join("LevelCache"),
            self.player().join("Temp"),
            self.player().join("Mods"),
            self.player().join("Stats"),
        ] {
            for dir in target
                .ancestors()
                .take_while(|p| *p != self.home)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                ensure_directory(dir)?;
            }
        }
        Ok(())
    }

    pub fn base(&self) -> &Path {
        &self.base
    }
    pub fn home(&self) -> &Path {
        &self.home
    }
    pub fn local(&self) -> &Path {
        &self.local
    }
    pub fn player(&self) -> PathBuf {
        self.local.join(PLAYER)
    }
    pub fn sid(&self) -> &str {
        &self.sid
    }
    pub fn name(&self) -> &str {
        &self.name
    }

    /// A controller can crash after Windows creates the package but before
    /// a durable receipt exists. The operator must verify the folder identity
    /// and supply it explicitly. Normal launches never adopt such a package.
    pub fn orphan(root: &Path, retire: Option<&str>) -> io::Result<serde_json::Value> {
        let _owner = profile::lock(root)?;
        let ac = Self::reopen(root)?;
        let _view = lock_view(ac.base())?;
        if !matches!(fs::symlink_metadata(ac.base.join("registration.txt")),
            Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Err(io::Error::other(
                "A registered session must be recovered by Player",
            ));
        }
        let package = Package::existing(ac.name())?;
        if unsafe { sid_string(package.sid)? } != ac.sid {
            return Err(io::Error::other("Windows profile SID mismatch"));
        }
        let id = registration::folder_id(&package.folder)?;
        registration::check_cache(&package.folder)?;
        if let Some(expected) = retire {
            if id != expected || registration::folder_id(&package.folder)? != id {
                return Err(io::Error::other("Windows profile identity changed"));
            }
            package.delete_verified()?;
        }
        Ok(
            serde_json::json!({"name":ac.name(),"id":id,"folder":package.folder,"retired":retire.is_some()}),
        )
    }

    /// Create a fresh direct child with an inheritable, protected DACL. Do
    /// not add permissions to existing paths or change the source install.
    pub fn create_directory(&self, path: &Path, writable: bool) -> io::Result<()> {
        if path.parent() != Some(&self.base) {
            return Err(io::Error::other("Expected a direct child of the container"));
        }
        project::component(path.file_name().and_then(OsStr::to_str).unwrap_or_default())?;
        if !matches!(
            (path.file_name().and_then(OsStr::to_str), writable),
            (Some("GameView"), true) | (Some("Code"), false)
        ) {
            return Err(io::Error::other("Invalid container directory policy"));
        }
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let access = if writable {
            format!("{MODIFY:#x}")
        } else {
            "GRGX".into()
        };
        let created = directory(path, &owner, &format!("(A;OICI;{access};;;{})", self.sid));
        if created.is_ok() || matches!(&created, Err(e) if e.kind() == io::ErrorKind::AlreadyExists)
        {
            pin_directory(path, &owner, &self.sid, writable)?;
        }
        created
    }

    pub(crate) fn desktop(&self) -> io::Result<inactive::Desktop> {
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        inactive::Desktop::for_container(&owner, &self.sid)
    }

    pub(crate) fn spawn_on(
        &self,
        cmd: &Command,
        desk: Option<&inactive::Desktop>,
        registration: &Registration,
        network: crate::firewall::Network,
    ) -> io::Result<inactive::Renderer> {
        let image = profile::resolve(Path::new(cmd.get_program()))?;
        let dir = profile::resolve(
            cmd.get_current_dir()
                .ok_or_else(|| io::Error::other("Missing renderer directory"))?,
        )?;
        if dir != self.base.join(VIEW).join("Game/bin") || image.parent() != Some(&dir) {
            return Err(io::Error::other("Renderer outside the container view"));
        }
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let _view = pin_directory(&self.base.join("GameView"), &owner, &self.sid, true)?;
        let _code = pin_directory(&self.base.join("Code"), &owner, &self.sid, false)?;
        player::verify_renderer(&image)?;
        let exe = local_path(&image)?;
        let cwd = local_path(&dir)?;
        let mut line = Vec::new();
        inactive::argument(exe.as_os_str(), &mut line);
        for arg in cmd.get_args() {
            line.push(b' ' as u16);
            inactive::argument(arg, &mut line);
        }
        if !cmd.get_args().any(|arg| arg == "-externalcrashhandler") {
            line.extend(" -externalcrashhandler".encode_utf16());
        }
        if line.contains(&0) {
            return Err(io::Error::other("NUL in renderer arguments"));
        }
        let line = String::from_utf16(&line).map_err(io::Error::other)?;
        let vars = player_environment(cmd, &registration.home(self.base())?)?;
        let package = &self.package;
        let name = desk
            .map(|desk| desk.container_name(&self.sid))
            .transpose()?;
        let process = if network.lan || network.internet {
            spawn(
                exe,
                &line,
                cwd,
                Boundary::Container {
                    package,
                    lpac: false,
                    lan: network.lan,
                    internet: network.internet,
                },
                &vars,
                name.as_deref(),
            )?
        } else if let Some(name) = name {
            create_child_on(exe, &line, cwd, package, &vars, false, Some(&name))?
        } else {
            create_child(exe, &line, cwd, package, &vars, false)?
        };
        let pid = observe_identity(process.as_raw_handle(), &image, &self.sid)?;
        Ok(inactive::Renderer::Private { pid, process })
    }
}

fn player_environment(cmd: &Command, home: &Path) -> io::Result<Vec<u16>> {
    let mut extra = Vec::new();
    for key in [
        "GATEKIT_PLAN",
        "GATEKIT_SESSION",
        "GATEKIT_PROFILE",
        "SDL_DYNAMIC_API",
    ] {
        let value = cmd
            .get_envs()
            .find_map(|(k, v)| (k == key).then_some(v).flatten())
            .filter(|v| !v.is_empty() && !v.as_encoded_bytes().contains(&0))
            .ok_or_else(|| {
                io::Error::other(format!("Missing or invalid container variable {key}"))
            })?;
        extra.push((key, value));
    }
    if cmd
        .get_envs()
        .any(|(key, value)| key == "GATEKIT_CAPTURE_DIR" && value.is_some())
    {
        for key in [
            "GATEKIT_CAPTURE_DIR",
            "VK_LAYER_PATH",
            "VK_LOADER_LAYERS_ENABLE",
        ] {
            let value = cmd
                .get_envs()
                .find_map(|(k, v)| (k == key).then_some(v).flatten())
                .filter(|v| !v.is_empty() && !v.as_encoded_bytes().contains(&0))
                .ok_or_else(|| io::Error::other("Incomplete Vulkan capture settings"))?;
            extra.push((key, value));
        }
    }
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            for allowed in [
                "SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN",
                "GATEKIT_MODDED_ACHIEVEMENTS",
            ] {
                if key == allowed {
                    extra.push((allowed, value));
                }
            }
        }
    }
    environment(home, &extra)
}

pub fn current_user_sid() -> io::Result<String> {
    // The caller's pseudo-handle is valid throughout the query.
    identity(unsafe { GetCurrentProcess() }, false)
}

/// Called with the workspace lock before any profile operation can write.
pub(crate) fn recover_registration(workspace: &Path) -> io::Result<()> {
    let storage = workspace.join("AC");
    if !storage.try_exists()? {
        return Ok(());
    }
    checked(&storage)?;
    let owner = identity(unsafe { GetCurrentProcess() }, false)?;
    let name = workspace_name(workspace, &owner)?;
    let base = storage.join(&name["gatekit.player.".len()..]);
    if !base.try_exists()? {
        return Ok(());
    }
    checked(&base)?;
    if base.join("registration.txt").try_exists()? {
        let _view = lock_view(&base)?;
        Registration::recover(&name, &base)?;
    }
    Ok(())
}

/// A dead controller may leave its registration behind until the renderer
/// exits. Only the verified view's workspace can recover that registration.
pub(crate) fn recover_lease(view: &Path) -> io::Result<()> {
    let Some(base) = view.parent().and_then(Path::parent) else {
        return Ok(());
    };
    if !view.ends_with(VIEW)
        || player_name(base).is_none()
        || !base.join("registration.txt").try_exists()?
    {
        return Ok(());
    }
    let workspace = base
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("Missing profile for finished lease"))?;
    let _guard = profile::lock(workspace)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // No registration, launch, user profile, or changes to an existing ACL.
    const PACKAGE: &str = "S-1-15-2-41-42-43-44-45-46-47";

    #[test]
    fn scoped_monitor_checks_the_inactive_desktop() -> io::Result<()> {
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let desk = inactive::Desktop::for_container(&owner, PACKAGE)?;
        assert!(desk.container_name("S-1-15-2-48").is_err());
        assert!(inactive::Desktop::verify_thread(desk.name()).is_err());
        let expected = desk.name();
        desk.on_thread(|| inactive::Desktop::verify_thread(expected))?;
        assert!(inactive::Desktop::verify_thread(expected).is_err());
        desk.verify()
    }

    #[test]
    #[ignore = "Registers and retires one disposable Windows AppContainer"]
    fn inert_private_desktop_launch() -> io::Result<()> {
        use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::*};
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let mut package = Package::register(format!("gatekit.desktop.{}", profile::unique()?))?;
        let sid = unsafe { sid_string(package.sid)? };
        let desk = inactive::Desktop::for_container(&owner, &sid)?;
        let cwd = profile::resolve(&package.folder.join("AC"))?;
        let exe = cwd.join("desktop-fixture.exe");
        io::copy(
            &mut File::open(std::env::current_exe()?)?,
            &mut File::create_new(&exe)?,
        )?;
        let vars = environment(&cwd, &[("GATEKIT_DESKTOP", OsStr::new(desk.name()))])?;
        let line = "desktop-fixture.exe --ignored --exact appcontainer::tests::inert_window_child --nocapture";
        let process = create_child_on(
            &exe,
            line,
            &cwd,
            &package,
            &vars,
            false,
            Some(&desk.container_name(&sid)?),
        )?;
        let handle = process.as_raw_handle();
        observe_identity(handle, &exe, &sid)?;
        let mut code = 0;
        unsafe {
            if WaitForSingleObject(handle, 15000) != WAIT_OBJECT_0 {
                // Only the disposable inert copy created by this test.
                TerminateProcess(handle, 1);
                WaitForSingleObject(handle, 5000);
                return Err(io::Error::other("Inert desktop test timed out"));
            }
            check(GetExitCodeProcess(handle, &mut code))?;
        }
        drop(process);
        assert_eq!(code, 0, "Inert renderer exited {code:#x}");
        assert_eq!(fs::read_to_string(cwd.join("window-ok"))?, sid);
        desk.verify()?;
        package.retire()
    }

    #[test]
    #[ignore = "Inert AppContainer child"]
    fn inert_window_child() -> io::Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let sid = gatekit_session::current_sid()?
            .ok_or_else(|| io::Error::other("Missing AppContainer SID"))?;
        let expected = std::env::var("GATEKIT_DESKTOP").map_err(io::Error::other)?;
        inactive::Desktop::verify_thread(&expected)?;
        // Hidden static window, no messages or input sent to any other window.
        unsafe {
            let window = CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                std::ptr::null(),
                WS_DISABLED,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            check(DestroyWindow(window))?;
        }
        File::create_new("window-ok")?.write_all(sid.as_bytes())
    }

    fn fixture_parent() -> io::Result<PathBuf> {
        let target = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        Ok(target.join(format!("container-policy-{}", profile::unique()?)))
    }

    #[test]
    fn game_view_requires_a_valid_owner() -> io::Result<()> {
        let root = fixture_parent()?;
        assert!(Container::from_view(&root.join(VIEW)).is_err());
        assert!(Container::from_view(&root.join("AC/foreign").join(VIEW)).is_err());
        assert!(Container::from_view(&root)?.is_none());
        Ok(())
    }

    #[test]
    fn require_owner_package_rights_and_inheritance() -> io::Result<()> {
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        for (access, readable, writable) in [
            (format!("(A;OICI;GRGX;;;{PACKAGE})"), true, false),
            (format!("(A;OICI;{MODIFY:#x};;;{PACKAGE})"), false, true),
            (
                format!("(A;OICI;GRGX;;;{PACKAGE})(A;OICI;GR;;;WD)"),
                false,
                false,
            ),
            (format!("(A;;GRGX;;;{PACKAGE})"), false, false),
            (format!("(A;OICI;FA;;;{PACKAGE})"), false, false),
        ] {
            let path = fixture_parent()?;
            directory(&path, &owner, &access)?;
            let read = pin_directory(&path, &owner, PACKAGE, false).map(drop);
            let write = pin_directory(&path, &owner, PACKAGE, true).map(drop);
            let wrong_owner = pin_directory(&path, "S-1-5-18", PACKAGE, false).is_err();
            let wrong_sid = pin_directory(&path, &owner, "S-1-15-2-49", false).is_err();
            fs::remove_dir(path)?;
            assert_eq!(read.is_ok(), readable, "{access}: {read:?}");
            assert_eq!(write.is_ok(), writable, "{access}: {write:?}");
            assert!(wrong_owner && wrong_sid);
        }
        Ok(())
    }

    #[test]
    fn game_view_lease_excludes_home_provisioning() -> io::Result<()> {
        let base = fixture_parent()?;
        fs::create_dir(&base)?;
        let view = base.join(VIEW);
        assert!(lock_view(&base)?.is_none());
        fs::create_dir_all(&view)?;
        File::create_new(view.join("session.lock"))?;
        File::create_new(view.join("workspace.id"))?.write_all(profile::unique()?.as_bytes())?;
        let lock = profile::lock(&view)?;
        let result = lock_view(&base);
        drop(lock);
        let recovered = lock_view(&base)?.is_some();
        for file in ["session.lock", "workspace.id"] {
            fs::remove_file(view.join(file))?;
        }
        fs::remove_dir(view)?;
        fs::remove_dir(base.join("GameView"))?;
        fs::remove_dir(base)?;
        assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock));
        assert!(recovered);
        Ok(())
    }
}
