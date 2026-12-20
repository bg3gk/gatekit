//! Match a reviewed sample to its session, image and single private bitmap.
use super::{Fact, Result, Reviews};
use crate::frame_files::private;

pub const OPEN_SAVES: &str = "bg3.ui.main-menu.declarative.open-save-list";
pub const OPEN_CONTROLLER_OPTIONS: &str =
    "bg3.ui.gamepad-start.declarative.open-controller-options";
pub const OPEN_RESEARCH_PANEL: &str = "bg3.ui.main-menu.mod-research-panel.open-details";
pub const INPUT_OPTION: &str = "bg3.ui.gameplay-options.input-mode.selection";
pub const KEYBOARD_SELECTION: &str = "bg3.ui.gameplay-options.bounded-keyboard-selection";
pub const KEYBOARD_SUPERSESSION: &str = "bg3.ui.gameplay-options.keyboard-supersession";
pub const FRAME: &str = "bg3.ui.reviewed-surface";

fn invalid(reason: &str) -> Box<dyn std::error::Error> {
    reason.into()
}
fn sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn label(s: &str, limit: usize) -> bool {
    !s.trim().is_empty() && s.len() <= limit && !s.chars().any(char::is_control)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub key: String,
    pub session: String,
    pub renderer: String,
    pub build: String,
    pub digest: String,
    pub source: String,
    pub observed: String,
    pub pid: u32,
    pub timestamp: u128,
}

impl Reviews {
    pub fn reviewed_frame(&self, key: &str) -> Result<Frame> {
        if !matches!(self.snapshot.subject(FRAME),Some(Fact::Subject { kind,scope,.. }) if kind=="field" && scope=="Individual window captures")
        {
            return Err(invalid("Missing reviewed surface subject"));
        }
        let target = self
            .snapshot
            .observation(FRAME, key)
            .and_then(|obs| obs.target.as_ref())
            .ok_or_else(|| invalid("Missing frame target"))?;
        let (obs, receipt) = self
            .sample(FRAME, key, &target.renderer, &target.executable)?
            .ok_or_else(|| invalid("Frame lacks a current verified read"))?;
        if obs.method != "Visual review of a private PID-scoped window readback" {
            return Err(invalid("Expected an independent visual review"));
        }
        let name = &obs.source_key;
        if std::path::Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            != Some(name)
            || name.contains(':')
        {
            return Err(invalid("Expected one private capture name"));
        }
        if obs.source != name.as_str() {
            return Err(invalid(
                "Review must use the profile-local capture filename",
            ));
        }
        let source = private(&self.root, &format!("GateKit/screenshots/{name}"))?
            .into_os_string()
            .into_string()
            .map_err(|_| invalid("Invalid capture path"))?;
        let session = obs.scope.clone();
        let renderer = target.renderer.clone();
        let build = target.executable.clone();
        let digest = obs.source_sha256.clone();
        let observed = obs.summary.clone();
        let parts: Vec<_> = name
            .strip_prefix(&format!("window-readback-{renderer}-"))
            .and_then(|n| n.strip_suffix(".bmp"))
            .ok_or_else(|| invalid("Unexpected capture name"))?
            .split('-')
            .collect();
        let [pid, timestamp, attempt] = parts.as_slice() else {
            return Err(invalid("Malformed capture name"));
        };
        let expected = format!(
            "Visual review of a private PID-scoped window readback\nSession {session}\nRenderer {renderer}\nPID {pid}\nImage {build}\nCapture {digest}\nObserved {observed}"
        );
        if !sha(&digest)
            || !sha(&build)
            || !label(&observed, 2048)
            || attempt.parse::<u32>().is_err()
            || receipt != expected
            || key != format!("frame-v1-{session}-{timestamp}-{attempt}-{digest}")
        {
            return Err(invalid("Conflicting visual observation provenance"));
        }
        let pid = pid.parse().map_err(|_| invalid("Invalid PID"))?;
        let timestamp = timestamp
            .parse()
            .map_err(|_| invalid("Invalid capture time"))?;
        if pid == 0 || timestamp == 0 {
            return Err(invalid("Missing capture process or timestamp"));
        }
        Ok(Frame {
            key: key.into(),
            session,
            renderer,
            build,
            digest,
            source,
            observed,
            pid,
            timestamp,
        })
    }
}
