//! Offline qualification of the keyboard PhotoMode actor checkbox. The visual
//! witness is local to the item template and has no input, events or commands.
//! It observes bindings for QA. Neither this nor a screenshot grants authority.
use roxmltree::{Document, Node};
use sha2::{Digest, Sha256};

pub const PAGE: &str = "Mods/PhotoMode/GUI/Pages/PhotoMode.xaml";
pub const HASH: &str = "ec5585dace8eac71a48e4969bbb2cdd1c88bfd5686f5871c71a74f5f604923c9";
pub const CONTROL: &str = "ShowCharacter";
pub const COMMAND: &str = "UpdateSelectedVisibility";
const NAME: (&str, &str) = ("http://schemas.microsoft.com/winfx/2006/xaml", "Name");
const LS: &str = "clr-namespace:ls;assembly=Code";
const X: &str = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";
const MARKER: &str = "GateKitSelectedActorProbe";

fn unique<'a, 'b>(root: Node<'a, 'b>, name: &str) -> Result<Node<'a, 'b>, String> {
    let mut nodes = root
        .descendants()
        .filter(|n| n.attribute(NAME) == Some(name));
    let n = nodes.next().ok_or_else(|| format!("missing {name}"))?;
    if nodes.next().is_some() {
        return Err(format!("ambiguous {name}"));
    }
    Ok(n)
}
fn location(doc: &Document<'_>) -> Result<usize, String> {
    let page = doc.root_element();
    let tab = unique(page, "ActorTab")?;
    let selector = unique(tab, "ActorSelector")?;
    let toggle = unique(page, CONTROL)?;
    // The checkbox's namescope is the selected item's generated DataTemplate.
    // Resolving a name on the main canvas cannot attest this instance.
    let mut parents = toggle.ancestors().skip(1);
    let panel = parents.next().ok_or("no dock panel")?;
    let template = parents.next().ok_or("no actor template")?;
    let prop = parents.next().ok_or("no content template")?;
    let host = parents.next().ok_or("no actor host")?;
    if !page.has_tag_name((LS, "UIWidget"))
        || page.attribute(NAME) != Some("PhotoMode")
        || page.attribute("ContextName") != Some("PhotoMode")
        || !tab.has_tag_name((X, "TabItem"))
        || !selector.has_tag_name((LS, "LSComboBox"))
        || selector.attribute("SelectedItem") != Some("{Binding SelectedActorSettings}")
        || !host.ancestors().any(|n| n == tab)
        || !host.has_tag_name((X, "ContentControl"))
        || host.attribute("Content") != Some("{Binding SelectedItem, ElementName=ActorSelector}")
        || !prop.has_tag_name((X, "ContentControl.ContentTemplate"))
        || !template.has_tag_name((X, "DataTemplate"))
        || !panel.has_tag_name((X, "DockPanel"))
        || !toggle.has_tag_name((LS, "LSCheckBox"))
        || toggle.attribute("IsChecked") != Some("{Binding CharacterVisibility}")
        || toggle.attribute("Command")
            != Some("{Binding DataContext.UpdateSelectedVisibility, ElementName=PhotoMode }")
        || toggle.has_attribute("CommandParameter")
        || toggle
            .children()
            .any(|n| n.tag_name().name().ends_with(".CommandParameter"))
    {
        return Err("changed selected actor template or visibility command".into());
    }
    Ok(toggle.range().start)
}

// Ordered left to right. Red means the explicit alternate, dark means unknown.
// Observe both ends of the binding and the page's selected settings separately.
const FLAGS: [(&str, &str, &str, &str); 7] = [
    (CONTROL, "IsEnabled", "True", "False"),
    (CONTROL, "Visibility", "Visible", "Collapsed"),
    (CONTROL, "IsChecked", "True", "False"),
    (CONTROL, "DataContext.CharacterVisibility", "True", "False"),
    (
        "PhotoMode",
        "DataContext.SelectedActorSettings.CharacterVisibility",
        "True",
        "False",
    ),
    ("PhotoMode", "DataContext.Mode", "Gameplay", "Timeline"),
    (
        "PhotoMode",
        "DataContext.CurrentPlayer.SelectedCharacter.CharacterMode",
        "Idle",
        "InDialogue",
    ),
];
fn fragment() -> String {
    use std::fmt::Write;
    // A zero-height canvas leaves the original dock allocations unchanged.
    let mut frag = format!(
        r##"<Canvas x:Name="{MARKER}" DockPanel.Dock="Top" Height="0" ClipToBounds="False" Panel.ZIndex="200" IsHitTestVisible="False" Focusable="False"><StackPanel Canvas.Left="336" Canvas.Top="4" Orientation="Horizontal"><Border Width="16" Height="16" Background="#00FFFF"/><Border Width="16" Height="16" Background="#FF00FF"/>"##
    );
    for (element, path, yes, no) in FLAGS {
        frag.push_str(r##"<Border Width="16" Height="16"><Border.Style><Style TargetType="Border"><Setter Property="Background" Value="#202020"/><Style.Triggers>"##);
        for (state, color) in [(yes, "#00FF00"), (no, "#FF0000")] {
            write!(frag,r#"<DataTrigger Binding="{{Binding {path}, ElementName={element}, Mode=OneWay}}" Value="{state}"><Setter Property="Background" Value="{color}"/></DataTrigger>"#).unwrap();
        }
        frag.push_str("</Style.Triggers></Style></Border.Style></Border>");
    }
    frag.push_str(r##"<Border Width="16" Height="16" Background="#FFFF00"/><Border Width="16" Height="16" Background="#00FFFF"/></StackPanel></Canvas>"##);
    frag
}

/// Build a private diagnostic variant in memory. Never replaces a file or emits
/// an action. The untouched source is recoverable by removing the one sibling.
pub fn indicator(stock: &[u8]) -> Result<Vec<u8>, String> {
    if format!("{:x}", Sha256::digest(stock)) != HASH {
        return Err("unexpected PhotoMode asset".into());
    }
    let xml = std::str::from_utf8(stock).map_err(|e| e.to_string())?;
    let doc = Document::parse(xml).map_err(|e| e.to_string())?;
    let at = location(&doc)?;
    let mut modified = xml.to_owned();
    let insert = fragment();
    modified.insert_str(at, &insert);
    let check = Document::parse(&modified).map_err(|e| e.to_string())?;
    let marker = unique(check.root_element(), MARKER)?;
    if marker.range() != (at..at + insert.len())
        || location(&check)? != marker.range().end
        || marker.next_sibling_element() != Some(unique(check.root_element(), CONTROL)?)
        || marker.descendants().any(|n| {
            n.attributes().any(|a| {
                a.name().starts_with("Command")
                    || a.name() == "Binding" && !a.value().ends_with("Mode=OneWay}")
            })
        })
    {
        return Err("unverified probe placement or binding".into());
    }
    Ok(modified.into_bytes())
}

// Read colors in SDR without depending on exact tone-mapped values. Require
// two registration marks at each end plus three interior rows and columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    Cyan,
    Magenta,
    Yellow,
    Yes,
    No,
    Unknown,
}
fn color([r, g, b]: [u8; 3]) -> Color {
    let hi = r.max(g).max(b);
    let lo = r.min(g).min(b);
    if hi < 130 || hi - lo < 85 {
        return Color::Unknown;
    }
    match (hi - r < 45, hi - g < 45, hi - b < 45) {
        (false, true, true) => Color::Cyan,
        (true, false, true) => Color::Magenta,
        (true, true, false) => Color::Yellow,
        (false, true, false) => Color::Yes,
        (true, false, false) => Color::No,
        _ => Color::Unknown,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Indicator(pub [Option<bool>; 7]);
impl Indicator {
    pub fn matches(&self, visible: bool) -> bool {
        self.0 == [true, true, visible, visible, visible, true, true].map(Some)
    }
}

/// Input must be an already SDR-converted frame with a matching receipt.
pub fn from_sdr_png(bytes: &[u8], expected: (u32, u32)) -> Result<Option<Indicator>, String> {
    use image::{ImageFormat, ImageReader};
    let reader = ImageReader::with_format(std::io::Cursor::new(bytes), ImageFormat::Png);
    if expected.0 > 8192
        || expected.1 > 8192
        || reader.into_dimensions().map_err(|e| e.to_string())? != expected
    {
        return Err("frame size differs from photo receipt".into());
    }
    let img =
        image::load_from_memory_with_format(bytes, ImageFormat::Png).map_err(|e| e.to_string())?;
    read_indicator(&img.into_rgb8())
}

/// Decode only the visible built-in diagnostic strip. Never infer an enabled
/// button from a missing strip, a dark field or a partially visible marker.
pub fn read_indicator(img: &image::RgbImage) -> Result<Option<Indicator>, String> {
    use Color::*;
    let (width, height) = img.dimensions();
    if !(640..=8192).contains(&width) || !(360..=8192).contains(&height) {
        return Err("unqualified probe viewport".into());
    }
    let sample = |x, y| color(img[(x, y)].0);
    let mut result: Option<(u32, u32, Indicator)> = None;
    for y in (1..height - 1).step_by(2) {
        let mut x = width / 2;
        while x < width {
            if sample(x, y) != Cyan {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && sample(x, y) == Cyan {
                x += 1;
            }
            let cell = x - start;
            if !(6..=64).contains(&cell) || x >= width || sample(x, y) != Magenta {
                continue;
            }
            let mut end = x;
            while end < width && sample(end, y) == Magenta {
                end += 1;
            }
            if (end - x).abs_diff(cell) > 2 {
                continue;
            }
            let mut z = start + cell * 10;
            z = z.saturating_sub(cell);
            while z < width && sample(z, y) != Cyan && z <= start + cell * 11 + 3 {
                z += 1;
            }
            if z >= width || sample(z, y) != Cyan || z <= end {
                continue;
            }
            let step = (z - start) as f64 / 10.;
            if (step - cell as f64).abs() > 1.5 || z + step.ceil() as u32 > width {
                continue;
            }
            let inset = cell / 4;
            if y < inset || y + inset >= height {
                continue;
            }
            let pick = |i: usize| {
                let x = start + ((i as f64 + 0.5) * step) as u32;
                let expected = sample(x, y);
                if [x - inset, x, x + inset].into_iter().any(|u| {
                    [y - inset, y, y + inset]
                        .into_iter()
                        .any(|v| sample(u, v) != expected)
                }) {
                    Unknown
                } else {
                    expected
                }
            };
            if [pick(0), pick(1), pick(9), pick(10)] != [Cyan, Magenta, Yellow, Cyan] {
                continue;
            }
            let bits = Indicator(std::array::from_fn(|n| match pick(n + 2) {
                Yes => Some(true),
                No => Some(false),
                _ => None,
            }));
            if let Some((x0, y0, value)) = &result {
                if x0.abs_diff(start) > 2 || y0.abs_diff(y) >= cell || value != &bits {
                    return Err("ambiguous probe strip".into());
                }
            } else {
                result = Some((start, y, bits))
            }
        }
    }
    Ok(result.map(|(_, _, value)| value))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn strip(img: &mut image::RgbImage, y: u32, visible: bool) {
        let red = [224, 37, 25];
        let green = [43, 209, 36];
        let cyan = [31, 235, 237];
        let v = if visible { green } else { red };
        for (i, c) in [
            cyan,
            [217, 32, 225],
            green,
            green,
            v,
            v,
            v,
            green,
            green,
            [213, 220, 47],
            cyan,
        ]
        .into_iter()
        .enumerate()
        {
            for j in 0..16 {
                for k in 0..16 {
                    img[(500 + i as u32 * 16 + j, y + k)] = image::Rgb(c);
                }
            }
        }
    }
    #[test]
    fn unavailable_wrong_duplicates_and_clean_restore() {
        let mut img = image::RgbImage::new(800, 450);
        assert_eq!(read_indicator(&img).unwrap(), None);
        for visible in [true, false, true] {
            strip(&mut img, 128, visible);
            let value = read_indicator(&img).unwrap().unwrap();
            assert!(value.matches(visible));
            assert!(!value.matches(!visible));
        }
        for i in 0..16 {
            for j in 0..16 {
                img[(500 + 3 * 16 + i, 128 + j)] = image::Rgb([31, 31, 31]);
            }
        }
        assert!(!read_indicator(&img).unwrap().unwrap().matches(true));
        strip(&mut img, 200, true);
        assert!(read_indicator(&img).is_err());
    }
    #[test]
    fn no_implicit_mutator_or_timer() {
        let body = fragment();
        assert_eq!(body.matches("Mode=OneWay").count(), 14);
        for bad in [
            "Command",
            "Timer",
            "EventTrigger",
            "ChangeProperty",
            "KeyPress",
            "TwoWay",
        ] {
            assert!(!body.contains(bad));
        }
        assert!(indicator(body.as_bytes()).is_err());
    }
}
