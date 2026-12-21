use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Network {
    pub lan: bool,
    pub internet: bool,
}

/// Read the live renderer token through the same process handle used to
/// verify the image and creation time. No account data leaves this query.
pub(crate) fn observed(process: &OwnedHandle) -> io::Result<Network> {
    use windows_sys::Win32::{
        Security::*,
        System::{SystemServices::SE_GROUP_ENABLED, Threading::OpenProcessToken},
    };
    let mut raw = std::ptr::null_mut();
    // The launcher supplies at most two capability SIDs. Fail closed if
    // Windows cannot fit the complete group list in the aligned buffer.
    let mut data = [0usize; 128];
    let mut bytes = 0;
    unsafe {
        if OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut raw) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(raw);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenCapabilities,
            data.as_mut_ptr().cast(),
            size_of_val(&data) as u32,
            &mut bytes,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let groups = data.as_ptr().cast::<TOKEN_GROUPS>();
        let count = (*groups).GroupCount as usize;
        if std::mem::offset_of!(TOKEN_GROUPS, Groups) + count * size_of::<SID_AND_ATTRIBUTES>()
            > bytes as usize
        {
            return Err(fail("Incomplete renderer capability list"));
        }
        let entries = std::slice::from_raw_parts(
            (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>(),
            count,
        );
        let enabled = |kind| {
            entries.iter().any(|entry| {
                entry.Attributes & SE_GROUP_ENABLED as u32 != 0
                    && IsWellKnownSid(entry.Sid, kind) != 0
            })
        };
        Ok(Network {
            lan: enabled(WinCapabilityPrivateNetworkClientServerSid),
            internet: enabled(WinCapabilityInternetClientSid),
        })
    }
}

impl Network {
    pub(crate) fn read(root: &Path) -> io::Result<Self> {
        let dir = root.join("GateKit");
        if !dir.try_exists()? {
            return Ok(Self::default());
        }
        let _pins = gatekit_session::hold_route(&dir)?;
        let path = dir.join("network.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let file = pin_marker(&dir, "network.json")?;
        if file.metadata()?.len() > 1024 {
            return Err(fail("Invalid network preferences"));
        }
        Ok(serde_json::from_reader(file)?)
    }

    fn change(&mut self, action: &str) -> io::Result<()> {
        match action {
            "lan-on" => self.lan = true,
            "lan-off" => self.lan = false,
            "internet-on" => self.internet = true,
            "internet-off" => self.internet = false,
            "disable" => *self = Self::default(),
            "status" | "repair" => (),
            _ => return Err(fail("Unknown network action")),
        }
        Ok(())
    }

    fn authorized(self, status: &service::Applied) -> io::Result<Self> {
        if status.lan != self.lan || status.present != self.lan {
            return Err(fail(
                "Network policy is incomplete. Repair the profile network settings.",
            ));
        }
        Ok(self)
    }
}

pub(super) fn stage_pair(view: &Path) -> io::Result<()> {
    for image in ENGINES {
        crate::game_view::select_renderer(view, image)?;
    }
    Ok(())
}

/// Materialize missing images before the launch worker pins the private bin.
/// Never copy profile content in the privileged service.
pub(crate) fn prepare_renderers(root: &Path, view: &Path) {
    if Network::read(root).is_ok_and(|n| n != Network::default())
        && service_status() == "running"
        && let Err(error) = stage_pair(view)
    {
        eprintln!("Cannot prepare the network renderer pair. {error}");
    }
}

/// Status never changes a profile. The Manager holds both profile leases
/// for edits, and retains the user's choice even if the service is offline.
pub fn network(root: &Path, action: &str) -> io::Result<Value> {
    let scope = Scope::select(root, true, true)?;
    let preference = Network::read(root);
    let invalid = preference.is_err() && action != "disable";
    if preference.is_err() {
        match action {
            "status" => (),
            "disable" => {
                let dir = root.join("GateKit");
                let _pins = gatekit_session::hold_route(&dir)?;
                drop(pin_marker(&dir, "network.json")?);
                let suffix = gatekit_session::publication::unique()?;
                gatekit_session::publication::move_new(
                    &dir.join("network.json"),
                    &dir.join(format!("network-{suffix}.invalid")),
                )?;
            }
            _ => return Err(invalid_choice()),
        }
    }
    let original = preference.unwrap_or_default();
    let mut requested = original;
    requested.change(action)?;
    if original != requested {
        let dir = gatekit_session::packages::directory(root, "GateKit")?;
        gatekit_session::publication::write_json(&dir.join("network.json"), &requested)?;
    }
    let service = service_status();
    let view = crate::profiles::existing_view(root)?;
    let result = (|| {
        let view = view
            .as_ref()
            .ok_or_else(|| fail("No game view to verify"))?;
        if action != "status" && service == "running" {
            stage_pair(view)?;
        }
        service::request(&scope, (action != "status").then_some(requested.lan))
    })();
    let present = result
        .as_ref()
        .map(|s| s.present)
        .or_else(|_| -> io::Result<bool> {
            let _com = Com::init()?;
            Ok(state(&scope, &policy()?)?.installed.contains(&true))
        })
        .ok();
    let authorization = result.and_then(|s| requested.authorized(&s));
    let actual = authorization.as_ref().copied().unwrap_or_default();
    let ready = !invalid
        && (authorization.is_ok() || requested == Network::default() && present == Some(false));
    let pending =
        !invalid && !ready && view.is_none() && service == "running" && present == Some(false);
    let session = crate::profiles::status(root)?;
    let active = &session["network"];
    let restart = session["pid"].is_number()
        && (active["lan"] != requested.lan || active["internet"] != requested.internet);
    let diagnostic = if invalid {
        Some(invalid_choice().to_string())
    } else if pending {
        Some("Network preferences saved. Launch this profile to prepare and verify both game images.".into())
    } else if view.is_none() && service != "running" && !ready {
        Some("Check GateKit Network Service before launching this profile.".into())
    } else {
        authorization
            .err()
            .filter(|_| !ready)
            .map(|e| e.to_string())
    };
    Ok(json!({
        "service": service, "pending_launch": pending,
        "requested": requested, "authorized": actual,
        "ready": ready, "present": present,
        "preferences_invalid": invalid, "active":active,
        "restart_required": restart,
        "diagnostic": diagnostic,
        "connectivity": "unknown",
    }))
}

/// Only the renderer gets capabilities. Recheck after the private view
/// exists, including the first launch and launches after a move.
pub(crate) fn launch_network(
    root: &Path,
    preference: Option<Network>,
) -> (Network, Option<String>) {
    let authorize = || -> io::Result<Network> {
        let requested = preference.ok_or_else(invalid_choice)?;
        if requested == Network::default() {
            return Ok(requested);
        }
        let scope = Scope::select(root, true, true)?;
        requested.authorized(&service::request(&scope, Some(requested.lan))?)
    };
    match authorize() {
        Ok(actual) => (actual, None),
        Err(error) => (Network::default(), Some(error.to_string())),
    }
}

fn invalid_choice() -> io::Error {
    fail(
        "Cannot read network settings. Disable networking to preserve the damaged file and reset the selection.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_choices_require_exact_policy() {
        let mut choice = Network::default();
        assert!(!choice.lan && !choice.internet);
        for (action, lan, internet) in [
            ("lan-on", true, false),
            ("internet-on", true, true),
            ("lan-off", false, true),
            ("repair", false, true),
            ("disable", false, false),
        ] {
            choice.change(action).unwrap();
            assert_eq!(choice, Network { lan, internet });
            for (ready, present) in [(true, true), (false, true), (false, false)] {
                let actual = service::Applied {
                    key: String::new(),
                    lan: ready,
                    present,
                };
                assert_eq!(
                    choice.authorized(&actual).is_ok(),
                    ready == lan && present == lan
                );
            }
        }
        assert!(choice.change("allow-all").is_err());
    }
}
