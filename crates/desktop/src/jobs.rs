//! A changed selection supersedes pending reads. Only explicit user actions
//! mutate state, and those always finish or roll back before we allow closing.
use super::*;

pub(super) fn capture_receipt(shot: bool, data: &Value) -> String {
    let mut text = if shot {
        message(
            "job.shot",
            json!({"width":data.n("width"),"height":data.n("height"),"path":data.s("path")}),
        )
    } else {
        let mut summary = message(
            "job.recording",
            json!({"width":data.n("width"),"height":data.n("height"),
                "count": data.n("frames").max(data.n("count")), "missed":data.n("missed_intervals")}),
        );
        if !data.b("complete") {
            summary.push('\n');
            summary.push_str(&message(
                "job.interrupted",
                json!({"error":i18n::diagnostic(data.s("error"))}),
            ));
        }
        format!("{summary}\n{}", data.s("path"))
    };
    if !data.s("gif").is_empty() {
        text.push_str(&format!("\nGIF · {}", data.s("gif")));
    }
    let mut seen = BTreeSet::new();
    for warning in [data.s("warning"), data["color"].s("warning")]
        .into_iter()
        .chain(
            data.items("samples")
                .iter()
                .map(|s| s["color"].s("warning")),
        )
        .filter(|s| !s.is_empty() && seen.insert(*s))
    {
        text.push('\n');
        text.push_str(&i18n::diagnostic(warning));
    }
    text
}

#[core::prelude::v1::test]
fn capture_receipts_distinguish_partial_gifs_and_series() {
    let gif = json!({"frames": 45,"width":1280,"height":720,"path":"clip.gif","complete":false,
        "error":"lost surface","missed_intervals":5,"encoded_frames":13,
        "samples":[{"color":{"warning":"Extended gamut or HDR range mapped to SDR"}},
                   {"color":{"warning":"Extended gamut or HDR range mapped to SDR"}}],
        "color":{"warning":"Limited preview. Source range and presentation freshness are unverified."}});
    let series = json!({"count":50,"width":1280,"height":720,"path":"Frames","complete":true,
        "missed_intervals":0,"warning":"Extended gamut or HDR range mapped to SDR"});
    for locale in ["en", "ru"] {
        i18n::load(locale, false).unwrap();
        let partial = capture_receipt(false, &gif);
        assert!(
            partial.contains("45") && !partial.contains("13") && partial.contains("lost surface")
        );
        assert!(partial.contains("clip.gif") && partial.contains(&tr("errors.capture_limited")));
        assert_eq!(partial.matches(&tr("errors.capture_range")).count(), 1);
        let interrupted = i18n::diagnostic(
            "Series exceeds the 512 MiB frame budget. Partial series: Frames/manifest.json",
        );
        assert!(
            interrupted.contains(&tr("capture.budget"))
                && interrupted.ends_with("Frames/manifest.json")
        );
        let ready = capture_receipt(false, &series);
        assert!(
            ready.contains("50")
                && ready.contains("Frames")
                && ready.contains(&tr("errors.capture_range"))
        );
    }
}
// Bound background disk work. Explicit commands bypass this queue. Profile
// snapshots never take the exclusive launch or recovery leases.
fn execute_observed(
    command: Vec<String>,
    progress: impl Fn(String),
    cancel: &Cancellation,
) -> io::Result<Value> {
    execute_checked(command, progress, cancel, None)
}
fn execute_checked(
    command: Vec<String>,
    progress: impl Fn(String),
    cancel: &Cancellation,
    expected: Option<(&str, &str)>,
) -> io::Result<Value> {
    static READS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = expected
        .is_none()
        .then(|| READS.lock().unwrap_or_else(|e| e.into_inner()));
    if cancel.is_cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
    }
    if let Some((path, id)) = expected
        && !path.is_empty()
        && command.iter().any(|arg| arg == path)
    {
        gatekit_manager::check_profile(std::path::Path::new(path), id)?;
    }
    gatekit_manager::execute_observed(command, progress, cancel)
}

pub struct Job {
    pub label: String,
    pub cancel: Arc<Cancellation>,
    pub transition: Option<&'static str>,
}

fn replace(current: &mut Arc<Cancellation>) -> Arc<Cancellation> {
    current.cancel();
    *current = Arc::default();
    current.clone()
}

// BG3 may remove the previous archive before publishing its replacement.
// The .saved marker can also arrive while the new archive is still locked.
fn unstable_saves(old: &Value, next: &Value, running: bool) -> bool {
    let saves = next.items("saves");
    if saves.iter().any(|r| r.b("pending")) {
        return true;
    }
    if !running {
        return false;
    }
    let complete = |v: &Value| {
        v.items("saves")
            .iter()
            .filter(|s| s["date"].is_string())
            .count()
    };
    complete(next) < complete(old)
}

/// Keep the selection through disconnects, including a cold start. A stale row
/// may carry an icon, process or package summary from a now unrelated folder.
fn disconnected(
    registered: &[Value],
    mut previous: HashMap<String, Value>,
    missing: &[PathBuf],
) -> Vec<Value> {
    let mut rows = registered.to_owned();
    for row in &mut rows {
        if let Some(old) = previous.remove(row.s("id"))
            && old.s("root") == row.s("root")
        {
            row["name"] = old["name"].clone();
            row["group"] = old["group"].clone();
        }
    }
    for old in previous.into_values() {
        if missing
            .iter()
            .any(|root| root == std::path::Path::new(old.s("root")))
            && !rows.iter().any(|row| row.s("root") == old.s("root"))
        {
            rows.push(serde_json::json!({
                "offline":true,"id":old["id"],"root":old["root"],
                "name":old["name"],"group":old["group"]
            }));
        }
    }
    rows
}

impl Desktop {
    pub fn fail(&mut self, e: impl std::fmt::Display) {
        self.error = true;
        self.catalog_error = false;
        self.message = i18n::diagnostic(&e.to_string());
    }
    pub fn refresh_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.reading.is_some()
            || !matches!(self.overlay, Overlay::None)
            || cx.has_active_drag()
        {
            self.refresh_pending = true;
        } else {
            self.refresh(true, cx)
        }
    }

    fn apply_catalog(&mut self, mut data: Value, cx: &mut Context<Self>) {
        let first = std::mem::take(&mut self.first_catalog);
        let had_profile = !self.profile().is_null();
        let identity =
            |p: &Value| json!([p["id"], p["root"], p["offline"], p["vanilla"], p["game"]]);
        let before = identity(self.profile());
        let anchor = self.profile_anchor();
        let missing = strings(data.items("unavailable"))
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        let mut old = std::mem::take(&mut self.profiles)
            .into_iter()
            .map(|p| (p.s("id").to_owned(), p))
            .collect::<HashMap<_, _>>();
        self.profiles = serde_json::from_value(data["profiles"].take()).unwrap_or_default();
        #[cfg(feature = "visual-tests")]
        if self.preview
            && first
            && exercise::library_reads()
            && self.profile().is_null()
            && let Some(p) = self
                .profiles
                .iter()
                .find(|p| p.s("name") == self.profile_id)
        {
            self.profile_id = p.s("id").to_owned();
        }
        for row in &mut self.profiles {
            if let Some(mut previous) = old.remove(row.s("id"))
                && previous.s("root") == row.s("root")
                && !previous.b("offline")
            {
                if previous["game"] != row["game"]
                    || previous["relink_pending"] != row["relink_pending"]
                {
                    // A CLI relink also changes the source of portraits and
                    // installation details without changing profile identity.
                    if row.s("id") == self.profile_id && !self.page.global() {
                        self.info = Value::Null;
                        self.artwork.clear(cx);
                    }
                    continue;
                }
                if previous["session"] != row["session"]
                    || previous["vanilla"] != row["vanilla"]
                    || previous["renderer"] != row["renderer"]
                {
                    self.dirty_profiles.insert(row.s("id").to_owned());
                }
                if previous["badges"].is_array() {
                    row["badges"] = previous["badges"].take();
                }
            }
        }
        self.profiles
            .extend(disconnected(data.items("offline"), old, &missing));
        if !data.items("issues").is_empty() {
            self.fail(format!(
                "{}\n{}",
                tr("errors.catalog"),
                strings(data.items("issues")).collect::<Vec<_>>().join("\n")
            ));
        } else if self.error && self.catalog_error {
            self.error = false;
            self.message.clear();
        }
        self.catalog_error = !data.items("issues").is_empty();
        self.sidebar.revision = data.n("revision");
        self.sidebar.layout = serde_json::from_value(data["layout"].take()).unwrap_or_default();
        self.rebuild_sidebar(false, cx);
        self.restore_profile_anchor(anchor);
        if let Some(monitor) = &mut self.monitor {
            monitor.configure(
                std::path::Path::new(data.s("home")),
                &self.profiles,
                &missing,
            );
        }
        self.subscribe(cx);
        if self.profile().is_null() {
            // Creation and move commands may return a root instead of an ID.
            let next = self
                .profiles
                .iter()
                .find(|p| p.s("root") == self.profile_id)
                .map(|p| p.s("id").to_owned());
            if let Some(id) = next {
                self.profile_id = id;
            } else if !self.profile_id.is_empty() && (had_profile || missing.is_empty()) {
                self.profile_id.clear();
                if !self.page.global() {
                    self.page = Page::Overview;
                    self.reset_content(cx);
                }
            }
        }
        if had_profile && before != identity(self.profile()) {
            self.artwork.clear(cx);
        }
        if first && !self.profile().is_null() {
            self.reveal_profile();
        }
        #[cfg(feature = "visual-tests")]
        if self.preview && first && exercise::library_reads() {
            assert!(!self.profile().is_null(), "Choose an existing profile ID");
            exercise::metric("catalog");
        }
    }

    pub fn refresh(&mut self, library: bool, cx: &mut Context<Self>) {
        self.read_changed(library, true, cx);
    }

    pub fn cancel_read(&mut self) {
        self.reading = None;
        // A command can end at a confirmation dialog without refreshing the
        // page. Retire its pending reads but leave a live token for artwork.
        replace(&mut self.request);
    }

    pub fn read_changed(&mut self, library: bool, page_changed: bool, cx: &mut Context<Self>) {
        self.read_attempt(library, page_changed, 0, cx);
    }

    fn read_attempt(
        &mut self,
        library: bool,
        page_changed: bool,
        attempt: usize,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "visual-tests")]
        if self.preview && !exercise::library_reads() {
            return;
        }
        let request = replace(&mut self.request);
        self.inventory_request.cancel();
        self.refresh_pending = false;
        if library {
            self.reading = Some(tr("job.catalog"));
            // Another Manager can answer the same offer while this window is inactive.
            let check_service = self.page != Page::App
                && (self.network_service.is_null() || model::offer_service(&self.network_service));
            let cancel = request.clone();
            let task = cx.background_executor().spawn(async move {
                let catalog =
                    execute_observed(args(&["profile", "list", "--quick"]), |_| {}, &cancel);
                let service = check_service.then(|| {
                    execute_observed(args(&["network-service", "status"]), |_| {}, &cancel)
                        .unwrap_or_else(|e| json!({"error":e.to_string()}))
                });
                (catalog, service)
            });
            cx.spawn(async move |this, cx| {
                let (result, service) = task.await;
                let _ = this.update(cx, |s, cx| {
                    if request.is_cancelled() {
                        return;
                    }
                    if let Some(service) = service {
                        s.network_service = service;
                    }
                    s.reading = None;
                    match result {
                        Ok(data) => {
                            if cx.has_active_drag() || !matches!(s.overlay, Overlay::None) {
                                s.defer_catalog(cx);
                                return;
                            }
                            let selected = s.profile().clone();
                            s.apply_catalog(data, cx);
                            if page_changed || selected != *s.profile() || s.refresh_pending {
                                s.refresh(false, cx);
                            } else {
                                s.enrich(cx);
                            }
                        }
                        Err(e) => s.fail(e),
                    }
                    cx.notify()
                });
            })
            .detach();
            return;
        }
        if !self.page.global() && (self.root().is_empty() || self.profile().b("relink_pending")) {
            self.reading = None;
            self.enrich(cx);
            return;
        }
        let page = self.page;
        let root = self.root().to_owned();
        let profile_id = self.profile_id.clone();
        let cancel = request.clone();
        self.reading = Some(message("job.loading", json!({"page":page.title()})));
        let locale = self
            .pending_locale
            .as_ref()
            .map_or_else(i18n::locale, |messages| messages.locale().to_owned());
        let command = page.command(&root, &locale);
        let (tx, rx) = async_channel::bounded(1);
        let task = cx.background_executor().spawn(async move {
            let run = |command| {
                execute_observed(
                    command,
                    |label| {
                        let _ = tx.force_send(label);
                    },
                    &cancel,
                )
            };
            let mut data = run(command);
            if page == Page::Mods
                && let Ok(data) = &mut data
            {
                model::module_rows(data);
            }
            if page == Page::Profile
                && let Ok(profile) = &mut data
                && profile.s("id") == profile_id
            {
                // Status is read-only. An unavailable firewall must not hide
                // the rest of the profile settings or trigger a setup prompt.
                profile["network_status"] = run(scoped(&["network", "status"], &root))
                    .unwrap_or_else(|e| json!({"error": e.to_string()}));
            }
            let info = (page == Page::App).then(|| run(args(&["game", "info"])));
            let service = (page == Page::App).then(|| run(args(&["network-service", "status"])));
            (data, info, service)
        });
        cx.spawn(async move |this, cx| {
            while let Ok(label) = rx.recv().await {
                if request.is_cancelled() {
                    break;
                }
                let _ = this.update(cx, |s, cx| {
                    s.reading = Some(i18n::progress(label));
                    cx.notify()
                });
            }
            let (data, info, service) = task.await;
            let _ = this.update(cx, |s, cx| {
                if request.is_cancelled() {
                    return;
                }
                s.reading = None;
                if let Some(service) = service {
                    s.network_service = service.unwrap_or_else(|e| json!({"error":e.to_string()}));
                }
                if let Some(info) = info {
                    s.info = info.unwrap_or_else(|e| serde_json::json!({"error":e.to_string()}));
                }
                if matches!(page, Page::Overview | Page::Saves)
                    && !s.refresh_pending
                    && let Some(&ms) = [150, 400, 1_000, 2_000].get(attempt)
                    && match &data {
                        Ok(next) => unstable_saves(&s.content, next, s.profile().running()),
                        Err(e) => {
                            e.kind() == io::ErrorKind::WouldBlock
                                || matches!(e.raw_os_error(), Some(32 | 33))
                                || (s.profile().running() && e.kind() == io::ErrorKind::NotFound)
                        }
                    }
                {
                    // A newer notification, navigation or command cancels this retry.
                    // Never sleep with the shared read permit or keep a writer waiting.
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(ms))
                            .await;
                        let _ = this.update(cx, |s, cx| {
                            if !request.is_cancelled() && s.page == page {
                                if cx.has_active_drag() || !matches!(s.overlay, Overlay::None) {
                                    s.defer_catalog(cx);
                                } else {
                                    s.read_attempt(false, true, attempt + 1, cx);
                                }
                            }
                        });
                    })
                    .detach();
                    cx.notify();
                    return;
                }
                match data {
                    Ok(_) if cx.has_active_drag() || !matches!(s.overlay, Overlay::None) => {
                        s.defer_catalog(cx);
                        return;
                    }
                    Ok(data)
                        if data.items("saves").iter().any(|r| r.b("pending"))
                            && !s.content.is_null() => {}
                    Ok(data) => s.apply_page(data, cx),
                    Err(e) => s.fail(e),
                }
                if s.refresh_pending && matches!(s.overlay, Overlay::None) {
                    s.refresh(true, cx);
                } else {
                    s.enrich(cx);
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }

    fn defer_catalog(&mut self, cx: &mut Context<Self>) {
        self.refresh_pending = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                if this
                    .update(cx, |s, cx| {
                        if s.refresh_pending
                            && !cx.has_active_drag()
                            && matches!(s.overlay, Overlay::None)
                            && s.busy.is_none()
                            && s.reading.is_none()
                        {
                            s.refresh(true, cx);
                        }
                        s.refresh_pending
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn apply_page(&mut self, data: Value, cx: &mut Context<Self>) {
        self.activate_locale(cx);
        if self.page == Page::Profile {
            self.info = data.clone()
        }
        if self.page == Page::Tools && data.b("installed") {
            self.check_update(args(&["tools", "update"]), true, cx);
        }
        if self.content == data && self.page != Page::Logs {
            return;
        }
        let old = self.selected().clone();
        let scroll = self.items_scroll.0.borrow();
        let anchor = scroll.last_item_size.and_then(|size| {
            let y = scroll.base_handle.offset().y;
            let height = size.item.height;
            if scroll.deferred_scroll_to_item.is_some() || height <= px(0.) || y >= px(0.) {
                return None;
            }
            let index = (-y / height).floor() as usize;
            let id = self.library_positions(cx).get(index)?.clone();
            Some((id, index, height))
        });
        drop(scroll);
        self.content = data;
        let rows = self.content.items(self.page.list_key());
        self.marked.retain(|key| {
            rows.iter()
                .any(|r| key == r.s(self.page.key()) && !r.b("duplicate"))
        });
        if self.page == Page::Overview {
            self.selection = rows
                .first()
                .filter(|r| !r.s("date").is_empty())
                .map(|r| r.s("slot").to_owned())
                .unwrap_or_default();
        } else if self.selected().is_null() {
            self.selection = self.visible(cx).first().map_or_else(String::new, |&i| {
                self.rows()[i].s(self.page.key()).to_owned()
            });
        }
        if let Some((id, index, height)) = anchor
            && let Some(next) = self.library_positions(cx).iter().position(|k| *k == id)
        {
            let scroll = self.items_scroll.0.borrow();
            let mut offset = scroll.base_handle.offset();
            offset.y += height * (index as f32 - next as f32);
            scroll.base_handle.set_offset(offset);
        }
        if old != *self.selected() || self.page == Page::Logs {
            self.load_detail(cx);
        }
    }

    // One low-priority inventory read at a time. Yield between profiles so
    // commands can always preempt the remaining work without taking a lease.
    pub fn enrich(&mut self, cx: &mut Context<Self>) {
        let request = replace(&mut self.inventory_request);
        let mut items = self
            .profiles
            .iter()
            .filter(|p| {
                !p.b("offline")
                    && !p.b("relink_pending")
                    && (!p["badges"].is_array()
                        || self.dirty_profiles.contains(p.s("id"))
                        || (self.page == Page::Overview
                            && p.s("id") == self.profile_id
                            && self.info.is_null()))
            })
            .map(|p| (p.s("id").to_owned(), p.s("root").to_owned()))
            .collect::<Vec<_>>();
        items.sort_by_key(|(id, _)| *id != self.profile_id);
        cx.spawn(async move |this, cx| {
            for (id, root) in items {
                if request.is_cancelled() {
                    break;
                }
                let cancel = request.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        execute_observed(args(&["profile", "summary", &root]), |_| {}, &cancel)
                    })
                    .await;
                if request.is_cancelled() {
                    break;
                }
                if this
                    .update(cx, |s, cx| {
                        let selected = s.page == Page::Overview && id == s.profile_id;
                        match result {
                            Ok(data) if data.s("id") == id => {
                                if let Some(p) = s.profiles.iter_mut().find(|p| p.s("id") == id) {
                                    p["badges"] = data["badges"].clone();
                                    s.dirty_profiles.remove(&id);
                                }
                                if selected {
                                    s.info = data;
                                }
                                if !s.search.read(cx).text.is_empty() {
                                    let anchor = s.profile_anchor();
                                    s.rebuild_sidebar(false, cx);
                                    s.restore_profile_anchor(anchor);
                                }
                            }
                            Err(e) if selected => {
                                if s.info.is_null() {
                                    s.info = serde_json::json!({"error":e.to_string()});
                                }
                                s.fail(e)
                            }
                            _ => {}
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
    pub fn clear_detail(&mut self, cx: &mut Context<Self>) {
        // GPUI caches every image by path. A library can contain thousands of
        // unrelated previews, but only the selected one belongs to this view.
        for key in ["path", "image"] {
            let path = self.detail.s(key);
            if !path.is_empty() {
                ImageSource::from(PathBuf::from(path)).remove_asset(cx);
            }
        }
        self.detail = Value::Null;
    }

    pub fn load_detail(&mut self, cx: &mut Context<Self>) {
        let request = replace(&mut self.detail_request);
        self.clear_detail(cx);
        #[cfg(feature = "visual-tests")]
        if self.preview && !exercise::library_reads() {
            return;
        }
        if self.selection.is_empty() {
            return;
        }
        let command = match self.page {
            Page::Logs => scoped(&["incidents", "read", &self.selection], self.root()),
            Page::Mods
                if self.selected().b("package")
                    && self.selected().b("managed")
                    && !self.selected().s("repository").is_empty() =>
            {
                self.check_update(self.package_update(), true, cx);
                return;
            }
            _ => return,
        };
        let cancel = request.clone();
        let task = cx
            .background_executor()
            .spawn(async move { execute_observed(command, |_| {}, &cancel) });
        cx.spawn(async move |this, cx| {
            let data = task.await;
            let _ = this.update(cx, |s, cx| {
                if request.is_cancelled() {
                    return;
                }
                s.detail = data.unwrap_or_else(|e| serde_json::json!({"error":e.to_string()}));
                cx.notify()
            });
        })
        .detach();
    }

    pub fn check_update(&mut self, key: Vec<String>, daily: bool, cx: &mut Context<Self>) {
        #[cfg(feature = "visual-tests")]
        if self.preview {
            return;
        }
        if daily && self.checks.contains_key(&key) {
            return;
        }
        self.checks.insert(key.clone(), Value::Null);
        let mut command = key.clone();
        command.push("--check".into());
        if daily {
            command.push("--daily".into())
        }
        let task = cx
            .background_executor()
            .spawn(async move { gatekit_manager::execute(command) });
        cx.spawn(async move |this, cx| {
            let data = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.checks.get(&key).is_some_and(Value::is_null) {
                    s.checks.insert(
                        key,
                        data.unwrap_or_else(|e| serde_json::json!({"reason":e.to_string()})),
                    );
                    cx.notify()
                }
            });
        })
        .detach();
    }

    fn submit_capture(
        &mut self,
        command: Vec<String>,
        kind: capture::Kind,
        cx: &mut Context<Self>,
    ) -> io::Result<()> {
        let target = capture::Target::selected(self.profile(), &command)?;
        let id = self.captures.begin(target.clone(), kind)?;
        let (tx, rx) = async_channel::bounded(1);
        // A long recording must not occupy the UI executor or the catalog
        // read queue. The service arbitrates still and recording capacity.
        if let Err(e) = std::thread::Builder::new()
            .name("desktop-capture".into())
            .spawn(move || {
                let result = execute_checked(
                    command,
                    |_| {},
                    &Cancellation::default(),
                    Some((&target.root, &target.profile)),
                );
                let _ = tx.try_send(result);
            })
        {
            self.captures.finish(id, Err(e));
            return Ok(());
        }
        cx.spawn(async move |this, cx| {
            let result = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err(io::Error::other("Capture task disconnected")));
            let _ = this.update(cx, |s, cx| {
                s.captures.finish(id, result);
                cx.notify()
            });
        })
        .detach();
        Ok(())
    }

    pub fn submit(&mut self, commands: Vec<Vec<String>>, cx: &mut Context<Self>) {
        let Some(first) = commands.first().cloned() else {
            return;
        };
        #[cfg(feature = "visual-tests")]
        if self.preview {
            if exercise::drag::requested() {
                for command in &commands {
                    gatekit_manager::validate(command.clone()).unwrap();
                }
                self.message = serde_json::to_string(&first).unwrap();
                cx.notify();
            } else {
                self.fail(tr("errors.preview"));
            }
            return;
        }
        if let Some(kind) = capture::Kind::from_command(&first) {
            if let Err(e) = self.submit_capture(first, kind, cx) {
                self.fail(e);
            }
            cx.notify();
            return;
        }
        let cancel = Arc::<Cancellation>::default();
        let network = first[0] == "network";
        if network
            && (self.page != Page::Profile
                || self.unavailable()
                || self.info.running()
                || self.info.s("id") != self.profile_id
                || first.last().map(String::as_str) != Some(self.root()))
        {
            self.fail(tr("network.changed"));
            self.refresh(true, cx);
            return;
        }
        self.inventory_request.cancel();
        self.dirty_profiles.insert(self.profile_id.clone());
        self.busy = Some(Job {
            label: tr(if network || first[0] == "network-service" {
                "network.changing"
            } else {
                "job.progress"
            }),
            cancel: cancel.clone(),
            transition: match first[0].as_str() {
                "run" => Some("state.starting"),
                "stop" => Some("state.stopping"),
                _ => None,
            },
        });
        let layout = first.starts_with(&args(&["profile", "layout"]));
        if layout && self.reading.is_some() {
            self.refresh_pending = true;
        }
        self.cancel_read();
        if !layout {
            self.detail_request.cancel();
        }
        let (tx, rx) = async_channel::bounded(1);
        let expected_root = self.root().to_owned();
        let expected_id = self.profile_id.clone();
        let portraits = self.artwork.retire(cx);
        let executor = cx.background_executor().clone();
        let work = cx.background_executor().spawn(async move {
            let index = portraits.release();
            executor.spawn(async move { drop(index) }).detach();
            let mut last = Value::Null;
            for (n, command) in commands.into_iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err((n, None));
                }
                last = execute_checked(
                    command,
                    |label| {
                        let _ = tx.force_send(label);
                    },
                    &cancel,
                    Some((&expected_root, &expected_id)),
                )
                .map_err(|e| (n, Some(e)))?;
            }
            Ok(last)
        });
        cx.spawn(async move |this, cx| {
            while let Ok(label) = rx.recv().await {
                let _ = this.update(cx, |s, cx| {
                    if let Some(job) = &mut s.busy {
                        job.label = i18n::progress(label)
                    }
                    cx.notify()
                });
            }
            let result = work.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = None;
                match result {
                    Ok(data) => s.finish(first, data, cx),
                    Err((count, error)) => {
                        if first[0] == "network-service" {
                            // Installation may have recorded the offer before UAC was cancelled.
                            s.network_service = Value::Null;
                        }
                        s.fail(match (count, error) {
                            (0, None) => tr("job.cancelled"),
                            (0, Some(error)) => i18n::diagnostic(&error.to_string()),
                            (_, None) => message("job.cancel_after", json!({"count":count})),
                            (_, Some(error)) => message(
                                "job.completed",
                                json!({
                                    "count":count, "error":i18n::diagnostic(&error.to_string())
                                }),
                            ),
                        });
                        s.refresh(true, cx);
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }
    fn finish(&mut self, command: Vec<String>, data: Value, cx: &mut Context<Self>) {
        let parts: Vec<_> = command.iter().map(String::as_str).collect();
        self.message = tr("job.done");
        match parts.as_slice() {
            ["network", action, ..] => {
                use model::Network;
                // Keep the receipt visible even if the following catalog
                // refresh is interrupted or the user cancels that read.
                if self.page == Page::Profile && self.info.s("id") == self.profile_id {
                    self.info["network_status"] = data.clone();
                    self.content["network_status"] = data.clone();
                }
                if data.b("pending_launch") {
                    self.message = tr("network.pending");
                } else if Network::status(&data).is_some_and(|state| state.acknowledged(action)) {
                    self.message = tr(if data.b("restart_required") {
                        "network.restart"
                    } else {
                        "network.verified"
                    });
                } else {
                    self.fail(tr("network.incomplete"));
                }
            }
            ["network-service", action] => {
                self.network_service = data.clone();
                if !model::service_acknowledged(&data, action) {
                    self.fail(tr("network.service_error"));
                } else if *action == "decline" {
                    self.message = tr("network.declined");
                } else {
                    self.message = tr(model::service_label(&data));
                }
            }
            ["packages", ..] if data.b("preview") => {
                if self.profile_id == data.s("profile_id") {
                    self.overlay =
                        Overlay::Info("compat.title", crate::model::compatibility::preview(&data));
                }
                self.message.clear();
                return;
            }
            ["conflicts", ..] => {
                if self.profile_id == data.s("profile_id") {
                    self.overlay = Overlay::Conflicts(data);
                }
                self.message.clear();
                return;
            }
            ["profile", "command", ..] => {
                cx.write_to_clipboard(ClipboardItem::new_string(data.s("command").to_owned()));
                self.message = tr("job.copy");
            }
            ["profile", "create" | "attach" | "clone" | "move", ..] => {
                self.profile_id = if data.s("id").is_empty() {
                    data.s("root")
                } else {
                    data.s("id")
                }
                .into();
                self.page = Page::Overview;
                self.search.update(cx, |f, cx| f.set(String::new(), cx));
                self.reset_content(cx);
            }
            ["profile", "layout", ..] => {
                self.message.clear();
                self.sidebar.revision = data.n("revision");
                self.sidebar.layout =
                    serde_json::from_value(data["layout"].clone()).unwrap_or_default();
                let membership = data
                    .items("profiles")
                    .iter()
                    .map(|p| (p.s("id"), p.s("group")))
                    .collect::<HashMap<_, _>>();
                for profile in &mut self.profiles {
                    if let Some(&name) = membership.get(profile.s("id")) {
                        profile["group"] = Value::from(name);
                    }
                }
                if let Some(&name) = membership.get(self.info.s("id")) {
                    self.info["group"] = Value::from(name);
                }
                if self.page == Page::Profile
                    && let Some(&name) = membership.get(self.content.s("id"))
                {
                    self.content["group"] = Value::from(name);
                }
                self.rebuild_sidebar(false, cx);
                if self.refresh_pending || self.content.is_null() {
                    self.refresh(self.refresh_pending, cx);
                }
                return;
            }
            ["profile", "rename" | "icon", ..] => {
                if !self.profile().s("icon").is_empty() {
                    ImageSource::from(PathBuf::from(self.profile().s("icon"))).remove_asset(cx);
                }
            }
            ["saves", "restore", ..] => {
                let text = inspection::restore_summary(&data);
                if data.b("applied") {
                    self.overlay = Overlay::Info("inspect.restored", text);
                    self.refresh_pending = true;
                } else if !parts.contains(&"--apply")
                    && !data.s("sha256").is_empty()
                    && self.selection == data.s("slot")
                {
                    let mut yes = command;
                    yes.extend(args(&["--apply", "--revision", data.s("sha256")]));
                    self.overlay = Overlay::Confirm("inspect.review", text, vec![yes]);
                } else {
                    self.overlay = Overlay::Info("inspect.review", text);
                }
                self.message.clear();
                return;
            }
            ["saves", "delete", ..] if !data.s("token").is_empty() => {
                let text = format!(
                    "{} · {}\n\n{}",
                    message("job.remove", json!({"count":data.items("slots").len()})),
                    bytes(data.n("bytes")),
                    strings(data.items("slots")).collect::<Vec<_>>().join("\n")
                );
                let mut yes = command;
                yes.extend(args(&["--confirm", data.s("token")]));
                self.overlay = Overlay::Confirm("confirm.slots", text, vec![yes]);
                self.message.clear();
                return;
            }
            ["tools", "verify", ..] => {
                self.message = if !data.b("installed") {
                    tr("job.empty")
                } else if data.b("verified") {
                    tr("job.verified")
                } else {
                    message("job.repair", json!({"count":data.items("missing").len()}))
                };
                if self.page == Page::Tools {
                    self.content = data;
                }
                return;
            }
            ["settings" | "tools" | "packages" | "update", ..] => {
                self.checks.clear();
                if parts[0] == "update" {
                    self.message = tr("job.update")
                }
            }
            ["run", ..] => self.message = tr("state.running_game"),
            ["stop", ..] => self.message = tr("state.closing"),
            ["profile", "shortcut", ..] => self.message = tr("job.shortcut"),
            ["profile", "relink", ..] => self.message = tr("relink.done"),
            _ => {}
        }
        if !data.s("warning").is_empty() {
            self.message = i18n::diagnostic(data.s("warning"))
        }
        self.marked.clear();
        self.refresh(true, cx);
    }

    // Watch actual process exit even when the game is hidden and this window
    // stays focused. Session identity and control always go through the manager.
    fn subscribe(&mut self, cx: &mut Context<Self>) {
        for pid in self
            .profiles
            .iter()
            .flat_map(|p| ["pid", "launcher_pid"].map(|k| p["session"].n(k) as u32))
        {
            if pid == 0 || !self.waiting.insert(pid) {
                continue;
            }
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                use windows_sys::Win32::{
                    Foundation::{CloseHandle, WAIT_OBJECT_0},
                    System::Threading::*,
                };
                unsafe {
                    let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
                    if !process.is_null() {
                        let done = WaitForSingleObject(process, INFINITE) == WAIT_OBJECT_0;
                        CloseHandle(process);
                        if done {
                            let _ = tx.try_send(());
                        }
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                let exited = rx.recv().await.is_ok();
                let _ = this.update(cx, |s, cx| {
                    s.waiting.remove(&pid);
                    if exited {
                        s.refresh_if_idle(cx)
                    }
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HashMap, Value, disconnected, unstable_saves};
    #[cfg(feature = "visual-tests")]
    use crate::{Action, Desktop, Form, Menu, Overlay, Page, PathKind, args, i18n, tr};
    #[cfg(feature = "visual-tests")]
    use gpui::{Render, TestAppContext};
    use serde_json::json;

    #[cfg(feature = "visual-tests")]
    #[gpui::test]
    fn dismissing_delete_confirmation_allows_new_artwork(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| Desktop::build_view(window, cx, None));
        cx.update(|window, cx| {
            view.update(cx, |s, cx| {
                s.page = Page::Saves;
                let pending = s.request.clone();
                s.cancel_read();
                s.finish(
                    args(&["saves", "delete", "Slot"]),
                    json!({"token":"preview","slots":["Slot"]}),
                    cx,
                );
                assert!(matches!(s.overlay, Overlay::Confirm(..)));
                s.act(Action::Close, window, cx);
                assert!(pending.is_cancelled());
                assert!(!s.request.is_cancelled() && s.reading.is_none());
                s.selection = "Other".into();
                s.content = json!({"saves":[{"slot":"Other","version_key":"fresh"}]});
                assert!(s.selected_artwork(cx).is_none());
                assert!(s.artwork.portrait_pending());
                // Cancel both fixture reads before the test executor runs.
                s.cancel_read();
                s.artwork.saves_changed(cx);
                s.content = Value::Null;
            })
        });
    }

    #[cfg(feature = "visual-tests")]
    #[gpui::test]
    fn relink_dialog_uses_the_stopped_profile(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut s = Desktop::build_view(window, cx, None);
            s.preview = true;
            s.profile_id = "a".into();
            s.page = Page::Profile;
            s
        });
        let root = "D:/Профили/One Ω";
        let game = "E:/Игры/Baldur's Gate 3";
        for (locale, title) in [("en", "Change game folder"), ("ru", "Сменить папку игры")]
        {
            cx.update(|window, cx| {
                view.update(cx, |s, cx| {
                    i18n::load(locale, false).unwrap();
                    for pending in [false, true] {
                        s.apply_catalog(
                            json!({"profiles":[{"id":"a","name":"One","root":root,
                                "game":"X:/Missing","relink_pending":pending}]}),
                            cx,
                        );
                        s.info = json!({"installation":{"error":"Missing game"}});
                        let _ = s.render(window, cx);
                        let (_, action) = s
                            .menu_items(Menu::Profile)
                            .into_iter()
                            .find(|(name, _)| name == title)
                            .unwrap();
                        s.act(action, window, cx);
                        let _ = s.render(window, cx);
                        let Overlay::Form(d) = &s.overlay else {
                            panic!()
                        };
                        assert!(matches!(d.form, Form::Relink));
                        assert!(matches!(d.inputs[0].kind, PathKind::Directory));
                        assert!(d.commands(s, cx).is_err());
                        d.inputs[0].field.update(cx, |f, cx| f.set(game.into(), cx));
                        let cmd = d.commands(s, cx).unwrap();
                        assert_eq!(cmd, [args(&["profile", "relink", root, "--game", game])]);
                        gatekit_manager::validate(cmd[0].clone()).unwrap();
                        s.profiles[0]["session"] = json!({"state":"busy"});
                        s.act(Action::Submit, window, cx);
                        assert!(s.error && s.message == tr("relink.stopped"));
                        s.act(Action::Close, window, cx);
                        assert!(
                            !s.menu_items(Menu::Profile)
                                .iter()
                                .any(|(name, _)| name == title)
                        );
                    }
                    s.apply_catalog(
                        json!({"profiles":[], "offline":[{"id":"a","root":root,
                        "name":"One","offline":true}]}),
                        cx,
                    );
                    assert!(!s.can_relink());
                });
            });
        }
    }

    #[core::prelude::v1::test]
    fn offline_selection_survives_restart_without_live_state_or_icon_reads() {
        let rows = [json!({"offline":true,"root":"D:/One","id":"a","name":"One"})];
        let missing = ["D:/One".into()];
        assert_eq!(disconnected(&rows, HashMap::new(), &missing), rows);
        let last = json!({"root":"D:/One","id":"a","name":"Campaign","group":"Testing",
            "custom_icon":true,"icon":"avatar.png","session":{"pid":42},"badges":["Active"]});
        let offline = disconnected(&rows, HashMap::from([("a".into(), last)]), &missing);
        assert_eq!(
            offline,
            [json!({"offline":true,"root":"D:/One","id":"a",
            "name":"Campaign","group":"Testing"})]
        );
        let other = json!({"root":"D:/One","id":"b","name":"Other"});
        assert_eq!(
            disconnected(&rows, HashMap::from([("b".into(), other)]), &missing),
            rows
        );
    }
    #[core::prelude::v1::test]
    fn slot_replacement_does_not_look_like_a_deleted_campaign() {
        let prior = json!({"saves":[{"slot":"HonourMode","date":"a"}]});
        let empty = json!({"saves":[]});
        let locked = json!({"saves":[{"slot":"HonourMode","pending":true}]});
        let corrupt = json!({"saves":[{"slot":"HonourMode","issues":["partial"]}]});
        for next in [&empty, &locked, &corrupt] {
            assert!(unstable_saves(&prior, next, true));
        }
        assert!(!unstable_saves(&prior, &empty, false));
        assert!(!unstable_saves(&prior, &prior, true));
        assert!(unstable_saves(&Value::Null, &locked, false));
    }
}
