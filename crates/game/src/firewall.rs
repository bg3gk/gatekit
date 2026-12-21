//! Explicit, per-profile inbound rules. Never change the machine's firewall
//! settings, notifications, outbound policy or rules for the installed game.
use crate::{
    appcontainer::Container,
    fail,
    profile_shot::{drive_path, pin, pin_profile, verify_image},
    validate_private_handle,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, RPC_E_CHANGED_MODE, VARIANT_FALSE, VARIANT_TRUE},
        NetworkManagement::WindowsFirewall::*,
        System::{Com::*, Ole::IEnumVARIANT, Variant::VARIANT},
    },
    core::{BSTR, HRESULT, Interface},
};
use windows_sys::Win32::{
    Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0},
    System::Threading::{GetExitCodeProcess, WaitForSingleObject},
    UI::{Shell::*, WindowsAndMessaging::SW_HIDE},
};

const GROUP: &str = "GateKit private BG3 profiles";
const NETWORK_GROUP: &str = "GateKit BG3 private network";
const ENGINES: [&str; 2] = ["bg3_dx11.exe", "bg3.exe"];

struct Scope {
    root: PathBuf,
    container_key: Option<String>,
    rules: Vec<Rule>,
    opposite: Vec<Rule>,
    _held: Vec<File>,
}

fn pin_marker(root: &Path, name: &str) -> io::Result<File> {
    let path = root.join(name);
    let marker = pin(&path, false)?;
    validate_private_handle(&marker, &path)?;
    Ok(marker)
}

fn workspace_id(root: &Path, held: &mut Vec<File>) -> io::Result<String> {
    let marker = pin_marker(root, "workspace.id")?;
    let mut id = String::new();
    (&marker).take(97).read_to_string(&mut id)?;
    if id.len() > 96
        || !id.split_once('-').is_some_and(|(a, b)| {
            [a, b]
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        return Err(fail("Invalid GateKit profile identity"));
    }
    held.push(marker);
    Ok(id)
}

fn installation_pin(root: &Path, held: &mut Vec<File>) -> io::Result<String> {
    let marker = pin_marker(root, "shared-install.txt")?;
    let mut record = String::new();
    (&marker).take(4097).read_to_string(&mut record)?;
    let mut lines = record.lines();
    if record.len() > 4096 || lines.next() != Some("gatekit-shared-install-v1") {
        return Err(fail("Invalid profile installation record"));
    }
    let source = Path::new(lines.next().unwrap_or_default());
    if !source.is_absolute()
        || source
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(fail("Expected a local installation path"));
    }
    // Reject network and device names before Container::reopen resolves the route.
    drive_path(source)?;
    held.push(marker);
    Ok(record)
}

// A container owns the fixed projection under its SID-bound base. Never
// take a view path, executable or package identity from the helper arguments.
fn container_view(
    root: &Path,
    held: &mut Vec<File>,
    original_id: &str,
    record: &str,
    future: bool,
) -> io::Result<(PathBuf, String)> {
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    crate::project::component(name)?;
    if name.starts_with(".gatekit-") {
        return Err(fail("Reserved workspace name"));
    }
    crate::validate_writable_file(&root.join("session.lock"))?;
    let container = Container::reopen(root)?;
    held.push(pin_marker(container.base(), "owner.txt")?);
    let expected = container.base().join("GameView").join("Workspace");
    if future {
        // The private view may not exist until the first launch. Derive its
        // exact location from the verified container, pinning existing parents.
        let mut dir = container.base().to_owned();
        for part in ["GameView", "Workspace", "Game", "bin"] {
            dir.push(part);
            match pin(&dir, true) {
                Ok(file) => held.push(file),
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e),
            }
        }
        return Ok((drive_path(&expected)?, container.sid().into()));
    }
    let (view, pins) = pin_profile(&expected)?;
    held.extend(pins);
    // The handles above now pin the entire route, including the ownership
    // proof. Recheck the SID, owner, private DACLs and workspace binding.
    let verified = Container::reopen(root)?;
    if verified.sid() != container.sid()
        || verified.base() != container.base()
        || std::fs::canonicalize(&view)? != expected
        || workspace_id(&view, held)? == original_id
        || installation_pin(&view, held)? != record
    {
        return Err(fail("Container identity or installation mismatch"));
    }
    let game = view.join("Game");
    held.push(pin(&game, true)?);
    held.push(pin_marker(&game, ".gatekit-base.json")?);
    let source = Path::new(record.lines().nth(1).unwrap_or_default());
    if crate::installation::source(&view)? != source
        || source.starts_with(container.base())
        || container.base().starts_with(source)
    {
        return Err(fail("Unexpected container installation owner"));
    }
    Ok((view, container.sid().into()))
}

impl Scope {
    fn open(root: &Path) -> io::Result<Self> {
        Self::resolve(root, false)
    }

    // Re-derive every path in the privileged process. Never accept an executable,
    // rule name or policy from the command line.
    fn resolve(root: &Path, container: bool) -> io::Result<Self> {
        Self::select(root, container, false)
    }

    fn select(root: &Path, container: bool, network: bool) -> io::Result<Self> {
        if network && !container {
            return Err(fail("Network rules require a GateKit container"));
        }
        if !root.is_absolute() {
            return Err(fail("Expected an absolute profile path"));
        }
        let (root, mut held) = pin_profile(root)?;
        let root = drive_path(&std::fs::canonicalize(root)?)?;
        if root.to_str().is_none_or(|s| s.contains(['"', '*', '?']))
            || (!network
                && (root
                    .parent()
                    .and_then(Path::file_name)
                    .is_none_or(|s| !s.eq_ignore_ascii_case("Profiles"))
                    || root.as_os_str().as_encoded_bytes().contains(&b'%')))
        {
            return Err(fail("Expected a local named GateKit profile"));
        }
        let id = workspace_id(&root, &mut held)?;
        let (view, sid) = if container {
            let record = installation_pin(&root, &mut held)?;
            container_view(&root, &mut held, &id, &record, network)?
        } else {
            held.push(pin_marker(&root, "shared-install.txt")?);
            (root.clone(), String::new())
        };
        let mut scope = Self::for_view(root, &id, &view, &sid, network);
        if network {
            scope._held = held;
            return Ok(scope);
        }
        let game = view.join("Game");
        held.push(pin(&game, true)?);
        let base = crate::installation::Base::read(&game)?;
        for name in ENGINES {
            let path = game.join("bin").join(name);
            let (_, digest, handles) = verify_image(&view, held, &path)?;
            held = handles;
            crate::validate_writable_file(&path)?;
            if base.bin[name] != digest
                || container
                    && !include_str!("../../session/fixtures/stock-bin-27290467.sha256")
                        .lines()
                        .any(|line| line.split_once(' ') == Some((digest.as_str(), name)))
            {
                return Err(fail(
                    "Private renderer differs from this profile's game base",
                ));
            }
        }
        scope._held = held;
        Ok(scope)
    }

    fn for_view(root: PathBuf, id: &str, view: &Path, sid: &str, network: bool) -> Self {
        let key = Sha256::digest(format!("{id}\n{}", view.display()).as_bytes());
        let pair = |allow| {
            ENGINES
                .into_iter()
                .map(|name| Rule {
                    name: if allow {
                        format!("GateKit {name} private UDP {sid}")
                    } else {
                        format!("GateKit {name} inbound {key:x}")
                    },
                    network: allow,
                    application: view
                        .join("Game")
                        .join("bin")
                        .join(name)
                        .display()
                        .to_string(),
                })
                .collect()
        };
        Self {
            root,
            container_key: (!sid.is_empty()).then(|| format!("{key:x}")),
            rules: pair(network),
            opposite: if sid.is_empty() {
                vec![]
            } else {
                pair(!network)
            },
            _held: vec![],
        }
    }
}

struct Com(bool);
impl Com {
    fn init() -> io::Result<Self> {
        // One apartment for this CLI command. Release all interfaces first.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok().map_err(io::Error::other)?;
        Ok(Self(true))
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

struct Rule {
    name: String,
    application: String,
    network: bool,
}

impl Rule {
    fn build(&self) -> windows::core::Result<INetFwRule> {
        // Configure an unattached object before adding it to the policy.
        unsafe {
            let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
            r.SetName(&BSTR::from(&self.name))?;
            r.SetGrouping(&BSTR::from(if self.network {
                NETWORK_GROUP
            } else {
                GROUP
            }))?;
            r.SetApplicationName(&BSTR::from(&self.application))?;
            r.SetDirection(NET_FW_RULE_DIR_IN)?;
            if self.network {
                // INetFwRules::Add does not support LocalAppPackageId. The
                // program filter is the exact private image in this view.
                r.SetProfiles(NET_FW_PROFILE2_PRIVATE.0)?;
                r.SetProtocol(NET_FW_IP_PROTOCOL_UDP.0)?;
                r.SetLocalPorts(&"*".into())?;
                r.SetRemotePorts(&"*".into())?;
                r.SetLocalAddresses(&"*".into())?;
                r.SetRemoteAddresses(&"LocalSubnet".into())?;
                r.SetInterfaceTypes(&"All".into())?;
                r.SetEdgeTraversal(VARIANT_FALSE)?;
                r.SetAction(NET_FW_ACTION_ALLOW)?;
            } else {
                r.SetAction(NET_FW_ACTION_BLOCK)?;
                r.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
                r.SetProtocol(NET_FW_IP_PROTOCOL_ANY.0)?;
            }
            r.SetEnabled(VARIANT_TRUE)?;
            Ok(r)
        }
    }
    fn matches(&self, r: &INetFwRule) -> windows::core::Result<bool> {
        unsafe {
            if r.Name()? != self.name
                || !r
                    .ApplicationName()?
                    .to_string()
                    .eq_ignore_ascii_case(&self.application)
                || r.Direction()? != NET_FW_RULE_DIR_IN
                || r.Enabled()? != VARIANT_TRUE
            {
                return Ok(false);
            }
            if !self.network {
                return Ok(r.Grouping()? == GROUP
                    && r.Action()? == NET_FW_ACTION_BLOCK
                    && r.Profiles()? == NET_FW_PROFILE2_ALL.0
                    && r.Protocol()? == NET_FW_IP_PROTOCOL_ANY.0);
            }
            let rule: INetFwRule3 = r.cast()?;
            Ok(r.Grouping()? == NETWORK_GROUP
                && r.Action()? == NET_FW_ACTION_ALLOW
                && r.Profiles()? == NET_FW_PROFILE2_PRIVATE.0
                && r.Protocol()? == NET_FW_IP_PROTOCOL_UDP.0
                && r.LocalPorts()? == "*"
                && r.RemotePorts()? == "*"
                && r.LocalAddresses()? == "*"
                && r.RemoteAddresses()?
                    .to_string()
                    .eq_ignore_ascii_case("LocalSubnet")
                && r.InterfaceTypes()?.to_string().eq_ignore_ascii_case("All")
                && r.Interfaces()?.is_empty()
                && r.ServiceName()?.is_empty()
                && rule.EdgeTraversalOptions()? == NET_FW_EDGE_TRAVERSAL_TYPE_DENY.0
                && rule.LocalAppPackageId()?.is_empty()
                && rule.SecureFlags()? == 0)
        }
    }
    fn present(&self, rules: &INetFwRules) -> io::Result<bool> {
        // Add can replace a same-name rule. Only ERROR_FILE_NOT_FOUND counts
        // as absence. An edited or unrelated rule must remain untouched.
        match unsafe { rules.Item(&BSTR::from(&self.name)) } {
            Ok(rule) if self.matches(&rule).map_err(io::Error::other)? => Ok(true),
            Ok(_) => Err(fail(&format!(
                "Refusing to change conflicting firewall rule: {}",
                self.name
            ))),
            Err(e) if e.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) => Ok(false),
            Err(e) => Err(io::Error::other(e)),
        }
    }
    fn set(&self, rules: &INetFwRules, desired: bool) -> io::Result<bool> {
        if self.present(rules)? == desired {
            return Ok(false);
        }
        unique(rules, &[(self, !desired)])?;
        if desired {
            let rule = self.build().map_err(io::Error::other)?;
            unsafe { rules.Add(&rule) }.map_err(io::Error::other)?;
        } else {
            unsafe { rules.Remove(&BSTR::from(&self.name)) }.map_err(io::Error::other)?;
        }
        Ok(true)
    }
}

fn policy() -> io::Result<INetFwPolicy2> {
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }.map_err(io::Error::other)
}

// Item alone can hide duplicate display names. Removal addresses a name,
// so reject an ambiguous collection before touching either rule.
fn unique(rules: &INetFwRules, specs: &[(&Rule, bool)]) -> io::Result<()> {
    let items: IEnumVARIANT = unsafe { rules._NewEnum() }
        .and_then(|v| v.cast())
        .map_err(io::Error::other)?;
    let mut counts = vec![0usize; specs.len()];
    loop {
        let mut row = [VARIANT::default()];
        let mut fetched = 0;
        // The enumerator fills one initialized VARIANT. Drop clears it.
        unsafe { items.Next(&mut row, &mut fetched) }
            .ok()
            .map_err(io::Error::other)?;
        if fetched == 0 {
            break;
        }
        let dispatch = IDispatch::try_from(&row[0]).map_err(io::Error::other)?;
        let rule: INetFwRule = dispatch.cast().map_err(io::Error::other)?;
        let name = unsafe { rule.Name() }
            .map_err(io::Error::other)?
            .to_string();
        for ((spec, _), count) in specs.iter().zip(&mut counts) {
            if name.eq_ignore_ascii_case(&spec.name) {
                *count += 1;
            }
        }
    }
    for ((spec, expected), count) in specs.iter().zip(counts) {
        if count != usize::from(*expected) {
            return Err(fail(&format!("Ambiguous firewall rule: {}", spec.name)));
        }
    }
    Ok(())
}

struct State {
    installed: Vec<bool>,
    opposite: bool,
    override_policy: bool,
    blocked_by_policy: bool,
}
impl State {
    fn ready(&self) -> bool {
        !self.opposite
            && !self.override_policy
            && !self.blocked_by_policy
            && self.installed.iter().all(|p| *p)
    }
    fn require_install(&self) -> io::Result<()> {
        if self.opposite {
            return Err(fail(
                "Remove the opposing GateKit firewall rules for this profile first",
            ));
        }
        if self.override_policy || self.blocked_by_policy {
            return Err(fail(
                "Windows policy overrides the requested firewall rules",
            ));
        }
        Ok(())
    }
}

fn state(scope: &Scope, policy: &INetFwPolicy2) -> io::Result<State> {
    let rules = unsafe { policy.Rules() }.map_err(io::Error::other)?;
    let mut installed = Vec::new();
    for rule in &scope.rules {
        installed.push(rule.present(&rules)?);
    }
    if installed.contains(&true) {
        let selected = scope
            .rules
            .iter()
            .zip(installed.iter().copied())
            .collect::<Vec<_>>();
        unique(&rules, &selected)?;
    }
    let mut opposite = false;
    for rule in &scope.opposite {
        opposite |= rule.present(&rules)?;
    }
    let override_policy = unsafe { policy.LocalPolicyModifyState() }.map_err(io::Error::other)?
        == NET_FW_MODIFY_STATE_GP_OVERRIDE;
    let blocked_by_policy = scope.rules[0].network
        && unsafe { policy.get_BlockAllInboundTraffic(NET_FW_PROFILE2_PRIVATE) }
            .map_err(io::Error::other)?
            == VARIANT_TRUE;
    Ok(State {
        installed,
        opposite,
        override_policy,
        blocked_by_policy,
    })
}

fn change(scope: &Scope, policy: &INetFwPolicy2, desired: bool) -> io::Result<()> {
    if desired && scope.rules[0].network && scope.rules[0].application.contains('%') {
        return Err(fail(
            "Firewall application paths cannot contain environment variable markers",
        ));
    }
    let rules = unsafe { policy.Rules() }.map_err(io::Error::other)?;
    let before = state(scope, policy)?;
    if desired {
        before.require_install()?;
    }
    let mut changed = Vec::new();
    let update = (|| {
        for rule in &scope.rules {
            if rule.set(&rules, desired)? {
                changed.push(rule);
            }
        }
        let after = state(scope, policy)?;
        if desired {
            after.require_install()?;
        }
        if !after.installed.iter().all(|s| *s == desired) {
            return Err(fail("Firewall rule verification failed"));
        }
        Ok(())
    })();
    if let Err(error) = update {
        let mut failures = Vec::new();
        for rule in changed.into_iter().rev() {
            if let Err(e) = rule.set(&rules, !desired) {
                failures.push(e.to_string());
            }
        }
        if !failures.is_empty() {
            return Err(fail(&format!(
                "{error}. Firewall rollback failed: {}",
                failures.join(", ")
            )));
        }
        return Err(error);
    }
    Ok(())
}

fn desired(action: &str) -> io::Result<bool> {
    match action {
        "setup" | "network-enable" => Ok(true),
        "remove" | "network-disable" => Ok(false),
        _ => Err(fail("Expected firewall setup or remove")),
    }
}

fn helper_parameters(scope: &Scope, action: &str) -> io::Result<String> {
    desired(action)?;
    if action.starts_with("network-") && scope.container_key.is_none() {
        return Err(fail("Network rules require a container"));
    }
    let verb = match &scope.container_key {
        Some(key) => format!("container-{action}:{key}"),
        None => action.to_owned(),
    };
    // Scope has excluded quotes and the root ends in a name.
    Ok(format!("__firewall \"{}\" {verb}", scope.root.display()))
}

fn helper_action(verb: &str) -> io::Result<(bool, Option<&str>)> {
    let Some(value) = verb.strip_prefix("container-") else {
        if verb.starts_with("network-") {
            return Err(fail("Missing container identity"));
        }
        return Ok((desired(verb)?, None));
    };
    let (action, key) = value
        .split_once(':')
        .filter(|(_, key)| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| fail("Missing container identity"))?;
    Ok((desired(action)?, Some(key)))
}

fn request_elevation(scope: &Scope, action: &str) -> io::Result<()> {
    let params = helper_parameters(scope, action)?;
    let exe = drive_path(&std::env::current_exe()?)?;
    let _image = pin(&exe, false)?;
    let app: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let params: Vec<_> = params.encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: windows_sys::core::w!("runas"),
        lpFile: app.as_ptr(),
        lpParameters: params.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // ShellExecuteEx owns the UAC dialog. Retain only our helper handle.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = io::Error::last_os_error();
        if action.starts_with("network-") && error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            return Err(fail("Network setup was cancelled"));
        }
        return Err(error);
    }
    if info.hProcess.is_null() {
        return Err(fail("Firewall helper did not start"));
    }
    let child = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    let mut code = 0;
    if unsafe { WaitForSingleObject(child.as_raw_handle(), u32::MAX) } != WAIT_OBJECT_0
        || unsafe { GetExitCodeProcess(child.as_raw_handle(), &mut code) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if code != 0 {
        return Err(fail(
            "Windows could not apply both profile firewall rules. Check firewall status and local policy.",
        ));
    }
    Ok(())
}

pub fn elevated(root: &Path, action: &str) -> io::Result<()> {
    let (requested, expected) = helper_action(action)?;
    if unsafe { IsUserAnAdmin() } == 0 {
        return Err(fail("Firewall setup requires administrator consent"));
    }
    let scope = Scope::select(
        root,
        expected.is_some(),
        action.starts_with("container-network-"),
    )?;
    // An over-the-shoulder UAC prompt can select a different Windows user.
    // Reject another valid container for that user at a shared workspace.
    if scope.container_key.as_deref() != expected {
        return Err(fail("Container changed during firewall confirmation"));
    }
    let _com = Com::init()?;
    let policy = policy()?;
    change(&scope, &policy, requested)
}

pub fn manage(root: &Path, action: &str) -> io::Result<Value> {
    manage_scope(root, action, false)
}

/// Network setup can precede the first game launch. Never provision a
/// container or launch a game as part of policy management.
pub fn manage_container(root: &Path, action: &str) -> io::Result<Value> {
    manage_scope(root, action, true)
}

/// Derive consent from the two current rules, never a cached preference.
/// A missing firewall service cannot grant the token network capabilities.
pub(crate) fn network_enabled(ac: &Container) -> io::Result<bool> {
    let root = ac
        .base()
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing GateKit workspace"))?;
    let view = drive_path(&ac.base().join("GameView").join("Workspace"))?;
    if view.as_os_str().as_encoded_bytes().contains(&b'%') {
        return Ok(false);
    }
    let id = workspace_id(root, &mut vec![])?;
    let scope = Scope::for_view(root.to_owned(), &id, &view, ac.sid(), true);
    let Ok(_com) = Com::init() else {
        return Ok(false);
    };
    let Ok(policy) = policy() else {
        return Ok(false);
    };
    Ok(state(&scope, &policy).is_ok_and(|s| s.ready()))
}

fn manage_scope(root: &Path, action: &str, container: bool) -> io::Result<Value> {
    let network = action.starts_with("network-");
    let requested = if matches!(action, "status" | "network-status") {
        None
    } else {
        Some(desired(action)?)
    };
    let scope = if network {
        Scope::select(root, container, true)?
    } else if container {
        Scope::resolve(root, true)?
    } else {
        Scope::open(root)?
    };
    let _com = Com::init()?;
    let policy = policy()?;
    let mut status = state(&scope, &policy)?;
    if let Some(install) = requested {
        if install {
            status.require_install()?;
        }
        if status.installed.iter().any(|s| *s != install) {
            if unsafe { IsUserAnAdmin() } != 0 {
                change(&scope, &policy, install)?;
            } else {
                request_elevation(&scope, action)?;
            }
            status = state(&scope, &policy)?;
        }
        if status.installed.iter().any(|s| *s != install) || install && !status.ready() {
            return Err(fail("Could not verify the requested firewall changes"));
        }
    }
    let rules = scope
        .rules
        .iter()
        .zip(&status.installed)
        .map(|(r, present)| {
            json!({
                "name":r.name,"application":r.application,"installed":present
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "configured": status.ready(), "present":status.installed.iter().any(|p| *p),
        "blocked": network && status.opposite,
        "rules":rules, "group_policy_override":status.override_policy,
        "private_inbound_blocked":status.blocked_by_policy, "direction":"inbound",
        "action":if network {"allow"} else {"block"},
        "networks":if network {"private"} else {"all"},
        "protocol":if network {"UDP"} else {"all"},
        "remote":if network {"LocalSubnet"} else {"*"}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn helper_takes_only_the_named_profile_and_explicit_action() -> io::Result<()> {
        let key = "e".repeat(64);
        let mut scope = Scope {
            root: PathBuf::from(r"C:\GateKit\Profiles\Test Ω"),
            container_key: Some(key.clone()),
            rules: Vec::new(),
            opposite: Vec::new(),
            _held: Vec::new(),
        };
        assert_eq!(
            helper_parameters(&scope, "setup")?,
            format!(r#"__firewall "C:\GateKit\Profiles\Test Ω" container-setup:{key}"#)
        );
        assert_eq!(
            helper_parameters(&scope, "remove")?,
            format!(r#"__firewall "C:\GateKit\Profiles\Test Ω" container-remove:{key}"#)
        );
        let setup = format!("container-setup:{key}");
        assert_eq!(helper_action(&setup)?, (true, Some(key.as_str())));
        assert!(helper_action("container-setup").is_err());
        assert!(helper_action("container-remove:workspace").is_err());
        assert!(helper_action(&format!("container-allow:{key}")).is_err());
        for invalid in ["status", "allow", "container-setup", "remove --all"] {
            assert!(helper_parameters(&scope, invalid).is_err());
        }
        scope.container_key = None;
        assert_eq!(
            helper_parameters(&scope, "remove")?,
            r#"__firewall "C:\GateKit\Profiles\Test Ω" remove"#
        );
        Ok(())
    }

    #[test]
    fn reject_unregistered_workspace_and_foreign_installation_pins() -> io::Result<()> {
        let target =
            crate::profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let base = target.join(format!("container-firewall-{}", crate::profile::unique()?));
        let root = base.join("Profiles/Demo");
        fs::create_dir(&base)?;
        fs::create_dir_all(&root)?;
        let marker = root.join("shared-install.txt");
        fs::write(root.join("workspace.id"), crate::profile::unique()?)?;
        File::create_new(root.join("session.lock"))?;
        for path in [
            r"..\game",
            r"C:\other\..\game",
            r"\\server\share\game",
            r"\\.\Device\game",
        ] {
            fs::write(&marker, format!("gatekit-shared-install-v1\n{path}\n"))?;
            assert!(installation_pin(&root, &mut Vec::new()).is_err(), "{path}");
        }
        fs::write(
            &marker,
            format!("gatekit-shared-install-v1\n{}\n", target.display()),
        )?;
        assert!(Scope::resolve(&root, true).is_err());
        assert!(!root.join("GameView").try_exists()?);
        assert!(manage_container(&root, "allow").is_err());
        for name in ["shared-install.txt", "workspace.id", "session.lock"] {
            fs::remove_file(root.join(name))?;
        }
        fs::remove_dir(root)?;
        fs::remove_dir(base.join("Profiles"))?;
        fs::remove_dir(base)
    }

    #[test]
    fn detached_private_network_pair_is_exact_and_mutually_exclusive() -> io::Result<()> {
        let _com = Com::init()?;
        let view = Path::new(r"C:\Profiles\Camp Ω\AC\test\GameView\Workspace");
        let make = |allow| {
            Scope::for_view(
                PathBuf::from(r"C:\Profiles\Camp Ω"),
                "11-22",
                view,
                "S-1-15-2-41-42-43-44-45-46-47",
                allow,
            )
        };
        let network = make(true);
        let block = make(false);
        for i in 0..2 {
            let spec = &network.rules[i];
            assert_eq!(spec.application, block.rules[i].application);
            assert_eq!(spec.name, block.opposite[i].name);
            assert_eq!(network.opposite[i].name, block.rules[i].name);
            let rule = spec.build().map_err(io::Error::other)?;
            assert!(spec.matches(&rule).unwrap());
            unsafe {
                rule.SetProfiles(NET_FW_PROFILE2_ALL.0).unwrap();
                assert!(!spec.matches(&rule).unwrap());
                rule.SetProfiles(NET_FW_PROFILE2_PRIVATE.0).unwrap();
                rule.SetRemoteAddresses(&"*".into()).unwrap();
                assert!(!spec.matches(&rule).unwrap());
                rule.SetRemoteAddresses(&"LocalSubnet".into()).unwrap();
                rule.SetEnabled(VARIANT_FALSE).unwrap();
                assert!(!spec.matches(&rule).unwrap());
            }
        }
        let mut state = State {
            installed: vec![true, false],
            opposite: false,
            override_policy: false,
            blocked_by_policy: false,
        };
        assert!(!state.ready());
        state.installed[1] = true;
        assert!(state.ready());
        state.opposite = true;
        assert!(!state.ready() && state.require_install().is_err());
        for action in ["network-enable", "network-disable"] {
            assert!(helper_action(action).is_err());
            let key = network.container_key.as_deref().unwrap();
            let verb = format!("container-{action}:{key}");
            assert_eq!(
                helper_action(&verb)?,
                (action == "network-enable", Some(key))
            );
            assert!(helper_parameters(&network, action)?.ends_with(&verb));
        }
        Ok(())
    }

    #[test]
    fn detached_rule_only_matches_profile_inbound_block() -> io::Result<()> {
        // Do not attach this COM object to any policy.
        let _com = Com::init()?;
        let spec = Rule {
            name: "GateKit test only".into(),
            network: false,
            application: r"C:\Test\Profiles\Test Ω\Game\bin\bg3.exe".into(),
        };
        let rule = spec.build().map_err(io::Error::other)?;
        assert!(spec.matches(&rule).unwrap());
        unsafe { rule.SetDirection(NET_FW_RULE_DIR_OUT) }.unwrap();
        assert!(!spec.matches(&rule).unwrap());
        unsafe {
            rule.SetDirection(NET_FW_RULE_DIR_IN).unwrap();
            rule.SetApplicationName(&BSTR::from(r"C:\Other\bin\bg3.exe"))
                .unwrap();
        }
        assert!(!spec.matches(&rule).unwrap());
        assert!(desired("status").is_err());
        assert!(desired("allow").is_err());
        Ok(())
    }

    #[test]
    fn only_pinned_private_renderers_are_candidates() -> io::Result<()> {
        let base = std::env::temp_dir().join(format!("gk-fw-{}", crate::profile::unique()?));
        let source = base.join("source");
        let profile = base.join("Profiles").join("Demo");
        fs::create_dir_all(source.join("Data"))?;
        fs::create_dir_all(source.join("bin"))?;
        fs::create_dir_all(base.join("Profiles"))?;
        for file in ["bin/bg3.exe", "bin/bg3_dx11.exe", "Data/Game.pak"] {
            fs::write(source.join(file), file)?;
        }
        crate::installation::create(&source, &profile, true)?;
        let scope = Scope::open(&profile)?;
        assert_eq!(scope.rules.len(), 2);
        assert!(
            scope
                .rules
                .iter()
                .all(|r| Path::new(&r.application).starts_with(profile.join("Game/bin")))
        );
        assert_ne!(scope.rules[0].name, scope.rules[1].name);
        drop(scope);
        let renderer = profile.join("Game/bin/bg3.exe");
        fs::write(&renderer, b"changed")?;
        assert!(Scope::open(&profile).is_err());
        fs::remove_file(&renderer)?;
        fs::hard_link(source.join("bin/bg3.exe"), &renderer)?;
        assert!(Scope::open(&profile).is_err());
        fs::remove_dir_all(base)
    }

    #[test]
    #[ignore = "Read-only check requires the Windows Firewall service"]
    fn read_policy_without_elevation() -> io::Result<()> {
        let _com = Com::init()?;
        let p = policy()?;
        let rules = unsafe { p.Rules() }.map_err(io::Error::other)?;
        let spec = Rule {
            name: format!("GateKit inert lookup {}", crate::profile::unique()?),
            network: false,
            application: String::new(),
        };
        assert!(!spec.present(&rules)?);
        unique(&rules, &[(&spec, false)])?;
        unsafe { p.LocalPolicyModifyState() }.map_err(io::Error::other)?;
        Ok(())
    }
}
