//! Build inspector pages off the UI thread. Reports are immutable and retain
//! the revision used for each field choice.
use super::*;
use gatekit_manager::{
    desktop::resources::{self, Decision, Reason, View},
    storage::{self, Scope},
};
use std::path::Path;

#[derive(Clone)]
pub enum Request {
    Inactive(String),
    Resources(Option<String>),
    Edit(Arc<Edit>),
    Profile(Option<String>),
    Campaign(String),
    Save(String),
    Bytes {
        scope: Scope,
        slot: Option<String>,
        owner: String,
        key: String,
        sha256: String,
    },
}

pub struct Edit {
    pub source: String,
    owner: Option<String>,
    revision: String,
    choice: Decision,
    clear: bool,
}

pub struct Report {
    pub title: &'static str,
    pub subject: String,
    pub sections: Vec<Section>,
}

pub struct Section {
    pub label: &'static str,
    pub cards: Vec<Card>,
}
impl Section {
    pub const PAGE_SIZE: usize = 12;

    pub fn pages(&self) -> usize {
        self.cards.len().div_ceil(Self::PAGE_SIZE)
    }
}

#[derive(Default)]
pub struct Card {
    pub name: String,
    pub status: Option<&'static str>,
    pub facts: Vec<(&'static str, String)>,
    pub buttons: Vec<(&'static str, Request)>,
}

impl Card {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
    fn status(mut self, key: &'static str) -> Self {
        self.status = Some(key);
        self
    }
    fn fact(mut self, label: &'static str, value: impl ToString) -> Self {
        let value = value.to_string();
        if !value.is_empty() {
            self.facts.push((label, value));
        }
        self
    }
    fn fields(mut self, data: &Value, fields: &[(&'static str, &str)]) -> Self {
        for &(label, key) in fields {
            if let Some(v) = data.get(key).filter(|v| !v.is_null()) {
                self = self.fact(
                    label,
                    v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                );
            }
        }
        self
    }
    fn button(mut self, label: &'static str, request: Request) -> Self {
        self.buttons.push((label, request));
        self
    }
}

impl Report {
    fn new(title: &'static str, subject: String) -> Self {
        Self {
            title,
            subject,
            sections: vec![],
        }
    }
    fn section(&mut self, label: &'static str, cards: impl IntoIterator<Item = Card>) {
        let cards = cards.into_iter().collect::<Vec<_>>();
        if !cards.is_empty() {
            self.sections.push(Section { label, cards });
        }
    }
}

impl Request {
    fn execute(self, root: &Path) -> io::Result<Report> {
        match self {
            Self::Inactive(owner) => {
                let index = gatekit_manager::desktop::inactive_index(root, &owner)?;
                let mut report = Report::new("inspect.resources", owner);
                inventory(&mut report, &[index], None)?;
                Ok(report)
            }
            Self::Resources(owner) => resources_report(resources::inspect(root)?, owner),
            Self::Edit(e) => {
                let view = if e.clear {
                    resources::clear(root, &e.revision, e.choice.clone())?
                } else {
                    resources::decide(root, &e.revision, e.choice.clone())?
                };
                resources_report(view, e.owner.clone())
            }
            Self::Profile(owner) => {
                let data = storage::list(root, Scope::Profile, None)?;
                let mut report = Report::new("inspect.profile", owner.clone().unwrap_or_default());
                records(&mut report, &data, Scope::Profile, None, owner.as_deref());
                Ok(report)
            }
            Self::Campaign(slot) => {
                let data = storage::list(root, Scope::Campaign, Some(&slot))?;
                let mut report = Report::new("inspect.campaign", data.s("campaign").to_owned());
                records(&mut report, &data, Scope::Campaign, Some(&slot), None);
                Ok(report)
            }
            Self::Save(slot) => Ok(save_report(&storage::inspect(root, &slot)?)),
            Self::Bytes {
                scope,
                slot,
                owner,
                key,
                sha256,
            } => {
                let raw =
                    storage::read_checked(root, scope, slot.as_deref(), &owner, &key, &sha256)?;
                let mut report = Report::new(
                    "inspect.bytes",
                    format!("{owner} · {key} · {}", bytes(raw.len() as u64)),
                );
                let mut card = Card::new("");
                if raw.len() > 4096 {
                    card = card.status("inspect.prefix");
                }
                for chunk in raw[..raw.len().min(4096)].chunks(16) {
                    card = card.fact(
                        "inspect.hex",
                        chunk
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
                report.section("inspect.bytes", [card]);
                Ok(report)
            }
        }
    }
}

fn inventory(
    report: &mut Report,
    indexes: &[resources::Index],
    owner: Option<&str>,
) -> io::Result<()> {
    let mut files = vec![];
    let mut variants = vec![];
    let mut types = vec![];
    let mut patches = vec![];
    for index in indexes {
        if owner.is_some_and(|id| index.package != id) {
            continue;
        }
        if !index.variant.is_empty() {
            variants.push(
                Card::new(&index.package)
                    .fact("inspect.variant", &index.variant)
                    .fact("inspect.digest", &index.build),
            );
        }
        for schema in &index.schemas {
            let mut card = Card::new(&schema.id)
                .fact("inspect.owner", &index.package)
                .fact("inspect.digest", schema.digest()?);
            for consumer in indexes {
                if consumer.requires.contains_key(&schema.id) {
                    card = card.fact("inspect.consumer", &consumer.package);
                }
            }
            types.push(card);
        }
        for (kind, sha) in &index.requires {
            types.push(
                Card::new(kind)
                    .fact("inspect.consumer", &index.package)
                    .fact("inspect.digest", sha),
            );
        }
        for file in &index.files {
            files.push(
                Card::new(&file.member)
                    .fact("inspect.owner", &index.package)
                    .fact("inspect.role", &file.role)
                    .fact("inspect.path", file.path.as_deref().unwrap_or_default())
                    .fact("library.size", bytes(file.length))
                    .fact("inspect.digest", &file.digest),
            );
        }
        for op in &index.operations {
            patches.push(operation(&index.package, op)?);
        }
    }
    report.section("inspect.types", types);
    report.section("inspect.variant", variants);
    report.section("inspect.patches", patches);
    report.section("inspect.files", files);
    Ok(())
}

fn resources_report(view: View, owner: Option<String>) -> io::Result<Report> {
    let includes = |id: &str| owner.as_deref().is_none_or(|selected| id == selected);
    let edit = |choice, source: String| {
        Request::Edit(Arc::new(Edit {
            owner: owner.clone(),
            revision: view.revision.clone(),
            choice,
            clear: source.is_empty(),
            source,
        }))
    };
    let mut report = Report::new("inspect.resources", owner.clone().unwrap_or_default());
    let mut generated = vec![];
    for (source, ops) in &view.generated {
        if owner
            .as_ref()
            .is_some_and(|id| source != id && !source.starts_with(&format!("{id}/")))
        {
            continue;
        }
        for op in ops {
            generated.push(operation(source, op)?);
        }
    }
    let mut conflicts = vec![];
    for file in &view.direct {
        if !file.contributions.iter().any(|c| includes(&c.provider)) {
            continue;
        }
        let mut card = Card::new(&file.path);
        for entry in &file.contributions {
            let priority = entry.priority.map_or_else(|| "?".into(), |v| v.to_string());
            card = card.fact(
                "inspect.contribution",
                format!("{} · LSPK {priority}", entry.provider),
            );
        }
        conflicts.push(match (&file.winner, file.target, file.priority) {
            (Some(winner), Some(target), Some(priority)) => card
                .status("inspect.order")
                .fact("resources.source", winner)
                .fact("inspect.path", format!("{target} · LSPK {priority}")),
            _ => card
                .status("inspect.unavailable")
                .fact("inspect.error", file.reason),
        });
    }
    let mut results = vec![];
    for (key, record) in &view.resolution.records {
        if !record.history.iter().any(|c| includes(&c.package)) {
            continue;
        }
        let name = format!("{} · {}", key.schema, key.id);
        let mut result = Card::new(&name);
        if let Some(n) = &record.native {
            result = result.fact("inspect.native", format!("{} · {}", n.scope, n.key));
        }
        if let Some(parent) = &record.parent {
            result = result.fact("inspect.parent", &parent.id);
        }
        results.push(match &record.value {
            Some(value) => result.fact("resources.final", value),
            None => result.status("inspect.deleted"),
        });
        if record.history.len() < 2 || record.value.is_none() {
            continue;
        }
        let Some(schema) = view
            .indexes
            .iter()
            .flat_map(|i| &i.schemas)
            .find(|s| s.id == key.schema)
        else {
            continue;
        };
        for field in &schema.fields {
            let trace = view.resolution.explain(key, &field.path)?;
            if trace.history.len() < 2 {
                continue;
            }
            let mut card = Card::new(&name)
                .fact("resources.field", field.path.join(" / "))
                .status(match trace.reason {
                    Reason::Player => "inspect.player",
                    Reason::ContentOrder => "inspect.order",
                    Reason::ListEdits => "resources.merged",
                    Reason::Inherited => "inspect.inherited",
                    Reason::Deleted => "inspect.deleted",
                    Reason::Absent => "inspect.absent",
                });
            if let Some(value) = trace.result {
                card = card.fact("resources.final", value);
            }
            if let Some(winner) = trace.selected {
                card = card.fact("resources.source", &winner.package);
            }
            for source in trace.history {
                let op = &source.operation;
                let value = match &op.action {
                    resources::Action::Create { value }
                    | resources::Action::Replace { value }
                    | resources::Action::Define { value, .. } => {
                        match field.path.iter().try_fold(value, |v, p| v.get(p)) {
                            Some(v) => v.to_string(),
                            None if matches!(op.action, resources::Action::Replace { .. }) => {
                                "∅".to_owned()
                            }
                            None => continue,
                        }
                    }
                    _ => serde_json::to_string(&op.action)?,
                };
                card = card.fact(
                    "inspect.contribution",
                    format!("{} #{} · {value}", source.package, op.ordinal),
                );
                if let Ok(choice) =
                    view.resolution
                        .choose(key, &field.path, &source.package, op.ordinal)
                {
                    card = card.button(
                        "menu.apply_choice",
                        edit(choice, format!("{} #{}", source.package, op.ordinal)),
                    );
                }
            }
            if let Some(choice) = record
                .overrides
                .iter()
                .find(|o| o.decision.path == field.path)
            {
                card = card.button(
                    "menu.clear_choice",
                    edit(choice.decision.clone(), String::new()),
                );
            }
            if card
                .facts
                .iter()
                .filter(|(id, _)| *id == "inspect.contribution")
                .count()
                > 1
            {
                conflicts.push(card);
            }
        }
    }
    report.section(
        "inspect.stale",
        view.resolution
            .stale
            .iter()
            .filter(|d| {
                owner
                    .as_ref()
                    .is_none_or(|id| d.record.schema.starts_with(&format!("{id}/")))
            })
            .map(|d| {
                Card::new(format!("{} · {}", d.record.schema, d.record.id))
                    .fact("resources.field", d.path.join(" / "))
                    .button("menu.clear_choice", edit(d.clone(), String::new()))
            }),
    );
    report.section("mods.conflicts", conflicts);
    report.section("inspect.results", results);
    report.section("inspect.generated", generated);
    inventory(&mut report, &view.indexes, owner.as_deref())?;
    Ok(report)
}

fn operation(source: &str, op: &resources::Operation) -> io::Result<Card> {
    Ok(
        Card::new(format!("{} · {}", op.record.schema, op.record.id))
            .fact("resources.source", format!("{source} #{}", op.ordinal))
            .fact("resources.field", op.path.join(" / "))
            .fact("inspect.operation", serde_json::to_string(&op.action)?),
    )
}

fn records(
    report: &mut Report,
    data: &Value,
    scope: Scope,
    slot: Option<&str>,
    owner: Option<&str>,
) {
    report.section(
        "inspect.records",
        data.items("records")
            .iter()
            .filter(|r| owner.is_none_or(|o| o == r.s("owner")))
            .map(|r| {
                let name = r.s("owner");
                let key = r.s("key");
                Card::new(format!("{name} · {key}"))
                    .fact("library.size", bytes(r.n("length")))
                    .fields(
                        r,
                        &[
                            ("inspect.visibility", "visibility"),
                            ("inspect.schema", "schema_id"),
                            ("inspect.schema_hash", "schema_digest"),
                            ("inspect.encoding", "encoding"),
                            ("inspect.digest", "sha256"),
                        ],
                    )
                    .button(
                        "inspect.bytes",
                        Request::Bytes {
                            scope,
                            slot: slot.map(str::to_owned),
                            owner: name.into(),
                            key: key.into(),
                            sha256: r.s("sha256").into(),
                        },
                    )
            }),
    );
}

fn state(data: &Value) -> &'static str {
    match data.s("state") {
        "present" => "inspect.present",
        "absent" => "inspect.absent",
        "unsupported" => "inspect.unsupported",
        "corrupt" => "inspect.corrupt",
        "opaque" => "inspect.opaque",
        "unavailable" => "inspect.unavailable",
        "preview" => "inspect.preview",
        _ => "inspect.unconfirmed",
    }
}

fn physical_cards(data: &Value) -> Vec<Card> {
    if data["physical"].is_null() {
        return vec![Card::new("").status("inspect.unconfirmed")];
    }
    let mut cards: Vec<_> = data
        .items("physical")
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let card = Card::new(format!("#{}", i + 1)).fields(
                entry,
                &[
                    ("resources.source", "id"),
                    ("inspect.native", "uuid"),
                    ("inspect.digest", "sha256"),
                    ("inspect.digest", "archive_sha256"),
                ],
            );
            card.status(match entry.s("kind") {
                "module" => "inspect.module_source",
                "package" => "inspect.package_source",
                "import" => "inspect.import_source",
                "external" => "inspect.external_source",
                _ => "inspect.unconfirmed",
            })
        })
        .collect();
    if cards.is_empty() {
        cards.push(Card::new("").status("inspect.empty"));
    }
    cards
}

fn saved_choice(choice: &Value) -> Card {
    let record = &choice["record"];
    Card::new(format!(
        "{} · {} · {}",
        record.s("schema"),
        record.s("id"),
        strings(choice.items("path")).collect::<Vec<_>>().join(".")
    ))
    .fact("inspect.participants", choice.s("participants"))
    .fact("inspect.selected", choice.s("selected"))
}

fn save_report(data: &Value) -> Report {
    let slot = data.s("slot");
    let mut report = Report::new("inspect.save", slot.to_owned());
    let facts = &data["gatekit"];
    let story = &data["story"];
    let world = &data["world"];
    report.section(
        "inspect.world",
        [
            Card::new(slot)
                .fact("inspect.digest", data.s("sha256"))
                .fields(
                    world,
                    &[
                        ("library.campaign", "campaign"),
                        ("inspect.game", "game"),
                        ("forms.level", "level"),
                        ("forms.location", "subregion"),
                        ("date.saved", "time"),
                    ],
                ),
            Card::new("StorySave.bin")
                .status(state(story))
                .fields(
                    story,
                    &[("inspect.digest", "sha256"), ("inspect.error", "reason")],
                )
                .fact("library.size", bytes(story.n("length"))),
            Card::new("GateKit")
                .status(state(facts))
                .fact("inspect.error", facts.s("reason")),
        ],
    );
    let literals = &story["literals"];
    let mut names = vec![];
    if literals.b("truncated") {
        names.push(Card::new("StorySave.bin").status("inspect.truncated"));
    }
    if let Some(counts) = literals["names"].as_object() {
        names.extend(
            counts
                .iter()
                .map(|(name, count)| Card::new(name).fact("inspect.count", count)),
        );
    }
    report.section("inspect.literals", names);
    let mut modules = data
        .items("modules")
        .iter()
        .map(|m| {
            Card::new(m.s("name"))
                .status(i18n::module_status(m.s("status")).unwrap_or("inspect.unconfirmed"))
                .fields(
                    m,
                    &[
                        ("library.uuid", "uuid"),
                        ("inspect.saved", "version"),
                        ("inspect.selected", "installed"),
                        ("library.version", "version64"),
                        ("inspect.path", "folder"),
                    ],
                )
        })
        .collect::<Vec<_>>();
    if modules.is_empty() {
        modules.push(Card::new("").status(if data["modules"].is_null() {
            "inspect.unconfirmed"
        } else {
            "inspect.empty"
        }));
    }
    if !data.s("module_comparison_error").is_empty() {
        modules.push(
            Card::new("")
                .status("inspect.unavailable")
                .fact("inspect.error", data.s("module_comparison_error")),
        );
    }
    let comparison = &facts["module_declarations"];
    if comparison.s("status") == "different" {
        modules.push(
            Card::new("")
                .status("inspect.declarations")
                .fact("inspect.position", comparison.n("index").saturating_add(1)),
        );
    }
    report.section("inspect.modules", modules);
    let mut observations = vec![];
    for (name, observed) in std::iter::once(("Globals.lsf", &data["globals"])).chain(
        data.items("levels")
            .iter()
            .map(|l| (l.s("member"), &l["observations"])),
    ) {
        if let Some(refs) = observed["references"].as_object() {
            if observed.b("truncated") {
                observations.push(Card::new(name).status("inspect.truncated"));
            }
            for (kind, items) in refs {
                if let Some(items) = items.as_object() {
                    for (value, count) in items {
                        observations.push(
                            Card::new(value)
                                .fact("inspect.path", name)
                                .fact("inspect.schema", kind)
                                .fact("inspect.count", count),
                        );
                    }
                }
            }
        } else {
            observations.push(
                Card::new(name)
                    .status(state(observed))
                    .fact("inspect.error", observed.s("reason")),
            );
        }
    }
    report.section("inspect.observations", observations);
    records(&mut report, facts, Scope::Save, Some(slot), None);
    if facts.s("state") == "present" {
        let snapshot = &facts["snapshot"];
        let mut activation = vec![Card::new(snapshot.s("renderer")).fields(
            snapshot,
            &[
                ("inspect.build", "build"),
                ("inspect.digest", "image_sha256"),
            ],
        )];
        for key in ["modules", "packages"] {
            if snapshot[key].is_null() {
                activation.push(Card::new("").status(if key == "modules" {
                    "inspect.unconfirmed_modules"
                } else {
                    "inspect.unconfirmed_packages"
                }));
            }
            for entry in snapshot.items(key) {
                let mut card = Card::new(if key == "modules" {
                    entry.s("uuid")
                } else {
                    entry.s("id")
                })
                .fields(
                    entry,
                    &[
                        ("library.version", "version"),
                        ("inspect.variant", "variant"),
                        ("inspect.digest", "sha256"),
                        ("inspect.options", "options"),
                        ("inspect.types", "schemas"),
                    ],
                );
                if key == "packages" {
                    card = card.status(match entry.s("activation") {
                        "active" => "inspect.active",
                        "failed" => "inspect.failed",
                        _ => "inspect.unconfirmed",
                    });
                }
                activation.push(card);
            }
        }
        if let Some(reloads) = snapshot["reloads"].as_object() {
            for (schema, receipt) in reloads {
                activation.push(Card::new(schema).status(if receipt == "acknowledged" {
                    "inspect.reload_acknowledged"
                } else {
                    "inspect.reload_unknown"
                }));
            }
        }
        report.section("inspect.snapshot", activation);
        report.section("inspect.physical", physical_cards(snapshot));
        report.section(
            "inspect.decisions",
            snapshot.items("decisions").iter().map(|item| {
                saved_choice(&item["choice"]).fact("resources.final", item.s("result"))
            }),
        );
        report.section(
            "inspect.outcomes",
            snapshot.items("outcomes").iter().map(|outcome| {
                let record = &outcome["record"];
                let mut card = Card::new(format!("{} · {}", record.s("schema"), record.s("id")));
                for source in outcome.items("sources") {
                    card = card.fact(
                        "inspect.contribution",
                        format!(
                            "{} #{} · {}",
                            source.s("package"),
                            source.n("ordinal"),
                            source.s("build")
                        ),
                    );
                }
                if outcome["result_sha256"].is_null() {
                    card.status("inspect.deleted")
                } else {
                    card.fact("inspect.result_digest", outcome.s("result_sha256"))
                }
            }),
        );
        let diff = &facts["differences"];
        let mut changes = vec![
            Card::new("")
                .status(state(diff))
                .fact("inspect.error", diff.s("reason")),
        ];
        if diff["same_physical_order"] == false {
            changes.push(Card::new("").status("inspect.physical_changed"));
            report.section("inspect.current_physical", physical_cards(diff));
        }
        if diff["same_order"] == false {
            changes.push(Card::new("").status("inspect.reordered").fields(
                diff,
                &[
                    ("inspect.saved", "expected"),
                    ("inspect.selected", "selected"),
                ],
            ));
        }
        if diff["build_matches"] == false {
            changes.push(Card::new("").status("inspect.game_changed"));
        }
        if diff["same_choices"] == false {
            changes.push(
                Card::new("")
                    .status("inspect.choices_changed")
                    .fact("inspect.selected", diff.items("current_choices").len()),
            );
            changes.extend(diff.items("current_choices").iter().map(saved_choice));
        }
        for package in diff.items("packages") {
            let status = match package.s("status") {
                "variant-changed" => "inspect.variant_changed",
                "build-changed" => "inspect.build_changed",
                "schema-changed" => "inspect.schema_changed",
                "options-changed" => "inspect.options_changed",
                "matching" => "inspect.matches",
                "disabled" => "inspect.disabled",
                "missing" => "inspect.missing",
                "additional" => "inspect.added",
                _ => "inspect.unconfirmed",
            };
            changes.push(Card::new(package.s("id")).status(status).fields(
                &package["current"],
                &[
                    ("library.version", "version"),
                    ("inspect.variant", "variant"),
                    ("inspect.digest", "sha256"),
                    ("inspect.options", "options"),
                    ("inspect.types", "schemas"),
                ],
            ));
        }
        report.section("inspect.diff", changes);
    }
    report
}

impl Desktop {
    pub fn inspect(&mut self, request: Request, cx: &mut Context<Self>) {
        #[cfg(feature = "visual-tests")]
        if self.preview {
            self.fail(tr("errors.preview"));
            return;
        }
        if self.unavailable() {
            return;
        }
        let root = PathBuf::from(self.root());
        let id = self.profile_id.clone();
        let dirty = matches!(request, Request::Edit(_));
        let cancel = Arc::<Cancellation>::default();
        self.busy = Some(jobs::Job {
            label: tr("job.progress"),
            cancel: cancel.clone(),
            transition: None,
        });
        self.inventory_request.cancel();
        self.request.cancel();
        self.detail_request.cancel();
        self.reading = None;
        let task = cx.background_executor().spawn(async move {
            let outcome = gatekit_manager::check_profile(&root, &id).and_then(|()| {
                if cancel.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
                }
                request.execute(&root)
            });
            (root, id, outcome)
        });
        cx.spawn(async move |this, cx| {
            let (root, id, result) = task.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = None;
                if id == s.profile_id && root == Path::new(s.root()) {
                    match result {
                        Ok(report) => s.overlay = Overlay::Inspection(Arc::new(report), 0, 0),
                        Err(e) => s.fail(i18n::diagnostic(&e.to_string())),
                    }
                    if dirty {
                        s.dirty_profiles.insert(id);
                        s.refresh_pending = true;
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }
}

pub fn restore_summary(data: &Value) -> String {
    let applied = data.b("applied");
    let mut lines = vec![
        data.s("slot").to_owned(),
        data.s("target").to_owned(),
        tr(if applied {
            "inspect.applied"
        } else {
            "inspect.restore_hint"
        }),
    ];
    if data.b("partial") {
        lines.push(tr(if applied {
            "inspect.applied_partial"
        } else {
            "inspect.partial"
        }));
    }
    for (label, key) in [
        ("inspect.packages", "packages"),
        ("inspect.modules", "modules"),
    ] {
        let names = strings(data.items(key)).collect::<Vec<_>>();
        lines.push(format!("{} · {}", tr(label), names.len()));
        lines.extend(names.into_iter().map(str::to_owned));
    }
    lines.push(format!(
        "{} · {}",
        tr("inspect.decisions"),
        data.n("decisions")
    ));
    if !data.s("backup").is_empty() {
        lines.push(format!(
            "{} · {}",
            tr("inspect.backup_path"),
            data.s("backup")
        ));
    } else if data.b("backup_requested") && !applied {
        lines.push(tr("inspect.backup_pending"));
    }
    lines.extend(strings(data.items("issues")).map(i18n::diagnostic));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::{
        Card, Decision, Report, Request, Scope, View, json, resources, resources_report,
        save_report,
    };
    #[cfg(feature = "visual-tests")]
    use crate::{Action, Arc, Desktop, Form, Overlay, Page, args, i18n};
    #[cfg(feature = "visual-tests")]
    use gpui::{Render, TestAppContext};
    fn inputs() -> Vec<resources::Index> {
        let owner:resources::Index=serde_json::from_value(json!({
            "package":"example/items","build":"a".repeat(64),
            "schemas":[{"id":"example/items/rule","directory":"Rules","fields":[{"path":["enabled"],"kind":"boolean"}]}],
            "operations":[{"record":{"schema":"example/items/rule","id":"r"},"ordinal":1,"action":{"action":"create","value":{"enabled":false}}}]
        })).unwrap();
        let patch:resources::Index=serde_json::from_value(json!({
            "package":"example/patch","build":"b".repeat(64),
            "requires":{"example/items/rule":owner.schemas[0].digest().unwrap()},
            "operations":[{"record":{"schema":"example/items/rule","id":"r"},"ordinal":1,"path":["enabled"],"action":{"action":"set","value":true}}]
        })).unwrap();
        vec![owner, patch]
    }
    fn report(indexes: Vec<resources::Index>, choices: Vec<Decision>) -> Report {
        let resolution = resources::resolve(&indexes, &choices).unwrap();
        resources_report(
            View {
                indexes,
                choices,
                resolution,
                revision: "reviewed".into(),
                generated: Default::default(),
                direct: vec![],
            },
            None,
        )
        .unwrap()
    }
    fn section<'a>(r: &'a Report, label: &str) -> &'a Card {
        &r.sections.iter().find(|s| s.label == label).unwrap().cards[0]
    }
    #[test]
    fn native_conflict_and_save_queue_show_sources_and_physical_identity() {
        let indexes = inputs();
        let resolution = resources::resolve(&indexes, &[]).unwrap();
        let report = resources_report(
            View {
                indexes,
                resolution,
                generated: Default::default(),
                choices: vec![],
                revision: "reviewed".into(),
                direct: vec![resources::direct::Conflict {
                    path: "Generated/Public/Example/Icon.dds".into(),
                    contributions: ["example/items", "example/patch"]
                        .map(|id| resources::direct::Contribution {
                            provider: id.into(),
                            priority: Some(100),
                            length: Some(128),
                        })
                        .into(),
                    winner: Some("example/patch".into()),
                    target: Some("Mods/GateKitDirect.pak"),
                    reason: "Last provider in resolved content order",
                    priority: Some(255),
                }],
            },
            Some("example/items".into()),
        )
        .unwrap();
        let card = section(&report, "mods.conflicts");
        assert_eq!(card.status, Some("inspect.order"));
        assert!(
            card.facts
                .contains(&("resources.source", "example/patch".into()))
        );
        let report = save_report(&json!({"gatekit":{"state":"present",
            "snapshot":{"physical":[{"kind":"package","id":"example/patch","archive_sha256":"abc"}]},
            "differences":{"same_physical_order":false,"physical":[]}
        }}));
        assert!(
            section(&report, "inspect.physical")
                .facts
                .contains(&("inspect.digest", "abc".into()))
        );
        assert_eq!(
            section(&report, "inspect.current_physical").status,
            Some("inspect.empty")
        );
        assert_eq!(
            super::physical_cards(&json!({}))[0].status,
            Some("inspect.unconfirmed")
        );
    }
    fn generated_report(owner: Option<&str>) -> Report {
        let mut indexes = inputs();
        indexes[1].variant = "alternate".into();
        let generated = [(indexes[1].package.clone(), indexes[1].operations.clone())].into();
        let resolution = resources::resolve(&indexes, &[]).unwrap();
        resources_report(
            View {
                indexes,
                resolution,
                generated,
                direct: vec![],
                choices: vec![],
                revision: "reviewed".into(),
            },
            owner.map(str::to_owned),
        )
        .unwrap()
    }
    #[test]
    fn generated_operations_follow_the_producer_and_types_list_consumers() {
        for owner in [None, Some("example/patch")] {
            let view = generated_report(owner);
            let operation = section(&view, "inspect.generated");
            assert_eq!(operation.name, "example/items/rule · r");
            assert!(
                operation
                    .facts
                    .contains(&("resources.source", "example/patch #1".into()))
            );
            assert!(
                section(&view, "inspect.variant")
                    .facts
                    .contains(&("inspect.variant", "alternate".into()))
            );
        }
        let view = generated_report(Some("example/items"));
        assert!(
            section(&view, "inspect.types")
                .facts
                .contains(&("inspect.consumer", "example/patch".into()))
        );
        assert!(
            !view
                .sections
                .iter()
                .any(|p| p.label == "inspect.generated" || p.label == "inspect.variant")
        );
    }
    #[test]
    fn participants_winner_and_stale_choices() {
        let first = report(inputs(), vec![]);
        let card = section(&first, "mods.conflicts");
        assert_eq!(card.buttons.len(), 2);
        assert_eq!(card.status, Some("inspect.order"));
        let Request::Edit(edit) = &card.buttons[0].1 else {
            panic!()
        };
        assert_eq!(edit.revision, "reviewed");
        let chosen = report(inputs(), vec![edit.choice.clone()]);
        let chosen = section(&chosen, "mods.conflicts");
        assert_eq!(chosen.status, Some("inspect.player"));
        assert!(chosen.facts.contains(&("resources.final", "false".into())));
        assert_eq!(chosen.buttons.last().unwrap().0, "menu.clear_choice");
        let stale = report(vec![inputs().remove(0)], vec![edit.choice.clone()]);
        assert_eq!(
            section(&stale, "inspect.stale").buttons[0].0,
            "menu.clear_choice"
        );
    }
    fn save() -> Report {
        save_report(
            &json!({"slot":"Save","modules":[],"story":{"state":"absent"},
            "globals":{"references":{"MapKey":{"example":1}}},"world":{"campaign":"game"},
            "gatekit":{"state":"present","records":[{"owner":"example/items","key":"user","sha256":"digest"}],
                "snapshot":{"packages":null,"modules":null},"differences":{"state":"unconfirmed"}}}),
        )
    }
    #[cfg(feature = "visual-tests")]
    fn storage_reports() -> [Arc<Report>; 2] {
        let data = json!({"records":[
            {"owner":"example/items","key":"data","length":3,"sha256":"digest","encoding":"opaque","visibility":"internal"},
            {"owner":"example/patch","key":"override","length":2,"sha256":"other"}
        ]});
        let mut profile = Report::new("inspect.profile", "example/items".into());
        super::records(
            &mut profile,
            &data,
            Scope::Profile,
            None,
            Some("example/items"),
        );
        assert_eq!(profile.sections[0].cards.len(), 1);
        assert!(
            matches!(&section(&profile,"inspect.records").buttons[0].1, Request::Bytes{scope:Scope::Profile,slot:None,owner,..} if owner=="example/items")
        );
        let mut campaign = Report::new("inspect.campaign", "campaign".into());
        super::records(&mut campaign, &data, Scope::Campaign, Some("Save"), None);
        assert_eq!(campaign.sections[0].cards.len(), 2);
        assert!(
            matches!(&section(&campaign,"inspect.records").buttons[0].1, Request::Bytes{scope:Scope::Campaign,slot:Some(slot),..} if slot=="Save")
        );
        [Arc::new(profile), Arc::new(campaign)]
    }
    #[test]
    fn saved_fields_and_composition_are_distinct_from_observed_references() {
        let key = json!({"schema":"example/items/rule","id":"item"});
        let choice =
            json!({"record":key,"path":["enabled"],"selected":"winner","participants":"both"});
        let r = save_report(
            &json!({"globals":{"references":{}},"modules":[{"name":"A","status":"missing"}],
            "story":{"literals":{"names":{"DB_One":3}}},"gatekit":{"state":"present","snapshot":{
                "decisions":[{"choice":choice,"result":"false"}],
                "outcomes":[{"record":key,"sources":[{"package":"example/items","ordinal":0,"build":"build"}],"result_sha256":"digest"}]},
                "differences":{"same_choices":false,"current_choices":[choice]}
            }}),
        );
        let field = section(&r, "inspect.decisions");
        assert_eq!(field.name, "example/items/rule · item · enabled");
        assert_eq!(field.facts.last().unwrap().1, "false");
        let record = section(&r, "inspect.outcomes");
        assert_eq!(record.facts[0].1, "example/items #0 · build");
        assert_eq!(record.facts[1].1, "digest");
        assert_eq!(section(&r, "inspect.literals").name, "DB_One");
        assert_eq!(section(&r, "inspect.modules").status, Some("state.missing"));
        assert!(!r.sections.iter().any(|s| s.label == "inspect.observations"));
    }
    #[test]
    fn retained_records_do_not_prove_activation() {
        let r = save();
        let snapshot = r
            .sections
            .iter()
            .find(|s| s.label == "inspect.snapshot")
            .unwrap();
        assert_eq!(
            snapshot
                .cards
                .iter()
                .filter_map(|c| c.status)
                .collect::<Vec<_>>(),
            [
                "inspect.unconfirmed_modules",
                "inspect.unconfirmed_packages"
            ]
        );
        assert_eq!(
            section(&r, "inspect.diff").status,
            Some("inspect.unconfirmed")
        );
        assert_eq!(section(&r, "inspect.observations").name, "example");
        let Request::Bytes {
            scope,
            slot,
            sha256,
            ..
        } = &section(&r, "inspect.records").buttons[0].1
        else {
            panic!()
        };
        assert_eq!(*scope, Scope::Save);
        assert_eq!(slot.as_deref(), Some("Save"));
        assert_eq!(sha256, "digest");
    }
    #[cfg(feature = "visual-tests")]
    #[gpui::test]
    fn inspector_and_restore_dialog(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|w, cx| {
            let mut s = Desktop::build_view(w, cx, None);
            s.preview = true;
            s.first_catalog = false;
            s.profile_id = "a".into();
            s.profiles = vec![json!({"id":"a","root":"Profile"})];
            s.page = Page::Saves;
            s.selection = "Save".into();
            s
        });
        for locale in ["en", "ru"] {
            cx.update(|w, cx| {
                view.update(cx, |s, cx| {
                    i18n::load(locale, false).unwrap();
                    for report in [Arc::new(save()), Arc::new(generated_report(None))]
                        .into_iter()
                        .chain(storage_reports())
                    {
                        for i in 0..report.sections.len() {
                            s.act(Action::ShowInspection(report.clone(), i, 0), w, cx);
                            let _ = s.render(w, cx);
                        }
                    }
                    s.act(Action::Form(Form::Restore), w, cx);
                    let Overlay::Form(d) = &s.overlay else {
                        panic!()
                    };
                    let preview = d.commands(s, cx).unwrap().remove(0);
                    gatekit_manager::validate(preview.clone()).unwrap();
                    assert_eq!(
                        preview,
                        args(&["saves", "restore", "Save", "-p", "Profile", "--backup"])
                    );
                    d.inputs[0]
                        .field
                        .update(cx, |f, cx| f.set("Fresh".into(), cx));
                    let new = d.commands(s, cx).unwrap().remove(0);
                    gatekit_manager::validate(new.clone()).unwrap();
                    assert!(new.ends_with(&args(&["--new", "Fresh", "--backup"])));
                })
            });
        }
    }
}
