#![windows_subsystem = "windows"]
//! The manager owns every command. The desktop keeps only navigation, form and display state.
use gpui::{prelude::*, *};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

mod actions;
mod artwork;
mod assets;
mod capture;
#[cfg(feature = "visual-tests")]
mod exercise;
mod field;
mod i18n;
mod inspection;
mod instance;
mod jobs;
mod model;
mod preferences;
mod reorder;
mod sidebar;
mod theme;
mod view;
mod watch;

use actions::{Action, Form, Menu, Overlay, PathKind};
use field::Field;
use gatekit_manager::Cancellation;
use gatekit_manager::desktop::Preferences;
use gatekit_manager::layout::{Layout, Sort};
use i18n::{message, tr};
use model::{Data, ModFilter, Page, args, bytes, renderer, scoped, state, strings};
use serde_json::json;
use sidebar::Sidebar;
use theme::*;

struct Desktop {
    instance: Option<instance::Instance>,
    preferences: Preferences,
    pending_locale: Option<i18n::Messages>,
    preferences_valid: bool,
    accent_field: Entity<Field>,
    pin_pending: bool,
    shortcut_pending: bool,
    drawer: bool,
    clock: view::date::Clock,
    spinner: Option<std::time::Instant>,
    focus: FocusHandle,
    dialog_focus: FocusHandle,
    dialog_end: FocusHandle,
    search: Entity<Field>,
    filter: Entity<Field>,
    logo: Arc<RenderImage>,
    artwork: artwork::Cache,
    profiles: Vec<Value>,
    profile_id: String,
    sidebar: Sidebar,
    renderer_menu: Option<bool>,
    page: Page,
    mod_filter: ModFilter,
    resource_page: usize,
    info: Value,
    content: Value,
    detail: Value,
    selection: String,
    marked: BTreeSet<String>,
    profiles_scroll: ListState,
    items_scroll: UniformListScrollHandle,
    overlay: Overlay,
    message: String,
    error: bool,
    catalog_error: bool,
    busy: Option<jobs::Job>,
    captures: capture::History,
    reading: Option<String>,
    request: Arc<Cancellation>,
    detail_request: Arc<Cancellation>,
    waiting: HashSet<u32>,
    refresh_pending: bool,
    monitor: Option<watch::Monitor>,
    inventory_request: Arc<Cancellation>,
    dirty_profiles: HashSet<String>,
    first_catalog: bool,
    checks: HashMap<Vec<String>, Value>,
    #[cfg(feature = "visual-tests")]
    preview: bool,
}

impl Desktop {
    // Construct the view before attaching external profile and lifecycle work.
    fn build_view(
        window: &mut Window,
        cx: &mut Context<Self>,
        instance: Option<instance::Instance>,
    ) -> Self {
        let mut settings_error = None;
        let preferences = if instance.is_none() {
            Preferences {
                shortcuts_offered: true,
                #[cfg(feature = "visual-tests")]
                locale: std::env::var("GATEKIT_PREVIEW_LOCALE").unwrap_or_else(|_| "en".into()),
                ..Default::default()
            }
        } else {
            Preferences::load().unwrap_or_else(|e| {
                settings_error = Some(e);
                Preferences::default()
            })
        };
        let locale_error = i18n::load(&preferences.locale, instance.is_some()).err();
        theme::apply(preferences.appearance, window.appearance());
        let accent_field = cx.new(|cx| {
            let mut field = Field::new("#RRGGBB", cx);
            field.set(format!("#{:06X}", preferences.appearance.accent), cx);
            field
        });
        cx.observe_window_appearance(window, |s, w, cx| {
            theme::apply(s.preferences.appearance, w.appearance());
            cx.refresh_windows();
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let search = cx.new(|cx| Field::new("profile.search", cx));
        let filter = cx.new(|cx| Field::new("profile.filter", cx));
        cx.observe(&search, |s, _, cx| {
            s.rebuild_sidebar(true, cx);
            cx.notify()
        })
        .detach();
        cx.observe(&filter, |s, _, cx| {
            s.resource_page = 0;
            s.items_scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify()
        })
        .detach();
        let close = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            close
                .upgrade()
                .is_none_or(|s| s.update(cx, |view, cx| view.before_close(cx)))
        });
        let mut logo = image::load_from_memory(gatekit_manager::branding())
            .expect("Embedded manager icon")
            .thumbnail(100, 100)
            .to_rgba8();
        for pixel in logo.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let mut view = Self {
            instance,
            preferences_valid: settings_error.is_none(),
            pending_locale: None,
            accent_field,
            pin_pending: false,
            shortcut_pending: false,
            drawer: false,
            clock: Default::default(),
            spinner: None,
            focus,
            dialog_focus: cx.focus_handle().tab_stop(false),
            dialog_end: cx.focus_handle().tab_stop(false),
            search,
            filter,
            logo: Arc::new(RenderImage::new([image::Frame::new(logo)])),
            artwork: artwork::Cache::default(),
            profiles: Vec::new(),
            profile_id: preferences.last_profile.clone(),
            preferences,
            sidebar: Sidebar {
                animate: sidebar::motion_enabled(),
                ..Default::default()
            },
            renderer_menu: None,
            page: Page::Overview,
            mod_filter: ModFilter::All,
            resource_page: 0,
            info: Value::Null,
            content: Value::Null,
            detail: Value::Null,
            selection: String::new(),
            marked: BTreeSet::new(),
            profiles_scroll: ListState::new(0, ListAlignment::Top, unit(58.)),
            items_scroll: UniformListScrollHandle::new(),
            overlay: Overlay::None,
            message: String::new(),
            error: false,
            catalog_error: false,
            busy: None,
            captures: capture::History::default(),
            reading: None,
            request: Arc::default(),
            detail_request: Arc::default(),
            waiting: HashSet::new(),
            refresh_pending: false,
            monitor: None,
            inventory_request: Arc::default(),
            dirty_profiles: HashSet::new(),
            first_catalog: true,
            checks: HashMap::new(),
            #[cfg(feature = "visual-tests")]
            preview: std::env::var_os("GATEKIT_PREVIEW").is_some(),
        };
        if let Some(e) = settings_error.or(locale_error) {
            view.fail(e);
        }
        view
    }

    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        instance: Option<instance::Instance>,
    ) -> Self {
        let mut view = Self::build_view(window, cx, instance);
        if let Some(owner) = &view.instance
            && let Err(e) = owner.announce(window)
        {
            view.fail(e);
        }
        #[cfg(feature = "visual-tests")]
        if view.preview {
            exercise::begin(&mut view, window, cx);
            return view;
        }
        cx.observe_window_activation(window, |s, w, cx| {
            s.sidebar.animate = w.is_window_active() && sidebar::motion_enabled();
            cx.notify();
            if w.is_window_active() && s.reading.is_none() {
                s.refresh_if_idle(cx);
            }
        })
        .detach();
        view.monitor = watch::Monitor::start(cx).map_err(|e| view.fail(e)).ok();
        view.refresh(true, cx);
        let desktop = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let _ = desktop.update(cx, |s, cx| s.check_update(vec!["update".into()], true, cx));
        });
        view
    }
}

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if let Some(result) = gatekit_manager::firewall_helper(&args) {
        return if result.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    #[cfg(feature = "visual-tests")]
    let _ = exercise::START.set(std::time::Instant::now());
    let focus = !cfg!(feature = "visual-tests") || std::env::var_os("GATEKIT_PREVIEW").is_none();
    let instance = if focus {
        match instance::Instance::acquire() {
            Ok(Some(instance)) => Some(instance),
            Ok(None) => return ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Cannot activate GateKit Manager: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    if focus && let Err(error) = gatekit_manager::recover_installation() {
        // A replaced executable must exit before starting the desktop or dispatching work.
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
        let _ = i18n::load("", false);
        let detail = i18n::diagnostic(&error.to_string());
        let report = if detail == tr("update.restart") {
            detail
        } else {
            message("update.recovery", json!({"error": detail}))
        };
        let body: Vec<_> = report.encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                windows_sys::w!("GateKit Manager"),
                MB_ICONERROR,
            );
        }
        return ExitCode::FAILURE;
    }
    let failed = Arc::new(AtomicBool::new(false));
    let startup = failed.clone();
    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            if let Err(error) = assets::register(cx) {
                eprintln!("Cannot initialize Manager fonts: {error}");
                startup.store(true, Ordering::Release);
                cx.quit();
                return;
            }
            #[cfg(feature = "visual-tests")]
            let interactive = !exercise::roundtrip::requested()
                && !exercise::shell::requested()
                && !exercise::inspect::requested();
            #[cfg(not(feature = "visual-tests"))]
            let interactive = true;
            let bounds = Bounds::centered(None, size(px(1170.), px(742.)), cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            let open = cx.open_window(
                WindowOptions {
                    show: interactive,
                    focus,
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(890.), px(552.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("GateKit Manager".into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |window, cx| cx.new(|cx| Desktop::new(window, cx, instance)),
            );
            cx.spawn(async move |cx| {
                if let Err(e) = open.await {
                    eprintln!("Cannot open GateKit Manager: {e:#}");
                    startup.store(true, Ordering::Release);
                    cx.update(|cx| cx.quit());
                } else if focus {
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
    if failed.load(Ordering::Acquire) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
