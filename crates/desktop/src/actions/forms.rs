use super::*;

#[derive(Clone, Copy)]
pub enum Form {
    Create,
    Attach,
    Clone,
    Rename,
    Move,
    Organize,
    Category(Option<usize>),
    Icon,
    ImportSettings,
    Launch,
    Capture(capture::Kind),
    Startup,
    Retention,
    Install,
    InstallPackage,
    SaveImport,
    SaveExport,
    Restore,
    PackageSource,
    PackageLocal,
    Repository,
    Game,
    Relink,
    ToolsInstall,
    ToolsRepair,
    ToolsZip,
    ManagerZip,
}
#[derive(Clone, Copy)]
pub enum PathKind {
    Text,
    File,
    Directory,
    Either,
}
pub struct Input {
    pub label: &'static str,
    pub field: Entity<Field>,
    pub kind: PathKind,
}
pub struct Dialog {
    pub form: Form,
    pub title: &'static str,
    pub submit: &'static str,
    pub inputs: Vec<Input>,
    pub flags: Vec<(&'static str, bool)>,
    capture_target: Option<capture::Target>,
}

impl Dialog {
    pub fn new(form: Form, s: &Desktop, cx: &mut Context<Desktop>) -> Self {
        use Form::*;
        use PathKind::*;
        let p = s.profile();
        let r = s.selected();
        let mut inputs = vec![];
        let mut flags = vec![];
        let mut add = |label, hint, kind, initial: &str| {
            let field = cx.new(|cx| {
                let mut field = Field::new(hint, cx);
                field.set(initial.into(), cx);
                field
            });
            inputs.push(Input { label, field, kind })
        };
        let (title, submit) = match form {
            Capture(kind) => {
                let (width, height) = if kind == capture::Kind::Shot {
                    ("", "")
                } else {
                    ("1280", "720")
                };
                let hint = if kind == capture::Kind::Gif {
                    "capture.gif_default"
                } else {
                    "capture.original"
                };
                add("capture.width", hint, Text, width);
                add("capture.height", hint, Text, height);
                match kind {
                    capture::Kind::Shot => {}
                    capture::Kind::Series => {
                        add("capture.duration", "capture.time_hint", Text, "5");
                        add("capture.interval", "capture.interval_hint", Text, "100");
                    }
                    capture::Kind::Gif => {
                        add("capture.duration", "capture.time_hint", Text, "5");
                        add("capture.fps", "capture.fps_hint", Text, "10");
                    }
                }
                if kind != capture::Kind::Gif {
                    flags.push(("capture.jpeg", false));
                }
                if kind == capture::Kind::Series {
                    flags.push(("capture.replay", false));
                }
                ("capture.custom", "capture.start")
            }
            Create => {
                add("forms.profile", "forms.profile_path", Text, "");
                add("forms.parent", "forms.use_profiles", Directory, "");
                add("forms.game", "forms.default_game", Directory, "");
                flags.push(("forms.vanilla", false));
                ("forms.create", "action.create")
            }
            Attach => {
                add("forms.existing", "forms.existing_hint", Directory, "");
                ("forms.attach", "action.attach")
            }
            Clone => {
                add("forms.profile", "forms.profile_path", Text, "");
                add("forms.parent", "forms.use_profiles", Directory, "");
                flags.extend([
                    ("nav.settings", true),
                    ("nav.mods", true),
                    ("nav.saves", false),
                ]);
                ("forms.copy", "action.copy")
            }
            Rename => {
                add("forms.display", "forms.name", Text, p.s("name"));
                ("forms.rename", "action.rename")
            }
            Move => {
                add("forms.new_folder", "forms.folder_hint", Text, "");
                add("forms.parent", "forms.optional", Directory, "");
                ("forms.move", "action.move")
            }
            Organize => {
                add("forms.category", "forms.none", Text, p.s("group"));
                add("forms.notes", "forms.describe", Text, p.s("notes"));
                flags.push(("forms.favorite", p.b("favorite")));
                ("forms.details", "action.save")
            }
            Category(index) => {
                add(
                    "forms.category_name",
                    "forms.short_name",
                    Text,
                    index.map_or("", |i| s.sidebar.layout.groups[i].as_str()),
                );
                if index.is_some() {
                    ("forms.category_rename", "action.rename")
                } else {
                    ("forms.category_new", "action.create")
                }
            }
            Icon => {
                add("forms.image", "forms.choose_image", File, "");
                ("forms.icon", "action.apply")
            }
            ImportSettings => {
                add("forms.game_data", "forms.select_data", Directory, "");
                ("forms.import", "action.import")
            }
            Startup | Launch => {
                add("forms.slot", "forms.optional_slot", Text, p.s("save"));
                add("forms.level", "forms.module", Text, p.s("level"));
                flags.push(("forms.continue", p.b("continue")));
                if matches!(form, Launch) {
                    add("forms.timeout", "1–3600", Text, "180");
                    flags.extend([
                        ("forms.vulkan", renderer(p) == "Vulkan"),
                        ("forms.skip", p.b("skip_intro")),
                        ("forms.hidden", p.b("hidden")),
                        ("forms.sound", p.b("sound")),
                        ("forms.gamepad", p.b("gamepad")),
                        ("forms.desktop", false),
                    ]);
                    if !p.b("vanilla") {
                        flags.push(("forms.achievements", p.b("achievements")));
                    }
                    ("forms.once", "launch.play")
                } else {
                    ("forms.destination", "action.save")
                }
            }
            Retention => {
                let retention = &s.info["usage"]["retention"];
                add(
                    "forms.sessions",
                    "20",
                    Text,
                    &retention["sessions"].as_u64().unwrap_or(20).to_string(),
                );
                add(
                    "forms.budget",
                    "1024",
                    Text,
                    &retention["mib"].as_u64().unwrap_or(1024).to_string(),
                );
                ("forms.retention", "action.save")
            }
            Install | InstallPackage => {
                if matches!(form, InstallPackage) {
                    add("forms.package", "forms.git", Either, "");
                    flags.push(("compat.preview_only", false));
                    ("mods.install_gatekit", "action.install")
                } else {
                    add("forms.bg3", "forms.bg3_hint", Either, "");
                    ("mods.install_bg3", "action.install")
                }
            }
            SaveImport => {
                add("forms.slot", "forms.save_hint", Either, "");
                ("forms.import_save", "action.import")
            }
            SaveExport => {
                add("forms.target", "forms.export_hint", Directory, "");
                ("forms.export_save", "action.export")
            }
            Restore => {
                add("inspect.new_profile", "inspect.current_hint", Text, "");
                flags.push(("inspect.backup", true));
                ("inspect.restore", "inspect.review")
            }
            PackageSource => {
                add(
                    "forms.repository",
                    "https://github.com/owner/repository",
                    Text,
                    r.s("repository"),
                );
                ("forms.update", "action.save")
            }
            Repository => {
                add(
                    "forms.repository",
                    "https://github.com/owner/repository",
                    Text,
                    s.content.s("repository"),
                );
                ("forms.release", "action.save")
            }
            Game => {
                add(
                    "forms.installation",
                    "forms.game_hint",
                    Directory,
                    s.info.s("source"),
                );
                ("forms.choose_game", "action.save")
            }
            Relink => {
                add("forms.installation", "forms.game_hint", Directory, "");
                ("relink.title", "action.apply")
            }
            ToolsInstall => {
                add("forms.tools_zip", "forms.release_hint", File, "");
                add(
                    "forms.location",
                    "forms.directory",
                    Directory,
                    s.content.s("path"),
                );
                ("forms.install_tools", "action.install")
            }
            ToolsRepair => {
                add("forms.tools_zip", "forms.release_hint", File, "");
                ("forms.repair_tools", "action.repair")
            }
            ManagerZip | ToolsZip => {
                add("forms.zip", "forms.choose_zip", File, "");
                ("forms.install_zip", "action.install")
            }
            PackageLocal => {
                add("forms.package", "forms.local_gkm", Either, "");
                flags.push(("compat.preview_only", false));
                flags.push(("compat.redeploy", false));
                ("menu.local", "action.install")
            }
        };
        Self {
            form,
            title,
            submit,
            inputs,
            flags,
            capture_target: matches!(form, Capture(_))
                .then(|| capture::Target::read(p))
                .flatten(),
        }
    }

    pub fn commands(&self, s: &Desktop, cx: &App) -> io::Result<Vec<Vec<String>>> {
        use Form::*;
        let root = s.root();
        let values = self
            .inputs
            .iter()
            .map(|x| x.field.read(cx).text.trim().to_owned())
            .collect::<Vec<_>>();
        let value = |i: usize| values[i].as_str();
        let enabled = |i: usize| self.flags[i].1;
        let first = value(0);
        if first.is_empty()
            && !matches!(
                self.form,
                Organize
                    | Restore
                    | Startup
                    | Launch
                    | Capture(_)
                    | ToolsInstall
                    | ToolsRepair
                    | Repository
                    | PackageSource
            )
        {
            return Err(io::Error::other(message(
                "errors.required",
                json!({"field":tr(self.inputs[0].label)}),
            )));
        }
        let destination = || -> io::Result<String> {
            let parent = value(1);
            if parent.is_empty() {
                return Ok(first.to_owned());
            }
            let base = PathBuf::from(parent);
            let name = std::path::Path::new(first);
            if !base.is_absolute() || name.file_name() != Some(name.as_os_str()) {
                return Err(io::Error::other(tr("errors.folder")));
            }
            Ok(base.join(name).to_string_lossy().into_owned())
        };
        let mut result = match self.form {
            Capture(kind) => {
                let target = self
                    .capture_target
                    .as_ref()
                    .filter(|target| Some(*target) == capture::Target::read(s.profile()).as_ref())
                    .ok_or_else(|| io::Error::other(tr("capture.changed")))?;
                kind.custom(
                    target,
                    &values,
                    self.flags.first().is_some_and(|f| f.1),
                    self.flags.get(1).is_some_and(|f| f.1),
                )?
            }
            Create => {
                let mut cmd = args(&["profile", "create", &destination()?]);
                if !value(2).is_empty() {
                    cmd.extend(args(&["--game", value(2)]))
                }
                if enabled(0) {
                    cmd.push("--vanilla".into())
                }
                cmd
            }
            Attach => args(&["profile", "attach", first]),
            Clone => {
                let mut cmd = args(&["profile", "clone", root, &destination()?]);
                for (i, flag) in ["--settings", "--mods", "--saves"].into_iter().enumerate() {
                    if enabled(i) {
                        cmd.push(flag.into())
                    }
                }
                cmd
            }
            Rename => args(&["profile", "rename", root, first]),
            Category(Some(index)) => {
                s.layout_command(&["rename", &s.sidebar.layout.groups[index], first])
            }
            Category(None) => s.layout_command(&["create", first]),
            Move => args(&["profile", "move", root, &destination()?]),
            Organize => args(&[
                "profile",
                "set",
                root,
                "--group",
                first,
                "--notes",
                value(1),
                "--favorite",
                &enabled(0).to_string(),
            ]),
            Icon => args(&["profile", "icon", root, "--from", first]),
            ImportSettings => args(&["profile", "import", root, "--settings", first]),
            Launch | Startup => {
                if [enabled(0), !first.is_empty(), !value(1).is_empty()]
                    .into_iter()
                    .filter(|x| *x)
                    .count()
                    > 1
                {
                    return Err(io::Error::other(tr("errors.destination")));
                }
                let mut cmd = if matches!(self.form, Launch) {
                    if !value(2)
                        .parse::<u64>()
                        .is_ok_and(|v| (1..=3600).contains(&v))
                    {
                        return Err(io::Error::other(tr("errors.timeout")));
                    }
                    if enabled(3) && enabled(6) {
                        return Err(io::Error::other(tr("errors.desktop")));
                    }
                    scoped(
                        &[
                            "run",
                            "--timeout",
                            value(2),
                            "--renderer",
                            if enabled(1) { "vulkan" } else { "dx11" },
                            if enabled(2) {
                                "--skip-intro"
                            } else {
                                "--intro"
                            },
                            if enabled(6) {
                                "--inactive"
                            } else if enabled(3) {
                                "--hidden"
                            } else {
                                "--visible"
                            },
                            if enabled(4) { "--sound" } else { "--mute" },
                            if enabled(5) {
                                "--gamepad"
                            } else {
                                "--keyboard"
                            },
                        ],
                        root,
                    )
                } else {
                    args(&["profile", "set", root])
                };
                if matches!(self.form, Launch)
                    && let Some((_, enabled)) = self.flags.get(7)
                {
                    cmd.extend(args(&["--achievements", &enabled.to_string()]))
                }
                cmd.extend(if !first.is_empty() {
                    args(&["--save", first])
                } else if !value(1).is_empty() {
                    args(&["--level", value(1)])
                } else if enabled(0) {
                    args(&["--continue"])
                } else {
                    args(&["--menu"])
                });
                cmd
            }
            Retention => args(&[
                "profile",
                "retention",
                root,
                "--sessions",
                first,
                "--mib",
                value(1),
            ]),
            Install => scoped(&[mod_input(first), "install", first], root),
            InstallPackage => scoped(&["packages", "install", first], root),
            SaveImport => scoped(&["saves", "import", first], root),
            Restore => {
                let mut command = scoped(&["saves", "restore", &s.selection], root);
                if !first.is_empty() {
                    command.extend(args(&["--new", first]));
                }
                if enabled(0) {
                    command.push("--backup".into());
                }
                command
            }
            SaveExport => scoped(&["saves", "export", &s.selection, "--output", first], root),
            PackageSource => scoped(&["packages", "source", &s.selection, first], root),
            Repository => args(&["settings", "--repository", first]),
            Game => args(&["game", "set", first]),
            Relink if !s.can_relink() => return Err(io::Error::other(tr("relink.stopped"))),
            Relink => args(&["profile", "relink", root, "--game", first]),
            ToolsInstall => args(&["tools", "install"]),
            ToolsRepair => args(&["tools", "repair"]),
            ToolsZip => args(&["tools", "update"]),
            ManagerZip => args(&["update"]),
            PackageLocal if enabled(1) => scoped(&["packages", "redeploy", &s.selection], root),
            PackageLocal => s.package_update(),
        };
        if matches!(
            self.form,
            ToolsInstall | ToolsRepair | ToolsZip | ManagerZip | PackageLocal
        ) && !first.is_empty()
        {
            result.extend(args(&["--from", first]));
        }
        if matches!(self.form, ToolsInstall) && !value(1).is_empty() {
            result.extend(args(&["--dest", value(1)]))
        }
        if self.preview_only() {
            result.push("--preview".into());
        }
        Ok(vec![result])
    }
    pub fn preview_only(&self) -> bool {
        matches!(self.form, Form::InstallPackage | Form::PackageLocal)
            && self.flags.first().is_some_and(|flag| flag.1)
    }
}
