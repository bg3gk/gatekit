use super::*;
mod forms;
pub use forms::*;

fn mod_input(path: &str) -> &'static str {
    let path = std::path::Path::new(path);
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("gkm"))
        || path.join("manifest.toml").is_file()
    {
        "packages"
    } else {
        "mods"
    }
}

#[derive(Clone, Copy)]
pub enum Menu {
    Profile,
    Category(usize),
    Sort,
    Folder,
    Item,
    Install,
    Copy,
}
pub enum Overlay {
    None,
    Conflicts(Value),
    Inspection(Arc<inspection::Report>, usize, usize),
    Captures,
    Menu(Menu, Point<Pixels>),
    Form(Dialog),
    Confirm(&'static str, String, Vec<Vec<String>>),
    Info(&'static str, String),
}

#[derive(Clone)]
pub enum Action {
    Inspect(inspection::Request),
    ShowInspection(Arc<inspection::Report>, usize, usize),
    Manager(preferences::Setting),
    Drawer,
    Page(Page),
    Filter(ModFilter),
    ResourcePage(usize),
    Profile(String),
    Jump(String),
    Renderer(bool),
    ChooseRenderer(bool),
    Select(String),
    ToggleOne(String),
    Mark(String),
    Clear,
    Campaign(String),
    Move(String, String, bool),
    RemoveMods,
    ToggleMods(bool),
    Menu(Menu),
    Form(Form),
    Browse(usize, bool),
    Toggle(usize),
    Submit,
    Composition,
    Captures,
    DismissCaptures,
    Run(Vec<String>),
    Batch(Vec<Vec<String>>),
    Check(Vec<String>),
    Confirm(&'static str, String, Vec<Vec<String>>),
    Info(&'static str, String),
    Close,
    Reload,
    Cancel,
}
impl Action {
    pub fn run(parts: &[&str]) -> Self {
        Self::Run(args(parts))
    }
    pub fn confirm(title: &'static str, detail: impl Into<String>, command: Vec<String>) -> Self {
        Self::Confirm(title, detail.into(), vec![command])
    }
}
impl Desktop {
    pub fn conflicts(&self, parts: &[&str]) -> Action {
        let mut command = args(&["conflicts", "--locale", &i18n::locale()]);
        command.extend(scoped(parts, self.root()));
        Action::Run(command)
    }
    pub fn open(&self, target: &str) -> Action {
        Action::run(&["profile", "open", self.root(), target])
    }
    pub fn set(&self, flag: &str, value: &str) -> Action {
        Action::run(&["profile", "set", self.root(), flag, value])
    }
    pub fn command(&self, parts: &[&str]) -> Action {
        Action::Run(scoped(parts, self.root()))
    }
    pub fn reset_content(&mut self, cx: &mut Context<Self>) {
        self.reset_page(false, cx);
    }
    fn reset_page(&mut self, keep_artwork: bool, cx: &mut Context<Self>) {
        self.activate_locale(cx);
        self.clock = Default::default();
        self.detail_request.cancel();
        self.content = Value::Null;
        self.mod_filter = ModFilter::All;
        self.resource_page = 0;
        self.info = Value::Null;
        self.clear_detail(cx);
        self.marked.clear();
        self.selection.clear();
        if !keep_artwork {
            self.artwork.clear(cx);
        }
        self.filter.update(cx, |s, cx| s.set(String::new(), cx));
        self.items_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }
    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        self.selection = id;
        self.resource_page = 0;
        self.load_detail(cx);
        if let Some(ix) = self
            .library_positions(cx)
            .iter()
            .position(|id| *id == self.selection)
        {
            self.items_scroll
                .scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }
    pub fn act(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        use Action::*;
        if let Some(job) = &self.busy {
            if matches!(action, Cancel | Close) {
                job.cancel.cancel();
                cx.notify()
            }
            return;
        }
        self.error = false;
        self.message.clear();
        if !matches!(action, Renderer(_)) {
            self.renderer_menu = None;
        }
        if !matches!(
            action,
            Browse(..) | Toggle(_) | Submit | Renderer(_) | ChooseRenderer(_)
        ) {
            self.overlay = Overlay::None;
            w.focus(&self.focus, cx);
        }
        if matches!(action, Page(_) | Jump(_) | Profile(_)) {
            self.drawer = false;
        }
        match action {
            Inspect(request) => self.inspect(request, cx),
            ShowInspection(report, section, page) => {
                self.overlay = Overlay::Inspection(report, section, page)
            }
            Batch(commands) => self.submit(commands, cx),
            ResourcePage(page) => self.resource_page = page,
            Filter(filter) => {
                if self.page != crate::Page::Mods {
                    self.act(Page(crate::Page::Mods), w, cx);
                }
                self.mod_filter = filter;
                self.marked.clear();
                self.items_scroll.scroll_to_item(0, ScrollStrategy::Top);
                if let Some(&index) = self.visible(cx).first() {
                    self.select(self.rows()[index].s("id").to_owned(), cx);
                }
            }
            Drawer => {
                if self.page.global() {
                    self.act(Action::Page(crate::Page::Overview), w, cx);
                }
                self.drawer = !self.drawer;
            }
            Page(page) => {
                self.page = page;
                self.reset_page(true, cx);
                self.refresh(self.profiles.is_empty(), cx);
            }
            Renderer(value) => {
                w.focus(&self.focus, cx);
                self.renderer_menu = if self.renderer_menu.is_some() {
                    None
                } else {
                    Some(value)
                };
            }
            ChooseRenderer(value) => {
                if let Overlay::Form(dialog) = &mut self.overlay {
                    dialog.flags[1].1 = value;
                } else if !self.unavailable() && value != (renderer(self.profile()) == "Vulkan") {
                    self.act(
                        self.set("--renderer", if value { "vulkan" } else { "dx11" }),
                        w,
                        cx,
                    )
                }
            }
            Jump(id) => {
                let Some(p) = self.profiles.iter().find(|p| p.s("id") == id) else {
                    return;
                };
                if self.page.global() {
                    self.page = crate::Page::Overview;
                }
                let group = p.s("group").to_owned();
                let clear = !self
                    .profiles_visible(cx)
                    .iter()
                    .any(|&i| self.profiles[i].s("id") == id)
                    && !self.search.read(cx).text.trim().is_empty();
                if clear {
                    self.sidebar.jump = true;
                    self.search
                        .update(cx, |field, cx| field.set(String::new(), cx));
                }
                let same_profile = self.profile_id == id;
                self.profile_id = id;
                self.reset_page(same_profile, cx);
                if self.sidebar.layout.collapsed.contains(&group) {
                    self.sidebar.jump = true;
                    self.submit(vec![self.layout_command(&["expand", &group])], cx);
                } else {
                    self.refresh(false, cx);
                    self.reveal_profile();
                }
            }
            Profile(id) => {
                if self.page.global() {
                    self.page = crate::Page::Overview
                }
                let same_profile = self.profile_id == id;
                self.profile_id = id;
                self.reset_page(same_profile, cx);
                self.refresh(false, cx);
                self.reveal_profile();
            }
            Select(id) | ToggleOne(id)
                if w.modifiers().control
                    && matches!(self.page, crate::Page::Mods)
                    && !self.unavailable() =>
            {
                self.act(Mark(id), w, cx)
            }
            Select(id) => self.select(id, cx),
            ToggleOne(id) => {
                if self.marked.is_empty() && !self.unavailable() && self.reading.is_none() {
                    self.select(id, cx);
                    if !self.selected().is_null() {
                        self.act(ToggleMods(!self.selected().b("enabled")), w, cx)
                    }
                }
            }
            Mark(id) => {
                if self.page == crate::Page::Mods
                    && self
                        .rows()
                        .iter()
                        .any(|r| r.s("id") == id && r.b("duplicate"))
                {
                    self.select(id, cx);
                    cx.notify();
                    return;
                }
                if !self.marked.remove(&id) {
                    self.marked.insert(id.clone());
                }
                self.select(id, cx)
            }
            Clear => self.marked.clear(),
            Campaign(id) => self.toggle_campaign(&id, cx),
            Manager(setting) => self.setting(setting, w, cx),
            Move(from, to, after) => self.move_mod(from, to, after, cx),
            Menu(menu) => self.overlay = Overlay::Menu(menu, w.mouse_position()),
            Form(form) => {
                let dialog = Dialog::new(form, self, cx);
                if let Some(input) = dialog.inputs.first() {
                    w.focus(&input.field.read(cx).focus.clone(), cx)
                }
                self.overlay = Overlay::Form(dialog);
            }
            Browse(index, folder) => {
                let Overlay::Form(form) = &self.overlay else {
                    return;
                };
                let input = form.inputs[index].field.clone();
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: !folder,
                    directories: folder,
                    multiple: false,
                    prompt: Some(tr("action.select").into()),
                });
                cx.spawn(async move |this, cx| {
                    let result = picker.await;
                    let _ = this.update(cx, |s, cx| {
                        match result {
                            Ok(Ok(Some(paths))) if !paths.is_empty() => {
                                input.update(cx, |f, cx| {
                                    f.set(paths[0].to_string_lossy().into_owned(), cx)
                                });
                            }
                            Ok(Err(e)) => s.fail(e),
                            _ => {}
                        }
                        cx.notify()
                    });
                })
                .detach();
            }
            Toggle(i) => {
                if let Overlay::Form(form) = &mut self.overlay {
                    form.flags[i].1 ^= true;
                }
            }
            Submit => {
                let commands = match &self.overlay {
                    Overlay::Confirm(_, _, commands) => commands.clone(),
                    Overlay::Form(dialog) => match dialog.commands(self, cx) {
                        Ok(commands) => commands,
                        Err(e) => {
                            self.fail(e);
                            cx.notify();
                            return;
                        }
                    },
                    _ => return,
                };
                self.overlay = Overlay::None;
                w.focus(&self.focus, cx);
                self.submit(commands, cx);
            }
            Run(command) => self.submit(vec![command], cx),
            ToggleMods(enable) => self.act(self.toggle_mods(enable), w, cx),
            RemoveMods => self.act(self.remove_mods(), w, cx),
            Composition => self.overlay = Overlay::Info("profile.composition", self.composition()),
            Captures => self.overlay = Overlay::Captures,
            DismissCaptures => self.captures.dismiss(&self.profile_id),
            Check(key) => self.check_update(key, false, cx),
            Confirm(title, text, yes) => self.overlay = Overlay::Confirm(title, text, yes),
            Info(title, text) => self.overlay = Overlay::Info(title, text),
            Reload => {
                self.artwork.clear(cx);
                self.reload_preferences(cx);
                self.dirty_profiles
                    .extend(self.profiles.iter().map(|p| p.s("id").to_owned()));
                self.refresh(true, cx)
            }
            Cancel => {
                self.reading = None;
                self.request.cancel();
                self.message = tr("errors.read");
            }
            Close => {}
        }
        if self.refresh_pending && self.busy.is_none() && matches!(self.overlay, Overlay::None) {
            self.refresh(true, cx)
        }
        cx.notify()
    }

    pub fn drop_files(&mut self, paths: &ExternalPaths, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || paths.paths().is_empty() {
            return;
        }
        if let Overlay::Form(form) = &self.overlay {
            let field = form
                .inputs
                .iter()
                .find(|input| input.field.read(cx).focus.is_focused(w))
                .or_else(|| form.inputs.first());
            if let Some(input) = field {
                input.field.update(cx, |f, cx| {
                    f.set(paths.paths()[0].to_string_lossy().into_owned(), cx)
                });
            }
            return;
        }
        if !matches!(self.overlay, Overlay::None) {
            return;
        }
        let mut commands = Vec::new();
        let mut paths_text = Vec::new();
        for path in paths.paths() {
            let Some(path) = path.to_str() else {
                self.fail(tr("errors.path"));
                cx.notify();
                return;
            };
            let command = match self.page {
                Page::Tools => args(&[
                    "tools",
                    if self.content.b("installed") {
                        "update"
                    } else {
                        "install"
                    },
                    "--from",
                    path,
                ]),
                Page::App => args(&["update", "--from", path]),
                Page::Saves if !self.unavailable() => {
                    scoped(&["saves", "import", path], self.root())
                }
                Page::Mods if !self.unavailable() => {
                    scoped(&[mod_input(path), "install", path], self.root())
                }
                Page::Profile | Page::Overview if !self.unavailable() => {
                    args(&["profile", "icon", self.root(), "--from", path])
                }
                _ => {
                    self.fail(tr("errors.import"));
                    cx.notify();
                    return;
                }
            };
            commands.push(command);
            paths_text.push(path)
        }
        if commands.len() > 1 && !matches!(self.page, Page::Mods | Page::Saves) {
            self.fail(tr("errors.one"));
            cx.notify();
            return;
        }
        let title = match self.page {
            Page::Saves => "confirm.saves",
            Page::App => "confirm.manager",
            Page::Tools => "confirm.tools",
            Page::Overview | Page::Profile => "confirm.icon",
            _ => "confirm.mods",
        };
        self.act(
            Action::Confirm(title, paths_text.join("\n"), commands),
            w,
            cx,
        )
    }

    pub fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let ctrl = k.modifiers.control;
        if let Some(choice) = self.renderer_menu {
            match k.key.as_str() {
                "down" | "up" => self.renderer_menu = Some(!choice),
                "enter" | "space" => self.act(Action::ChooseRenderer(choice), w, cx),
                "escape" | "tab" => self.renderer_menu = None,
                _ => return,
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let overlay = !matches!(self.overlay, Overlay::None);
        match k.key.as_str() {
            "escape" if cx.stop_active_drag(w) => {}
            "escape" if !overlay && self.drawer => self.act(Action::Drawer, w, cx),
            "escape" => self.act(Action::Close, w, cx),
            "tab" if overlay => {
                let reverse = k.modifiers.shift;
                let advance = |w: &mut Window, cx: &mut Context<Self>| {
                    if reverse {
                        w.focus_prev(cx)
                    } else {
                        w.focus_next(cx)
                    }
                };
                if self.dialog_focus.contains_focused(w, cx) {
                    advance(w, cx)
                }
                if !self.dialog_focus.contains_focused(w, cx) {
                    w.focus(
                        if reverse {
                            &self.dialog_end
                        } else {
                            &self.dialog_focus
                        },
                        cx,
                    );
                    advance(w, cx);
                }
            }
            "tab" if k.modifiers.shift => w.focus_prev(cx),
            "tab" => w.focus_next(cx),
            "enter" if matches!(self.overlay, Overlay::Form(_)) => self.act(Action::Submit, w, cx),
            _ if overlay || self.busy.is_some() => return,
            "up" | "down"
                if k.modifiers.alt
                    && !ctrl
                    && !self.unavailable()
                    && matches!(self.page, Page::Mods) =>
            {
                if let Some(action) = self.adjacent_mod(k.key == "down", cx) {
                    self.act(action, w, cx);
                }
            }
            "up" | "down" if k.modifiers.alt && ctrl && !self.page.global() => {
                self.move_neighbor(&self.profile_id.clone(), k.key == "down", cx)
            }
            "f5" => self.act(Action::Reload, w, cx),
            "enter" if self.page == Page::App && self.accent_field.read(cx).focus.is_focused(w) => {
                self.act(Action::Manager(preferences::Setting::HexColor), w, cx)
            }
            "n" if ctrl => self.act(Action::Form(Form::Create), w, cx),
            "f" if ctrl => {
                if self.page.global() {
                    self.act(Action::Page(Page::Overview), w, cx)
                }
                self.drawer = Self::compact(w);
                cx.notify();
                w.focus(&self.search.read(cx).focus.clone(), cx)
            }
            "l" if ctrl && !self.page.list_key().is_empty() && self.page != Page::Overview => {
                w.focus(&self.filter.read(cx).focus.clone(), cx)
            }
            "enter" if ctrl && !self.page.global() && !self.unavailable() => {
                self.act(self.command(&["run"]), w, cx)
            }
            "f2" if !self.page.global() && !self.unavailable() => {
                self.act(Action::Form(Form::Rename), w, cx)
            }
            "up" | "down" | "enter" => {
                let profiles = ctrl || self.search.read(cx).focus.is_focused(w);
                if !profiles && (self.page.list_key().is_empty() || self.page == Page::Overview) {
                    return;
                }
                let rows = if profiles {
                    &self.profiles[..]
                } else {
                    self.rows()
                };
                let visible = if profiles {
                    self.profiles_visible(cx)
                } else {
                    self.visible(cx)
                };
                let identify = if profiles { "id" } else { self.page.key() };
                let current = if profiles {
                    &self.profile_id
                } else {
                    &self.selection
                };
                let cursor = visible.iter().position(|&n| rows[n].s(identify) == current);
                if visible.is_empty() {
                    return;
                }
                let ix = match k.key.as_str() {
                    "up" => cursor.unwrap_or(1).saturating_sub(1),
                    "down" => cursor.map_or(0, |i| (i + 1).min(visible.len() - 1)),
                    _ => cursor.unwrap_or(0),
                };
                let id = rows[visible[ix]].s(identify).to_owned();
                self.act(
                    if profiles {
                        Action::Profile(id)
                    } else {
                        Action::Select(id)
                    },
                    w,
                    cx,
                );
                if profiles && !ctrl && k.key != "enter" {
                    self.drawer = Self::compact(w);
                    w.focus(&self.search.read(cx).focus.clone(), cx)
                }
            }
            key if ctrl && key.len() == 1 && ("1"..="5").contains(&key) => self.act(
                Action::Page(Page::TABS[(key.as_bytes()[0] - b'1') as usize]),
                w,
                cx,
            ),
            _ => return,
        }
        cx.stop_propagation()
    }
}

#[cfg(test)]
mod tests {
    use super::mod_input;
    #[test]
    fn mod_import_is_independent_of_the_current_list_filter() {
        for file in ["Cards.gkm", "cards.GKM"] {
            assert_eq!(mod_input(file), "packages");
        }
        for file in ["cards.pak", "cards.zip", "cards.gkm.zip"] {
            assert_eq!(mod_input(file), "mods");
        }
    }
}
