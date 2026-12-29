//! Hidden, read-only portrait exercise. Real profile reads finish before any
//! synthetic rows are installed. Only GPUI's own rendered scene is captured.
use super::*;
use crate::artwork::Pictures;
use gatekit_manager::desktop::Mode;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::RefCell, env, fs, path::Path};
use windows_sys::Win32::Foundation::HWND;

pub fn requested() -> bool {
    env::var("GATEKIT_PREVIEW").as_deref() == Ok("portraits")
}

thread_local! {
    static SAMPLE: RefCell<Option<Pictures>> = const { RefCell::new(None) };
    static SHEET: RefCell<Option<(bool, Vec<Pair>)>> = const { RefCell::new(None) };
}

pub fn fixture() -> Option<Pictures> {
    SAMPLE.with_borrow(Clone::clone)
}

struct Pair {
    name: String,
    images: [Arc<RenderImage>; 2],
}

fn pairs(path: &Path) -> Vec<Pair> {
    let mut samples = Vec::new();
    for entry in fs::read_dir(path).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        let Some(name) = file.strip_suffix("-png.png") else {
            continue;
        };
        let images = ["png", "avif"].map(|codec| {
            let mut pixels = image::open(path.join(format!("{name}-{codec}.png")))
                .unwrap()
                .into_rgba8();
            assert_eq!(pixels.dimensions(), (256, 256));
            for pixel in pixels.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            Arc::new(RenderImage::new([image::Frame::new(pixels)]))
        });
        samples.push(Pair {
            name: name.into(),
            images,
        });
    }
    samples.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(samples.len(), 12);
    samples
}

pub fn gallery() -> Option<Div> {
    SHEET.with_borrow(|state| {
        let (light, pairs) = state.as_ref()?;
        let (paper, ink) = if *light {
            (0xffffff, 0x101217)
        } else {
            (0x101217, 0xffffff)
        };
        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .bg(rgb(paper))
                .text_color(rgb(ink))
                .p_3()
                .gap_3()
                .children(pairs.chunks(4).map(|line| {
                    div()
                        .flex()
                        .gap_3()
                        .justify_center()
                        .children(line.iter().map(|pair| {
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .child(format!("{}    PNG  /  AVIF", pair.name))
                                .child(
                                    div().flex().gap_1().children(
                                        pair.images
                                            .iter()
                                            .map(|image| img(image.clone()).size(px(100.))),
                                    ),
                                )
                        }))
                })),
        )
    })
}

fn check_hidden(hwnd: HWND) {
    let mut owner = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
        assert_eq!(owner, std::process::id());
        assert_eq!(IsWindowVisible(hwnd), 0);
    }
}

async fn resize(cx: &mut AsyncWindowContext, width: i32, height: i32, dpi: i32) {
    let handle = cx
        .update(|w, _| {
            let RawWindowHandle::Win32(native) =
                HasWindowHandle::window_handle(w).unwrap().as_raw()
            else {
                unreachable!()
            };
            native.hwnd.get()
        })
        .unwrap();
    cx.background_executor()
        .spawn(async move {
            let hwnd = handle as HWND;
            check_hidden(hwnd);
            let rect = RECT {
                left: 0,
                top: 0,
                right: width * dpi / 96,
                bottom: height * dpi / 96,
            };
            // Send synchronously outside the UI thread so the suggested rectangle
            // stays alive through the native DPI callback.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    (dpi | (dpi << 16)) as usize,
                    (&rect as *const RECT) as isize,
                );
            }
            check_hidden(hwnd);
        })
        .await;
    cx.update(|w, _| {
        assert_eq!(w.scale_factor(), dpi as f32 / 96.);
        eprintln!(
            "portrait viewport {:?} scale {}",
            w.viewport_size(),
            w.scale_factor()
        );
    })
    .unwrap();
}

async fn shot(cx: &mut AsyncWindowContext, out: &Path, name: &str) {
    let pixels = cx
        .update(|w, c| {
            w.draw(c).clear(c);
            w.render_to_image().unwrap()
        })
        .unwrap();
    assert!(pixels.width() > 700);
    let path = out.join(format!("{name}.png"));
    cx.background_executor()
        .spawn(async move {
            pixels
                .write_to(
                    &mut fs::File::create_new(path).unwrap(),
                    image::ImageFormat::Png,
                )
                .unwrap();
        })
        .await;
    eprintln!("captured {name}");
}

type Revisions = HashSet<(String, String)>;

async fn ready(
    cx: &mut AsyncWindowContext,
    view: &Entity<Desktop>,
    changed: &async_channel::Receiver<()>,
    previous: Option<&Revisions>,
) -> Pictures {
    let mut preview = false;
    loop {
        let current = cx.update(|w, c| {
            let s = view.read(c);
            assert!(!s.error, "{}", s.message);
            if s.first_catalog
                || s.reading.is_some()
                || s.content.is_null()
                || (s.page == Page::Overview && s.info.is_null())
            {
                return None;
            }
            assert!(!s.root().is_empty());
            let version = s.selected().s("version_key");
            if let Some(seen) = previous
                && (version.is_empty() || seen.contains(&(s.selection.clone(), version.to_owned())))
            {
                return None;
            }
            let empty = version.is_empty();
            // GPUI requests the selected slot and visible headers during draw.
            w.draw(c).clear(c);
            let pictures = if empty {
                Pictures::default()
            } else {
                view.update(c, |s, cx| s.selected_artwork(cx))?
            };
            let s = view.read(c);
            if !preview && pictures.image.is_some() {
                metric("preview");
                preview = true;
            }
            if s.artwork.loading() {
                return None;
            }
            eprintln!(
                "profile={} page={:?} saves={} slot={} revision={} layers={} host={:?} diagnostic={:?}",
                s.profile_id,
                s.page,
                s.rows().len(),
                s.selection,
                s.selected().s("version_key"),
                pictures.party.iter().flatten().count(),
                pictures.host,
                pictures.diagnostic,
            );
            Some(pictures)
        }).unwrap();
        if let Some(pictures) = current {
            return pictures;
        }
        changed.recv().await.unwrap();
    }
}

async fn samples(
    cx: &mut AsyncWindowContext,
    view: &Entity<Desktop>,
    out: &Path,
    original: Pictures,
) {
    let images = original.party.iter().flatten().collect::<Vec<_>>();
    assert!(
        !images.is_empty(),
        "Choose a profile with an available portrait"
    );
    resize(cx, 890, 710, 144).await;
    shot(cx, out, "saves-narrow").await;
    for (count, name) in [
        (1, "fixture-one-no-preview"),
        (2, "fixture-two-missing-mod"),
        (4, "fixture-four-ambiguous"),
        (10, "fixture-extended"),
    ] {
        let mut pictures = original.clone();
        pictures.party = images
            .iter()
            .cycle()
            .take(count)
            .map(|image| Some((*image).clone()))
            .collect();
        pictures.diagnostic = None;
        pictures.host = None;
        if count == 1 {
            pictures.image = None;
        }
        if count == 2 {
            pictures.party.insert(1, None);
            pictures.diagnostic =
                Some("Missing portrait resources for the second party member".into());
        }
        let members = (0..pictures.party.len())
            .map(|i| json!({"party_index":i, "origin":format!("Member {}",i+1)}))
            .collect::<Vec<_>>();
        SAMPLE.replace(Some(pictures));
        // No archive key. The fixture cannot trigger a filesystem lookup
        // or inherit a previous campaign portrait.
        let slot = json!({
            "slot": "Fixture", "party": members, "date": "2026-10-15T10:00:00Z",
            "name": "A long journey through the Shadow-Cursed Lands to the Last Light Inn and Moonrise Towers",
            "location": "Shadow-Cursed Lands · Last Light Inn · The bridge across the river",
            "campaign": "fixture", "campaign_name": "An exceptionally long campaign title with several companions",
            "class": "Fighter", "kind": "manual"
        });
        cx.update(|_, c| {
            view.update(c, |s, cx| {
                s.preferences.appearance.mode = if count == 1 || count == 4 {
                    Mode::Light
                } else {
                    Mode::Dark
                };
                s.selection = slot.s("slot").into();
                s.content = json!({"saves":[slot]});
                cx.notify();
            })
        })
        .unwrap();
        shot(cx, out, name).await;
    }
    SAMPLE.replace(None);
}

// Exercise selection and close while the background worker still owns
// the previous request. Wait for the actual screenshot, not a timer.
async fn interrupt(
    cx: &mut AsyncWindowContext,
    view: &Entity<Desktop>,
    changed: &async_channel::Receiver<()>,
    action: &str,
    out: &Path,
) {
    loop {
        let pending = cx
            .update(|w, c| {
                let s = view.read(c);
                assert!(!s.error, "{}", s.message);
                if s.first_catalog || s.reading.is_some() || s.content.is_null() {
                    return false;
                }
                w.draw(c).clear(c);
                view.update(c, |s, cx| {
                    if !s.selected_artwork(cx).is_some_and(|p| p.image.is_some()) {
                        return false;
                    }
                    assert!(
                        s.artwork.portrait_pending(),
                        "use a cold profile with a screenshot"
                    );
                    metric("interrupt");
                    match action {
                        "close" => {
                            assert!(s.before_close(cx));
                            assert!(!s.artwork.portrait_pending());
                            w.remove_window();
                        }
                        "campaign" => {
                            let target = s
                                .rows()
                                .iter()
                                .find(|row| {
                                    row.s("campaign") != s.selected().s("campaign")
                                        && !row.s("version_key").is_empty()
                                })
                                .unwrap()
                                .s("slot")
                                .to_owned();
                            s.act(Action::Select(target.clone()), w, cx);
                            assert_eq!(s.selection, target);
                            assert!(s.selected_artwork(cx).is_none());
                        }
                        id => {
                            assert_ne!(s.profile_id, id);
                            s.act(Action::Profile(id.to_owned()), w, cx);
                            assert!(!s.artwork.portrait_pending());
                            assert!(s.selected_artwork(cx).is_none());
                        }
                    }
                    true
                })
            })
            .unwrap();
        if pending {
            break;
        }
        changed.recv().await.unwrap();
    }
    if action != "close" {
        let _ = ready(cx, view, changed, None).await;
        if action != "campaign" {
            cx.update(|_, c| assert_eq!(view.read(c).profile_id, action))
                .unwrap();
        }
        shot(cx, out, "interrupted").await;
        cx.update(|_, c| c.quit()).unwrap();
    }
}

pub fn begin(view: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>) {
    assert!(env::var_os("GATEKIT_HOME").is_some());
    let profile = env::var("GATEKIT_PREVIEW_PROFILE").unwrap();
    assert!(!profile.is_empty());
    let out = PathBuf::from(env::var_os("GATEKIT_PORTRAIT_OUTPUT").unwrap());
    assert!(out.is_absolute());
    fs::create_dir_all(&out).unwrap();
    let watch = env::var("GATEKIT_PORTRAIT_WATCH").map_or(0, |v| v.parse::<usize>().unwrap());
    assert!(watch <= 2);
    let (tx, rx) = async_channel::bounded(1);
    cx.observe_self(move |_, _| {
        let _ = tx.try_send(());
    })
    .detach();
    if watch > 0 {
        view.monitor = Some(watch::Monitor::start(cx).unwrap());
    }
    view.profile_id = profile;
    let interrupt_action = env::var("GATEKIT_PORTRAIT_INTERRUPT").ok();
    view.page = if interrupt_action.as_deref() == Some("campaign") {
        Page::Saves
    } else {
        Page::Overview
    };
    view.refresh(true, cx);
    cx.spawn_in(w, async move |weak, cx| {
        let view = weak.upgrade().unwrap();
        resize(cx, 1360, 820, 96).await;
        if let Some(action) = interrupt_action {
            interrupt(cx, &view, &rx, &action, &out).await;
            return;
        }
        let mut seen = Revisions::new();
        for i in 0..=watch {
            let _ = ready(cx, &view, &rx, (i > 0).then_some(&seen)).await;
            cx.update(|_, c| {
                let s = view.read(c);
                assert_eq!(s.page, Page::Overview);
                seen.extend(
                    s.rows()
                        .iter()
                        .map(|row| (row.s("slot").to_owned(), row.s("version_key").to_owned())),
                );
            })
            .unwrap();
            let name = if i == 0 {
                "overview".into()
            } else {
                format!("revision-{i}")
            };
            metric(&name);
            shot(cx, &out, &name).await;
        }
        if let Ok(other) = env::var("GATEKIT_PORTRAIT_SWITCH") {
            let initial = cx
                .update(|_, c| {
                    let s = view.read(c);
                    assert!(
                        s.profiles
                            .iter()
                            .any(|p| p.s("id") == other && !p.b("offline"))
                    );
                    assert_ne!(other, s.profile_id);
                    s.profile_id.clone()
                })
                .unwrap();
            for (id, name) in [(other, "switched"), (initial, "restored")] {
                metric(&format!("{name}_request"));
                cx.update(|w, c| view.update(c, |s, cx| s.act(Action::Profile(id.clone()), w, cx)))
                    .unwrap();
                let _ = ready(cx, &view, &rx, None).await;
                cx.update(|_, c| assert_eq!(view.read(c).profile_id, id))
                    .unwrap();
                metric(name);
                shot(cx, &out, name).await;
            }
        }
        cx.update(|w, c| view.update(c, |s, cx| s.act(Action::Page(Page::Saves), w, cx)))
            .unwrap();
        let selected = ready(cx, &view, &rx, None).await;
        shot(cx, &out, "saves").await;
        if let Ok(limit) = env::var("GATEKIT_PORTRAIT_SLOTS") {
            let limit = limit.parse::<usize>().unwrap();
            let targets = cx
                .update(|_, c| {
                    view.read(c)
                        .rows()
                        .iter()
                        .take(limit)
                        .map(|row| row.s("slot").to_owned())
                        .collect::<Vec<_>>()
                })
                .unwrap();
            for (index, target) in targets.into_iter().enumerate().skip(1) {
                let start = std::time::Instant::now();
                cx.update(|w, c| {
                    view.update(c, |s, cx| {
                        s.act(Action::Select(target.clone()), w, cx);
                        let cached = s
                            .selected_artwork(cx)
                            .map_or(0, |p| p.party.iter().flatten().count());
                        eprintln!(
                            "selection {index} immediate={cached} elapsed={:?}",
                            start.elapsed()
                        );
                    })
                })
                .unwrap();
                let _ = ready(cx, &view, &rx, None).await;
                eprintln!("selection {index} ready={:?}", start.elapsed());
                cx.update(|_, c| assert_eq!(view.read(c).selection, target))
                    .unwrap();
                shot(cx, &out, &format!("campaign-{}", index + 1)).await;
            }
            if env::var_os("GATEKIT_PORTRAIT_COLLAPSE").is_some() {
                let campaign = cx
                    .update(|_, c| view.read(c).selected().s("campaign").to_owned())
                    .unwrap();
                let before = ready(cx, &view, &rx, None).await;
                assert!(!campaign.is_empty() && !before.party.is_empty());
                for name in ["collapsed", "expanded"] {
                    cx.update(|w, c| {
                        view.update(c, |s, cx| {
                            s.act(Action::Campaign(campaign.clone()), w, cx);
                            assert_eq!(s.campaign_collapsed(&campaign), name == "collapsed");
                            let after = s.selected_artwork(cx).unwrap();
                            assert_eq!(after.party.len(), before.party.len());
                            for (a, b) in after.party.iter().zip(&before.party) {
                                match (a, b) {
                                    (Some(a), Some(b)) => assert!(Arc::ptr_eq(&a.image, &b.image)),
                                    (None, None) => (),
                                    _ => panic!("party changed on campaign toggle"),
                                }
                            }
                        })
                    })
                    .unwrap();
                    let _ = ready(cx, &view, &rx, None).await;
                    shot(cx, &out, name).await;
                }
            }
            if env::var_os("GATEKIT_PORTRAIT_RETURN").is_some() {
                for page in [Page::Mods, Page::Saves] {
                    cx.update(|w, c| view.update(c, |s, cx| s.act(Action::Page(page), w, cx)))
                        .unwrap();
                    let _ = ready(cx, &view, &rx, None).await;
                }
                shot(cx, &out, "returned").await;
            }
            if env::var_os("GATEKIT_PORTRAIT_REAL_ONLY").is_some() {
                resize(cx, 890, 710, 144).await;
                let _ = ready(cx, &view, &rx, None).await;
                shot(cx, &out, "saves-narrow").await;
            }
        }
        if watch == 0 && env::var_os("GATEKIT_PORTRAIT_REAL_ONLY").is_none() {
            cx.update(|w, c| {
                view.update(c, |s, cx| s.act(Action::Menu(actions::Menu::Item), w, cx))
            })
            .unwrap();
            shot(cx, &out, "save-menu").await;
            cx.update(|_, c| {
                view.update(c, |s, cx| {
                    s.overlay = Overlay::None;
                    cx.notify()
                })
            })
            .unwrap();
            samples(cx, &view, &out, selected).await;
        }
        if let Some(path) = env::var_os("GATEKIT_PORTRAIT_PAIRS") {
            resize(cx, 1360, 820, 96).await;
            let pairs = cx
                .background_executor()
                .spawn(async move { pairs(Path::new(&path)) })
                .await;
            SHEET.replace(Some((false, pairs)));
            cx.update(|_, c| {
                view.update(c, |s, cx| {
                    s.page = Page::Overview;
                    cx.notify()
                })
            })
            .unwrap();
            shot(cx, &out, "codec-dark").await;
            SHEET.with_borrow_mut(|sheet| sheet.as_mut().unwrap().0 = true);
            cx.update(|_, c| view.update(c, |_, cx| cx.notify()))
                .unwrap();
            shot(cx, &out, "codec-light").await;
            SHEET.replace(None);
        }
        use windows_sys::Win32::System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::GetCurrentProcess,
        };
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: the pseudo-handle is valid for this process and the output
        // buffer lives through the synchronous call.
        assert_ne!(
            unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) },
            0
        );
        eprintln!("peak_working_set_bytes={}", counters.PeakWorkingSetSize);
        cx.update(|_, c| c.quit()).unwrap();
    })
    .detach();
}
