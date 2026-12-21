//! The pipe thread resolves the profile as the caller. Only the derived,
//! pinned renderer pair crosses back into the service security context.
use super::*;
use serde::{Deserialize, Serialize};
use std::{ffi::c_void, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, HANDLE},
    Security::*,
    System::{Pipes::ImpersonateNamedPipeClient, Services::*, Threading::*},
};

const NAME: *const u16 = windows_sys::core::w!("GateKitNetwork");
mod install;
pub use install::maintain;

const CLIENT_ACCESS: u32 = SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG;

fn client_service() -> io::Result<Sc> {
    Sc::manager(SC_MANAGER_CONNECT)?.service(CLIENT_ACCESS)
}

pub fn service_status() -> &'static str {
    match client_service() {
        Ok(service) => install::client_status(&service).unwrap_or("unknown"),
        Err(e)
            if e.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            "absent"
        }
        _ => "unknown",
    }
}

fn ensure_no_rules() -> io::Result<()> {
    let _com = Com::init()?;
    let rules = unsafe { policy()?.Rules() }.map_err(io::Error::other)?;
    visit_rules(&rules, |rule| {
        if unsafe { rule.Grouping() }.map_err(io::Error::other)? == NETWORK_GROUP {
            return Err(fail(
                "Remove the remaining profile LAN rules before uninstalling",
            ));
        }
        Ok(())
    })
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Inspect,
    EnableLan,
    DisableLan,
    BlockInbound,
    RemoveBlock,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    root: PathBuf,
    key: String,
    action: Action,
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn caller() -> io::Result<String> {
    let mut raw = null_mut();
    unsafe {
        check(OpenThreadToken(
            GetCurrentThread(),
            TOKEN_QUERY,
            1,
            &mut raw,
        ))?;
        let _token = OwnedHandle::from_raw_handle(raw);
        let mut bytes = 0;
        let number = |class| -> io::Result<u32> {
            let mut value = 0u32;
            let mut len = 0;
            check(GetTokenInformation(
                raw,
                class,
                (&raw mut value).cast(),
                4,
                &mut len,
            ))?;
            Ok(value)
        };
        if number(TokenIsAppContainer)? != 0
            || number(TokenImpersonationLevel)? != SecurityImpersonation as u32
        {
            return Err(fail("Expected a local Manager user"));
        }
        // TOKEN_USER plus the largest Windows SID, aligned for the token header.
        let mut data = [0usize; 32];
        let ptr = data.as_mut_ptr();
        check(GetTokenInformation(
            raw,
            TokenUser,
            ptr.cast(),
            size_of_val(&data) as u32,
            &mut bytes,
        ))?;
        gatekit_session::sid_string((*ptr.cast::<TOKEN_USER>()).User.Sid)
    }
}

fn authorize(pipe: HANDLE, request: &Request) -> io::Result<Scope> {
    struct Revert;
    impl Drop for Revert {
        fn drop(&mut self) {
            if unsafe { RevertToSelf() } == 0 {
                std::process::abort();
            }
        }
    }
    unsafe { check(ImpersonateNamedPipeClient(pipe)) }.map_err(|e| {
        fail(&format!(
            "Cannot access the profile as the Manager user. {e}"
        ))
    })?;
    let _guard = Revert;
    let user = caller().map_err(|e| fail(&format!("Cannot verify the local Manager user. {e}")))?;
    let root = &request.root;
    if !root.is_absolute()
        || root != &drive_path(root)?
        || root
            .to_str()
            .is_none_or(|path| path.contains(['%', '\0', '"', '*', '?']))
    {
        return Err(fail("Expected a physical local profile"));
    }
    let scope = Scope::verified(root, true, true, Some(&user)).map_err(|e| {
        fail(&format!(
            "Cannot verify the profile and both game images. {e}"
        ))
    })?;
    if scope.container_key.as_deref() != Some(&request.key) {
        return Err(fail("Selected profile changed during network setup"));
    }
    Ok(scope)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Applied {
    pub(super) key: String,
    pub lan: bool,
    pub present: bool,
}

fn apply(data: &[u8], pipe: HANDLE) -> io::Result<Applied> {
    let request: Request = serde_json::from_slice(data)?;
    let mut scope = authorize(pipe, &request)?;
    let _com = Com::init()?;
    let policy = policy()?;
    match request.action {
        Action::Inspect => (),
        Action::EnableLan => change(&scope, &policy, true)?,
        Action::DisableLan => change(&scope, &policy, false)?,
        Action::BlockInbound | Action::RemoveBlock => {
            std::mem::swap(&mut scope.rules, &mut scope.opposite);
            change(
                &scope,
                &policy,
                matches!(request.action, Action::BlockInbound),
            )?;
        }
    }
    let actual = state(&scope, &policy)
        .map_err(|e| fail(&format!("Cannot read the firewall policy. {e}")))?;
    Ok(Applied {
        key: request.key,
        lan: scope.rules[0].network && actual.ready(),
        present: actual.installed.contains(&true),
    })
}

fn handle(data: &[u8], pipe: HANDLE) -> io::Result<Vec<u8>> {
    let reply = apply(data, pipe).map_err(|e| e.to_string());
    Ok(serde_json::to_vec(&reply)?)
}

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}
impl Sc {
    fn new(raw: SC_HANDLE) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }

    fn manager(access: u32) -> io::Result<Self> {
        Self::new(unsafe { OpenSCManagerW(null_mut(), null_mut(), access) })
    }

    fn service(&self, access: u32) -> io::Result<Self> {
        Self::new(unsafe { OpenServiceW(self.0, NAME, access) })
    }

    fn status(&self) -> io::Result<SERVICE_STATUS_PROCESS> {
        let mut value = SERVICE_STATUS_PROCESS::default();
        let mut len = 0;
        check(unsafe {
            QueryServiceStatusEx(
                self.0,
                SC_STATUS_PROCESS_INFO,
                (&raw mut value).cast(),
                size_of_val(&value) as u32,
                &mut len,
            )
        })?;
        Ok(value)
    }

    fn running_pid(&self) -> io::Result<u32> {
        let status = self.status()?;
        if status.dwCurrentState != SERVICE_RUNNING
            || status.dwProcessId == 0
            || status.dwServiceType != SERVICE_WIN32_OWN_PROCESS
        {
            return Err(fail("GateKit Network Service is not running"));
        }
        Ok(status.dwProcessId)
    }
}

pub(super) fn request(scope: &Scope, change: Option<bool>) -> io::Result<Applied> {
    let service =
        client_service().map_err(|e| fail(&format!("Cannot open GateKit Network Service. {e}")))?;
    let (pid, _process, _pins) = install::endpoint(&service)
        .map_err(|e| fail(&format!("Cannot verify the service process. {e}")))?;
    let request = Request {
        root: scope.root.clone(),
        key: scope
            .container_key
            .clone()
            .ok_or_else(|| fail("Missing container identity"))?,
        action: match change {
            None => Action::Inspect,
            Some(true) if !scope.rules[0].network => Action::BlockInbound,
            Some(false) if !scope.rules[0].network => Action::RemoveBlock,
            Some(true) => Action::EnableLan,
            Some(false) => Action::DisableLan,
        },
    };
    let data = transport::exchange(&serde_json::to_vec(&request)?, pid)?;
    let actual = serde_json::from_slice::<Result<Applied, String>>(&data)?.map_err(|e| {
        fail(&format!(
            "GateKit Network Service rejected the request. {e}"
        ))
    })?;
    if actual.key != request.key || service.running_pid()? != pid {
        return Err(fail("Network reply belongs to another profile"));
    }
    Ok(actual)
}

unsafe extern "system" fn control(code: u32, _: u32, _: *mut c_void, stop: *mut c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            if unsafe { SetEvent(stop) } == 0 {
                return unsafe { windows_sys::Win32::Foundation::GetLastError() };
            }
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn main_service(_: u32, _: *mut *mut u16) {
    let stop = unsafe { CreateEventW(null_mut(), 1, 0, null_mut()) };
    if stop.is_null() {
        return;
    }
    // One service per process. Keep the stop event alive through the last
    // control callback, until StartServiceCtrlDispatcherW returns.
    let status = unsafe { RegisterServiceCtrlHandlerExW(NAME, Some(control), stop) };
    if status.is_null() {
        return;
    }
    let report = |state, code| {
        let running = state == SERVICE_RUNNING;
        let info = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if running {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
            } else {
                0
            },
            dwWin32ExitCode: code,
            dwServiceSpecificExitCode: u32::from(code != 0),
            dwWaitHint: if state == SERVICE_START_PENDING {
                10000
            } else {
                0
            },
            ..Default::default()
        };
        check(unsafe { SetServiceStatus(status, &info) })
    };
    let result = report(SERVICE_START_PENDING, 0)
        .and_then(|()| install::allow_image_query())
        .and_then(|()| transport::serve(stop, handle, || report(SERVICE_RUNNING, 0)));
    let _ = report(
        SERVICE_STOPPED,
        if result.is_ok() {
            0
        } else {
            ERROR_SERVICE_SPECIFIC_ERROR
        },
    );
}

pub fn dispatch() -> io::Result<()> {
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: NAME.cast_mut(),
            lpServiceProc: Some(main_service),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    check(unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Read both renderer images and inspect the policy for a stopped GATEKIT_NETWORK_PROFILE"]
    fn inspect_owned_profile_under_impersonation() -> io::Result<()> {
        let root = PathBuf::from(std::env::var_os("GATEKIT_NETWORK_PROFILE").unwrap());
        let _lease = crate::profile::lock(&root)?;
        let scope = Scope::select(&root, true, true)?;
        let mut request = Request {
            root: scope.root,
            key: scope.container_key.unwrap(),
            action: Action::Inspect,
        };
        let inspect = |request: &Request| -> io::Result<Applied> {
            let reply = transport::inspect_fixture(&serde_json::to_vec(request)?, handle)?;
            serde_json::from_slice::<Result<Applied, String>>(&reply)?.map_err(io::Error::other)
        };
        assert_eq!(inspect(&request)?.key, request.key);
        request.key.push('0');
        assert!(inspect(&request).is_err());
        Ok(())
    }

    #[test]
    fn no_request_supplies_a_program_or_a_rule() {
        for invalid in [
            r#"{"root":"Q","key":"a","action":"enable_lan","program":"x"}"#,
            r#"{"root":"Q","key":"a","action":"disable_lan","rule":"x"}"#,
            r#"{"root":"Q","key":"a","action":"run"}"#,
            r#"{"root":"Q","key":"a","action":"inspect","action":"enable_lan"}"#,
        ] {
            assert!(serde_json::from_str::<Request>(invalid).is_err());
        }
        assert!(
            apply(
                br#"{"root":"Q","key":"a","action":"enable_lan"}"#,
                null_mut()
            )
            .is_err()
        );
    }
}
