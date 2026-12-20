use super::{Result, digest, locked, markers};
use gatekit_live_provider::review::frame::Frame;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) struct Panel {
    pub composed: PathBuf,
    pub instrumented: String,
}

pub(super) fn check_observations(before: &Frame, after: &Frame, mode: &str) -> Result<()> {
    if mode != "prospective-declaration"
        || !before.observed.contains("unchecked")
        || !after.observed.contains("colored result marker")
    {
        return Err("Expected a prospectively staged toggle and a visible result marker".into());
    }
    Ok(())
}

fn run(cmd: &mut Command) -> Result<()> {
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(format!(
            "Review tool failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

/// Both frames are locked and checked against their reviewed image digests.
/// The absence of a marker alone cannot prove a hidden control.
pub(super) fn compare_markers(before: &Frame, after: &Frame) -> Result<()> {
    for (frame, expected) in [(before, 0), (after, 1)] {
        let data = markers::read_image(locked(Path::new(&frame.source))?)?;
        let locations = markers::locate(&data, markers::RESULT_KEY)?;
        if locations.len() != expected {
            return Err("Rendered marker count disagrees with the reviewed transition".into());
        }
        if let [rect] = locations.as_slice() {
            println!(
                "Marker {} at {},{} ({}x{})",
                frame.key, rect.x, rect.y, rect.width, rect.height
            );
        }
    }
    Ok(())
}

pub(super) fn verify(
    work: &Path,
    stock: &Path,
    panel: &Path,
    compiler: &Path,
    frame_tool: &Path,
    before: &Frame,
    after: &Frame,
) -> Result<Panel> {
    let panel_file = locked(panel)?;
    if digest(&panel_file)? != "c0062507c50a3714cf1fb89a4494b30b72a82a7500cba07681810e941d7bf4c5" {
        return Err("Research panel does not match the selected control".into());
    }
    let instrumented = work.join("Panel.xaml");
    run(Command::new(frame_tool)
        .arg("instrument")
        .arg(panel)
        .arg(markers::RESULT_KEY)
        .arg(&instrumented))?;
    let compose_dir = work.join("composed");
    fs::create_dir(&compose_dir)?;
    let composed = compose_dir.join("MainMenu.xaml");
    run(Command::new(compiler)
        .arg(stock)
        .args(["--key", "MainMenuGrid", "--panel"])
        .arg(&instrumented)
        .arg("--emit-panel")
        .arg(&composed))?;
    compare_markers(before, after)?;
    Ok(Panel {
        composed,
        instrumented: digest(locked(&instrumented)?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::sample;

    #[test]
    fn panel_requires_prospective_staging_and_visible_transition() {
        let before = sample(1, "unchecked toggle");
        let after = sample(2, "colored result marker");
        check_observations(&before, &after, "prospective-declaration").unwrap();
        assert!(check_observations(&before, &after, "retrospective-equivalence").is_err());
        assert!(check_observations(&after, &before, "prospective-declaration").is_err());
    }
}
