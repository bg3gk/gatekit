//! Read a mod's instrumented visibility through the captured game window.
//! This source of observations cannot acquire input or dispatch a change.
use gatekit_game::Target;
use gatekit_host::ui::{self, Authority, Node, Snapshot, Surface};
use roxmltree::Document;
use sha2::{Digest, Sha256};
use std::{
    env,
    error::Error,
    fmt::Write as _,
    fs,
    io::{self, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
#[path = "review-ui-action/markers.rs"]
mod markers;
#[cfg(test)]
use markers::scan_row;
use markers::{RESULT_KEY, colors, locate};
const XAML: &str = "http://schemas.microsoft.com/winfx/2006/xaml";
const UI: &str = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";

fn stamp(key: &str) -> String {
    let mut out = String::new();
    for [r, g, b] in colors(key) {
        write!(
            out,
            r##"<Border Width="16" Height="16" Background="#FF{r:02X}{g:02X}{b:02X}"/>"##
        )
        .unwrap();
    }
    out
}

fn instrument(input: &str, key: &str, output: &str) -> Result<()> {
    if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return Err("Expected a simple named XAML control".into());
    }
    let source = fs::read_to_string(input)?;
    let doc = Document::parse(&source)?;
    let mut matches = doc
        .descendants()
        .filter(|n| n.is_element() && n.attribute((XAML, "Name")) == Some(key));
    let selected = matches.next().ok_or("Control missing")?;
    if matches.next().is_some() {
        return Err("Ambiguous control".into());
    }
    if !selected
        .parent_element()
        .is_some_and(|p| p.has_tag_name((UI, "StackPanel")))
    {
        return Err("This diagnostic requires a control within a StackPanel".into());
    }
    // The marker shares the target's parent and binds its actual Visibility.
    // It is outside the target's bounds and cannot consume input.
    let insert = format!(
        r#"<StackPanel xmlns="{UI}" Orientation="Horizontal" HorizontalAlignment="Left" IsHitTestVisible="False" Visibility="{{Binding Visibility, ElementName={key}}}">{}</StackPanel>"#,
        stamp(key)
    );
    let end = selected.range().end;
    let result = format!("{}{}{}", &source[..end], insert, &source[end..]);
    Document::parse(&result)?;
    let mut file = fs::File::create_new(output)?;
    file.write_all(result.as_bytes())?;
    file.sync_all()?;
    println!(
        "Instrumented {key}. XAML SHA-256 {:x}",
        Sha256::digest(result)
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reader {
    InputMode,
    ResearchResult,
}

impl Reader {
    fn read(self, tree: &Snapshot) -> Result<String> {
        if tree.authority != Authority::RenderedMarker {
            return Err("Expected rendered marker observations".into());
        }
        let selector = ui::Selector {
            role: Some("VisibilityMarker".into()),
            visible: Some(true),
            key: (self == Self::ResearchResult).then(|| RESULT_KEY.to_owned()),
            ..Default::default()
        };
        let found = match tree.query(&selector) {
            Ok(found) => found,
            Err(ui::Failure::Missing) => {
                return Ok(match self {
                    Self::InputMode => "No matching input-mode marker in this frame",
                    Self::ResearchResult => "No visible research result marker in this frame",
                }
                .into());
            }
            Err(error) => return Err(format!("Marker query: {error:?}").into()),
        };
        let marker = tree
            .inspect(&found)
            .map_err(|error| format!("Marker inspection: {error:?}"))?;
        let key = marker.key.as_deref().ok_or("Unnamed visibility marker")?;
        Ok(match self {
            Self::InputMode => key.to_owned(),
            Self::ResearchResult => format!("{key} visible via {:?}", tree.authority),
        })
    }
}

fn inspect(
    bmp: &[u8],
    keys: &[&str],
    reader: Reader,
    surface: Surface,
    sample: u64,
) -> Result<(String, Vec<usize>)> {
    let mut nodes = Vec::new();
    let mut counts = Vec::with_capacity(keys.len());
    let mut detail = String::new();
    for &key in keys {
        let matches = locate(bmp, key)?;
        counts.push(matches.len());
        for rect in matches {
            writeln!(
                detail,
                "Rendered visibility marker for {key} at {},{} ({}x{} captured pixels).",
                rect.x, rect.y, rect.width, rect.height
            )?;
            nodes.push(Node {
                id: nodes.len() as u64 + 1,
                parent: None,
                role: "VisibilityMarker".into(),
                key: Some(key.into()),
                text: None,
                command: None,
                command_parameter: None,
                parameter_binding: None,
                visible: Some(true),
                enabled: None,
                selected: None,
                bounds: None,
                actions: Default::default(),
            });
        }
    }
    // Revisions count observer samples. No retail frame number is available.
    let tree = Snapshot::new(surface, sample, 0, Authority::RenderedMarker, None, nodes)
        .map_err(|e| format!("{e:?}"))?;
    writeln!(detail, "Marker observation: {}", reader.read(&tree)?)?;
    Ok((detail, counts))
}

fn inputs<'a>(args: &'a [&'a str]) -> Result<(&'a [&'a str], Reader)> {
    let (reader, keys) = args
        .split_last()
        .ok_or("Expected marker keys and a reader")?;
    if !(1..=8).contains(&keys.len())
        || keys.iter().enumerate().any(|(i, key)| {
            key.is_empty()
                || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || keys[..i].contains(key)
        })
    {
        return Err("Select one through eight distinct XAML marker keys".into());
    }
    let reader = match *reader {
        "mode" => Reader::InputMode,
        "details" if keys.contains(&RESULT_KEY) => Reader::ResearchResult,
        "details" => {
            return Err("Select GateKitResearchResult to inspect the research panel".into());
        }
        _ => return Err("Expected marker reader mode or details".into()),
    };
    Ok((keys, reader))
}

fn live_surface(profile: &str, session: &str, build: &str) -> Surface {
    Surface {
        profile: profile.into(),
        process_instance: session.into(),
        build: build.into(),
        surface: "Instrumented UI visibility".into(),
        player: 0,
        input_mode: "unobserved".into(),
        generation: 0,
    }
}

fn observe(
    profile: &str,
    pid: &str,
    session: &str,
    args: &[&str],
    window: Duration,
    interval: Duration,
) -> Result<()> {
    let (keys, reader) = inputs(args)?;
    let target = Target::open(pid.parse()?, Path::new(profile))?;
    let surface = live_surface(
        &fs::canonicalize(profile)?.display().to_string(),
        session,
        target.image_sha256(),
    );
    let start = Instant::now();
    let mut previous = None;
    let mut saved = 0;
    let mut sample = 0;
    loop {
        sample += 1;
        let bmp = gatekit_game::with_cli_capture_deadline(|| {
            target.on_inactive_desktop(session, || target.window_frame())
        })?;
        let (report, counts) = inspect(&bmp, keys, reader, surface.clone(), sample)?;
        if previous.as_ref() != Some(&counts) {
            if saved == 16 {
                return Err("Capture transition budget exhausted".into());
            }
            let path = target.save(&bmp)?;
            println!(
                "Sample {sample} at {} ms. Private frame {} SHA-256 {:x}\n{report}",
                start.elapsed().as_millis(),
                path.display(),
                Sha256::digest(&bmp)
            );
            previous = Some(counts);
            saved += 1;
        }
        if start.elapsed() >= window {
            break;
        }
        thread::sleep(interval.min(window.saturating_sub(start.elapsed())));
    }
    println!(
        "Observed {sample} snapshots over {} ms. Saved {saved} distinct marker states.",
        start.elapsed().as_millis()
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["instrument",src,key,dst] => instrument(src,key,dst),
        ["review",bmp,tail @ ..] => {
            let (keys, reader) = inputs(tail)?;
            let data = markers::read_image(fs::File::open(bmp)?)?;
            let surface = live_surface("archive",&format!("BMP {:x}",Sha256::digest(&data)),"unobserved");
            let (report, _) = inspect(&data,keys,reader,surface,1)?;
            print!("{report}");
            Ok(())
        }
        ["observe",profile,pid,session,tail @ ..] => observe(profile,pid,session,tail,Duration::ZERO,Duration::ZERO),
        ["watch",profile,pid,session,ms,spacing,tail @ ..] => {
            let (ms, spacing) = (ms.parse::<u64>()?,spacing.parse::<u64>()?);
            if !(100..=120_000).contains(&ms) || !(100..=ms).contains(&spacing) {
                return Err("Expected a 100–120000 ms observation and 100 ms or longer sample interval".into());
            }
            observe(profile,pid,session,tail,Duration::from_millis(ms),Duration::from_millis(spacing))
        }
        _ => Err(io::Error::other("Expected instrument SOURCE_XAML KEY NEW_XAML | review BMP KEYS... mode|details | observe PROFILE PID PRIVATE_SESSION KEYS... mode|details | watch PROFILE PID PRIVATE_SESSION DURATION_MS INTERVAL_MS KEYS... mode|details").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_require_exact_unambiguous_marker_observations() {
        assert_eq!(
            inputs(&["Keyboard", "Gamepad", "mode"]).unwrap().1,
            Reader::InputMode
        );
        assert_eq!(
            inputs(&[RESULT_KEY, "details"]).unwrap().1,
            Reader::ResearchResult
        );
        for invalid in [
            &["Keyboard", "details"][..],
            &["Keyboard", "Keyboard", "mode"],
            &["mode"],
            &["Keyboard", "unknown"],
        ] {
            assert!(inputs(invalid).is_err());
        }
        let node = |id, key: &str| Node {
            id,
            parent: None,
            role: "VisibilityMarker".into(),
            key: Some(key.into()),
            text: None,
            command: None,
            command_parameter: None,
            parameter_binding: None,
            visible: Some(true),
            enabled: None,
            selected: None,
            bounds: None,
            actions: Default::default(),
        };
        let snapshot = |nodes| {
            Snapshot::new(
                live_surface("profile", "fixture", "fixture"),
                1,
                0,
                Authority::RenderedMarker,
                None,
                nodes,
            )
            .unwrap()
        };
        let no_match = snapshot(vec![]);
        assert_eq!(
            Reader::InputMode.read(&no_match).unwrap(),
            "No matching input-mode marker in this frame"
        );
        let keyboard = snapshot(vec![node(1, "Keyboard")]);
        assert_eq!(
            Reader::ResearchResult.read(&keyboard).unwrap(),
            "No visible research result marker in this frame"
        );
        assert_eq!(Reader::InputMode.read(&keyboard).unwrap(), "Keyboard");
        let both = snapshot(vec![node(1, "Keyboard"), node(2, RESULT_KEY)]);
        assert!(Reader::InputMode.read(&both).is_err());
        assert_eq!(
            Reader::ResearchResult.read(&both).unwrap(),
            "GateKitResearchResult visible via RenderedMarker"
        );
        let ambiguous = snapshot(vec![node(1, RESULT_KEY), node(2, RESULT_KEY)]);
        assert!(Reader::ResearchResult.read(&ambiguous).is_err());
        let mut wrong = keyboard;
        wrong.authority = Authority::StaticAsset;
        assert!(Reader::InputMode.read(&wrong).is_err());
    }

    #[test]
    fn raster_requires_the_ordered_payload_across_adjacent_rows() {
        let key = "TestResult";
        let mut row = Vec::new();
        for [r, g, b] in colors(key) {
            for _ in 0..5 {
                row.extend([b, g, r, 255]);
            }
        }
        assert_eq!(scan_row(&row, &colors(key)), [(0, 90)]);
        assert!(scan_row(&row, &colors("Sibling")).is_empty());
        let width = 90u32;
        let mut bmp = vec![0u8; 54];
        bmp[..2].copy_from_slice(b"BM");
        for (offset, val) in [
            (2, 54 + width * 8),
            (10, 54),
            (14, 40),
            (18, width),
            (22, 2),
            (26, 0x0020_0001),
        ] {
            bmp[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
        }
        bmp.extend_from_slice(&row);
        bmp.extend_from_slice(&row);
        assert_eq!(locate(&bmp, key).unwrap().len(), 1);
        let (report, counts) = inspect(
            &bmp,
            &[key, "Sibling"],
            Reader::InputMode,
            live_surface("profile", "fixture", "fixture"),
            1,
        )
        .unwrap();
        assert_eq!(counts, [1, 0]);
        assert!(report.contains("Marker observation: TestResult"));
        bmp[54..54 + 360].fill(0);
        assert!(locate(&bmp, key).unwrap().is_empty());
        bmp.pop();
        assert!(locate(&bmp, key).is_err());
    }
}
