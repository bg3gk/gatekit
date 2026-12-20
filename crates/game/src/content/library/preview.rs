//! The inspector and the publication path use the same resolver. A catalog
//! built for either path is static. No package initializer or formatter runs.
use super::*;
use gatekit_i18n::{Catalog as Messages, Source, Variant};
use packages::{Catalog, Package};
use std::io::Read;

mod projection;
mod resolve;
use projection::{Managed, Plan};
use std::rc::Rc;
#[cfg(test)]
mod tests;
use resolve::Resolution;

type Positions = BTreeMap<String, usize>;
const CONFLICT_LIMIT: usize = 512;
const PATH_LIMIT: usize = 131072;
const ROW_LIMIT: usize = 262144;

fn positions(order: impl IntoIterator<Item = String>) -> Positions {
    order
        .into_iter()
        .enumerate()
        .map(|(i, key)| (key, i + 1))
        .collect()
}

fn bounded(text: &str) -> String {
    if text.len() <= 512 {
        return text.into();
    }
    format!("{}…", &text[..text.floor_char_boundary(512)])
}

fn label(locale: &str, owner: &str, key: &str, variant: Variant) -> String {
    let base = format!("{locale}/{owner}/{key}");
    if variant == Variant::default() {
        base
    } else {
        format!("{base} ({:?}/{:?})", variant.speaker, variant.listener)
    }
}

fn game_messages(packages: &[&Package], locale: &str) -> io::Result<Messages> {
    let sources = packages
        .iter()
        .filter_map(|p| {
            p.manifest
                .resources
                .get("locales")
                .map(|dir| (p.manifest.id.as_str(), p.root.join(dir)))
        })
        .collect::<Vec<_>>();
    Messages::inspect(
        locale,
        sources.iter().map(|(id, path)| (*id, path.as_path())),
    )
    .map_err(io::Error::other)
}

fn archives(
    lib: &Library,
    positions: &Positions,
    catalog: &Messages,
    data: &Path,
    mut preview: Option<&mut Preview>,
    step: Step<'_>,
) -> io::Result<Plan> {
    let mut result = Resolution::new(
        catalog.export_layers().map_err(io::Error::other)?,
        positions,
    );
    if preview.is_none() && result.interest.is_empty() {
        return Ok(Plan::default());
    }
    let language = gatekit_i18n::bg3_language(catalog.locale())
        .ok_or_else(|| fail("Unsupported game language"))?;
    result.add_stock(data, catalog)?;
    let mut seen = 0;
    let mut occupied = BTreeMap::new();
    for b in lib.bundles.iter().filter(|b| b.enabled && !b.projected) {
        let enabled = b
            .modules
            .iter()
            .filter(|m| m.enabled)
            .map(|m| (&m.folder, format!("bg3:{}", m.uuid)))
            .collect::<Vec<_>>();
        if enabled.is_empty() && !b.modules.is_empty() {
            continue;
        }
        let folders = enabled
            .iter()
            .map(|(folder, id)| (folder.as_str(), id.as_str()))
            .collect::<Vec<_>>();
        let fallback = if enabled.len() == 1 {
            enabled[0].1.clone()
        } else {
            format!("import:{}", b.id)
        };
        for name in &b.files {
            let loose = native::loose_path(name).filter(|_| b.managed);
            if loose.is_none() && !name.to_ascii_lowercase().ends_with(".pak") {
                continue;
            }
            step(name)?;
            let path = if b.managed {
                bundle_path(&lib.home, &b.id)?.join(name)
            } else {
                b.path.clone()
            };
            let path = profile::resolve(&path)?;
            let managed = if b.managed && (loose.is_some() || !result.interest.is_empty()) {
                let hash = lib
                    .state
                    .imports
                    .get(&b.id)
                    .and_then(|v| v.get(name))
                    .ok_or_else(|| fail("Missing managed archive digest"))?;
                Some(Rc::new(Managed {
                    target: name.clone(),
                    path: path.clone(),
                    digest: hash.clone(),
                }))
            } else {
                None
            };
            for (rank, locale) in catalog.fallbacks().enumerate() {
                if rank != 0 && result.interest.is_empty() {
                    break;
                }
                let Some(lang) = gatekit_i18n::bg3_language(locale) else {
                    continue;
                };
                let all = preview.is_some() && rank == 0 && seen < ROW_LIMIT;
                let interest = (!all).then_some(&result.interest);
                let records = if let Some(member) = loose {
                    let Some(info) = native::member(member, lang)? else {
                        continue;
                    };
                    let source = if let Some(folder) = info.folder
                        && b.modules
                            .iter()
                            .any(|m| m.folder.eq_ignore_ascii_case(folder))
                    {
                        let mut owners = folders
                            .iter()
                            .filter(|(f, _)| f.eq_ignore_ascii_case(folder));
                        let Some((_, source)) = owners.next() else {
                            continue;
                        };
                        if owners.next().is_some() {
                            return Err(fail(&format!(
                                "Ambiguous loose localization owner for {name}"
                            )));
                        }
                        *source
                    } else {
                        fallback.as_str()
                    };
                    if rank == 0
                        && member.eq_ignore_ascii_case(
                            &localization::relative(language, info.variant)
                                .to_string_lossy()
                                .replace('\\', "/"),
                        )
                    {
                        occupied.insert(info.variant, name.clone());
                    }
                    let provider = managed.as_ref().unwrap();
                    native::loose_entries(&path, &provider.digest, member, info, source, interest)
                } else {
                    native::inspect(&path, &folders, lang, interest, |member, folder| {
                        if rank != 0 {
                            return;
                        }
                        let Some(p) = preview.as_deref_mut() else {
                            return;
                        };
                        let owner = folder
                            .and_then(|folder| {
                                folders
                                    .iter()
                                    .find(|(name, _)| name.eq_ignore_ascii_case(folder))
                            })
                            .map(|(_, id)| *id);
                        if owner.is_none()
                            && folder.is_some_and(|folder| {
                                b.modules
                                    .iter()
                                    .any(|m| m.folder.eq_ignore_ascii_case(folder))
                            })
                        {
                            return;
                        }
                        let source = owner.unwrap_or(&fallback);
                        let lower = member.to_ascii_lowercase();
                        if lower.starts_with("localization/") || lower.contains("/localization/") {
                            p.translations.insert(source.into());
                        }
                        p.path(&format!("data/{lower}"), positions, source, name, true);
                    })
                };
                let rows = match records {
                    Ok(rows) => rows,
                    Err(e) if preview.is_some() && result.interest.is_empty() => {
                        preview
                            .as_deref_mut()
                            .unwrap()
                            .issues
                            .insert(format!("{name}: {e}"));
                        continue;
                    }
                    Err(e) => return Err(fail(&format!("{name}: {e}"))),
                };
                for mut item in rows {
                    if item.source.is_empty() {
                        item.source = fallback.clone()
                    }
                    if !result.interest.contains(&item.entry.handle) {
                        if seen >= ROW_LIMIT {
                            if let Some(p) = preview.as_deref_mut() {
                                p.issues.insert("Native preview row limit reached".into());
                            }
                            continue;
                        }
                        seen += 1;
                    }
                    let position = positions.get(&item.source).copied().unwrap_or(0);
                    result.native(item, position, locale, rank, managed.clone());
                }
            }
        }
    }
    let plan = result.finish(catalog.locale(), preview)?;
    for (variant, name) in occupied {
        if plan.groups.contains_key(&variant) {
            return Err(fail(&format!(
                "Generated localization path already belongs to an import: {name}"
            )));
        }
    }
    Ok(plan)
}

/// A loose file can belong to any module in the import. A PAK member can
/// only belong to modules declared in that archive. An unmatched shared
/// folder must never acquire a sibling's rank when one module is disabled.
fn asset_owner(
    bundle: &Bundle,
    folder: &str,
    archive: Option<&[(String, Module)]>,
) -> Option<String> {
    let unranked = || format!("import:{}", bundle.id);
    if bundle.modules.is_empty() || archive.is_some_and(|entries| entries.is_empty()) {
        return Some(unranked());
    }
    let candidates = bundle.modules.iter().filter(|m| {
        archive.is_none_or(|entries| entries.iter().any(|(_, entry)| entry.uuid == m.uuid))
    });
    let matches = |m: &Module| {
        m.folder.eq_ignore_ascii_case(folder)
            || archive.is_some_and(|entries| {
                entries
                    .iter()
                    .any(|(name, entry)| entry.uuid == m.uuid && name.eq_ignore_ascii_case(folder))
            })
    };
    let scoped = candidates.clone().any(matches);
    let mut owners = candidates.filter(|m| !scoped || matches(m));
    let first = owners.next()?;
    if let Some(second) = owners.next() {
        return (first.enabled || second.enabled || owners.any(|m| m.enabled)).then(unranked);
    }
    first.enabled.then(|| format!("bg3:{}", first.uuid))
}

fn loose_owner(bundle: &Bundle, target: &str) -> Option<String> {
    asset_owner(bundle, target.split('/').nth(2)?, None)
}

fn match_icons(
    lib: &Library,
    ranks: &Positions,
    changed: &mut changes::Resolution<'_>,
    step: Step<'_>,
) -> io::Result<()> {
    if !changed.has_icons() {
        return Ok(());
    }
    for b in lib.bundles.iter().filter(|b| b.enabled && !b.projected) {
        if !b.modules.is_empty() && !b.modules.iter().any(|m| m.enabled) {
            continue;
        }
        for name in b
            .files
            .iter()
            .filter(|name| name.to_ascii_lowercase().ends_with(".pak"))
        {
            step(name)?;
            let path = if b.managed {
                bundle_path(&lib.home, &b.id)?.join(name)
            } else {
                b.path.clone()
            };
            changed.match_icons(&profile::resolve(&path)?, |folder, archive| {
                let source = asset_owner(b, folder, Some(archive))?;
                let position = ranks.get(&source).copied().unwrap_or(0);
                Some((source, position))
            })?;
        }
    }
    Ok(())
}

pub(crate) fn compile_content(
    root: &Path,
    packages: &[Package],
    assets: Vec<(String, String, PathBuf)>,
    files: &mut project::Collect<'_>,
    imported: &mut BTreeSet<String>,
) -> io::Result<()> {
    let has_locales = packages
        .iter()
        .any(|p| p.manifest.resources.contains_key("locales"));
    if assets.is_empty()
        && !has_locales
        && !packages.iter().any(|p| {
            p.manifest.resources.contains_key("changes")
                || p.manifest.deploy.keys().any(|s| changes::is_asset(s))
        })
    {
        return Ok(());
    }
    let lib = Library::snapshot(root, &|_| Ok(()))?;
    let active = Catalog {
        packages: packages.to_vec(),
        ..Default::default()
    };
    let ranks = positions(lib.priorities(&active).iter().map(Identity::key));
    let mut changed = changes::Resolution::new(root);
    let owners = lib
        .bundles
        .iter()
        .filter(|b| b.managed && b.enabled)
        .map(|b| (b.id.as_str(), b))
        .collect::<BTreeMap<_, _>>();
    for (id, target, path) in assets {
        let bundle = owners
            .get(id.as_str())
            .ok_or_else(|| fail("Selected asset provider changed"))?;
        if let Some(source) = loose_owner(bundle, &target) {
            let rank = ranks.get(&source).copied().unwrap_or(0);
            changed.loose(&target, path, source, rank);
        }
    }
    let mut ordered = packages.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|p| {
        ranks
            .get(&format!("gatekit:{}", p.manifest.id))
            .copied()
            .unwrap_or(0)
    });
    for p in &ordered {
        let source = format!("gatekit:{}", p.manifest.id);
        changed.add(p, ranks.get(&source).copied().unwrap_or(0))?;
    }
    match_icons(&lib, &ranks, &mut changed, &|_| Ok(()))?;
    changed.publish(files, imported)?;
    if !has_locales {
        return Ok(());
    }
    let data = profile::verify(root)?.join("Data");
    let locale = crate::installation::profile_locale(root, &data)?;
    let catalog = game_messages(&ordered, locale)?;
    if !catalog.has_exports() {
        return Ok(());
    }
    let language =
        gatekit_i18n::bg3_language(locale).ok_or_else(|| fail("Unsupported game language"))?;
    archives(&lib, &ranks, &catalog, &data, None, &|_| Ok(()))?.publish(files, language)
}

struct FileStep {
    source: String,
    value: String,
    position: usize,
    packed: bool,
}

#[derive(Default)]
struct Preview {
    has_native: bool,
    files: BTreeMap<String, Vec<FileStep>>,
    conflicts: Vec<Value>,
    translations: BTreeSet<String>,
    cards: BTreeMap<String, BTreeMap<String, String>>,
    issues: BTreeSet<String>,
}

impl Preview {
    fn conflict(&mut self, conflict: Value) {
        if self.conflicts.len() < CONFLICT_LIMIT {
            self.conflicts.push(conflict)
        } else {
            self.issues.insert("Conflict display limit reached".into());
        }
    }

    fn path(&mut self, path: &str, positions: &Positions, source: &str, value: &str, packed: bool) {
        let target = path.replace('\\', "/").to_lowercase();
        if self.files.len() >= PATH_LIMIT && !self.files.contains_key(&target) {
            self.issues
                .insert("Archive member preview limit reached".into());
            return;
        }
        let history = self.files.entry(target).or_default();
        history.push(FileStep {
            source: source.into(),
            position: positions.get(source).copied().unwrap_or(0),
            value: value.into(),
            packed,
        });
    }

    fn file_conflicts(&mut self) {
        for (target, mut steps) in std::mem::take(&mut self.files) {
            if steps.len() < 2 {
                continue;
            }
            steps.sort_by_key(|s| s.position);
            let native = steps.iter().any(|s| s.packed);
            if !native && changes::is_asset(&target) {
                continue;
            }
            let history=steps.iter().map(|s|json!({"position":s.position,"source":s.source,"operation":"Replace","value":s.value})).collect::<Vec<_>>();
            let code = if native {
                "unverified_native"
            } else {
                "duplicate_target"
            };
            self.conflict(json!({"key":target,"kind":"file","history":history,"status":"conflict","source":"","reason_code":code}));
        }
    }

    fn card(&mut self, id: &str, cat: &Messages) {
        for key in ["mod.title", "mod.description"] {
            if let Some(value) = cat.try_format(id, key, &Value::Null) {
                self.cards
                    .entry(id.into())
                    .or_default()
                    .insert(key.into(), value);
            }
        }
    }

    fn translation_conflicts(&mut self, cat: &Messages, positions: &Positions) {
        self.issues.extend(cat.diagnostics());
        let mut traces: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for item in cat.contributions() {
            if item.owner == "bg3" || !item.valid {
                continue;
            }
            let source = format!("gatekit:{}", item.source);
            let position = positions.get(&source).copied().unwrap_or(0);
            let key = label(item.language, item.owner, item.key, item.variant);
            traces.entry(key).or_default().push(json!({
                "position":position,"source":source,"operation":"Replace",
                "value":item.literal.map(bounded).unwrap_or_else(||"ƒ".into())
            }));
        }
        for (key, history) in traces {
            if history.len() < 2 {
                continue;
            }
            let last = history.last().unwrap();
            self.conflict(
                json!({"key":key,"kind":"translation","status":"override","history":history,
                "source":last["source"],"result":last["value"],"reason_code":"last_translation"}),
            );
        }
    }

    fn package(
        &mut self,
        p: &Package,
        enabled: bool,
        positions: &Positions,
        messages: &mut Messages,
    ) -> io::Result<()> {
        let id = &p.manifest.id;
        let source = format!("gatekit:{id}");
        if enabled {
            for (target, file) in &p.manifest.deploy {
                self.path(target, positions, &source, file, false)
            }
        }
        let Some(folder) = p.manifest.resources.get("locales") else {
            return Ok(());
        };
        let dir = p.root.join(folder);
        // A Russian-only translation still belongs in the translations filter
        // when the Manager is displaying English.
        for (tag, path) in gatekit_i18n::locale_files(&dir).map_err(io::Error::other)? {
            let mut text = String::new();
            crate::profile_shot::pin(&path, false)?
                .take(gatekit_i18n::SOURCE_LIMIT as u64 + 1)
                .read_to_string(&mut text)?;
            let parsed = Source::parse_for_language(&tag, &text).map_err(io::Error::other)?;
            self.has_native |= enabled && parsed.has_exports();
            if parsed.has_overrides() {
                self.translations.insert(source.clone());
            }
        }
        if enabled {
            messages
                .add_preview_dir(id, &dir)
                .map_err(io::Error::other)?
        } else {
            let catalog = Messages::inspect(messages.locale(), [(id.as_str(), dir.as_path())])
                .map_err(io::Error::other)?;
            self.card(id, &catalog)
        }
        Ok(())
    }

    fn finish(mut self, result: &mut Value) {
        self.file_conflicts();
        result["conflicts"] = json!(self.conflicts);
        result["translations"] = json!(self.translations);
        result["cards"] = json!(self.cards);
        result["issues"]
            .as_array_mut()
            .unwrap()
            .extend(self.issues.into_iter().map(Value::String));
    }
}

pub(super) fn inspect(
    result: &mut Value,
    lib: &Library,
    cat: &Catalog,
    order: &[String],
    locale: &str,
    step: Step<'_>,
) -> io::Result<()> {
    let ranks = positions(order.iter().cloned());
    let mut preview = Preview::default();
    let root = lib
        .home
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing profile root"))?;
    let mut changed = changes::Resolution::new(root);
    let mut has_archive = false;
    for b in &lib.bundles {
        let source = b
            .modules
            .iter()
            .find(|m| m.enabled)
            .or(b.modules.first())
            .map(|m| format!("bg3:{}", m.uuid))
            .unwrap_or_else(|| format!("import:{}", b.id));
        for file in &b.files {
            let lower = file.to_lowercase();
            if b.projected {
                preview.conflict(json!({
                    "kind":"file", "key":file, "status":"conflict", "source":"",
                    "reason_code":"unverified_native",
                    "history":[{"source":source,"position":ranks.get(&source).copied().unwrap_or(0),"operation":"Replace","value":file}]
                }));
                continue;
            }
            if lower.contains("/localization/") {
                preview.translations.insert(source.clone());
            }
            if b.enabled {
                if b.managed && changes::is_asset(file) {
                    let Some(owner) = loose_owner(b, file) else {
                        continue;
                    };
                    changed.loose(
                        file,
                        bundle_path(&lib.home, &b.id)?.join(file),
                        owner.clone(),
                        ranks.get(&owner).copied().unwrap_or(0),
                    );
                    preview.path(&lower, &ranks, &owner, &b.id, false);
                    continue;
                }
                has_archive |= lower.ends_with(".pak") || native::loose_path(file).is_some();
                preview.path(&lower, &ranks, &source, &b.id, false);
            }
        }
    }
    let mut manager = Messages::new(locale);
    let priority = order
        .iter()
        .filter_map(|key| key.strip_prefix("gatekit:").map(str::to_owned))
        .collect::<Vec<_>>();
    let active = crate::content::content_packages(&priority, &cat.packages);
    let mut pins = Vec::new();
    let mut verified = Vec::new();
    for (p, enabled) in active.iter().map(|p| (*p, true)).chain(
        cat.disabled
            .iter()
            .filter_map(|d| d.package.as_ref().map(|p| (p, false))),
    ) {
        let id = &p.manifest.id;
        step(id)?;
        if !p.manifest.resources.contains_key("locales")
            && !p.manifest.resources.contains_key("changes")
            && p.manifest.deploy.is_empty()
        {
            continue;
        }
        let held = match packages::pin(p) {
            Ok(pin) => pin,
            Err(error) => {
                preview.issues.insert(format!("{id}: {error}"));
                continue;
            }
        };
        if let Err(e) = preview.package(p, enabled, &ranks, &mut manager) {
            preview.issues.insert(format!("{id}: {e}"));
            continue;
        }
        if enabled {
            pins.push(held);
            verified.push(p);
            let source = format!("gatekit:{id}");
            if let Err(error) = changed.add(p, ranks.get(&source).copied().unwrap_or(0)) {
                preview.issues.insert(format!("{id}: {error}"));
            }
        }
    }
    for p in &verified {
        preview.card(&p.manifest.id, &manager)
    }
    preview.translation_conflicts(&manager, &ranks);
    if let Err(e) = match_icons(lib, &ranks, &mut changed, step) {
        changed.incomplete_icons(&e);
        preview.issues.insert(e.to_string());
    }
    for change in changed.preview() {
        preview.conflict(change)
    }
    if has_archive || preview.has_native {
        let inspect_native = |p: &mut Preview| -> io::Result<()> {
            let data = profile::verify(root)?.join("Data");
            let game_locale = crate::installation::profile_locale(root, &data)?;
            let game = game_messages(&verified, game_locale)?;
            p.issues.extend(game.diagnostics());
            archives(lib, &ranks, &game, &data, Some(p), step)?;
            Ok(())
        };
        if let Err(e) = inspect_native(&mut preview) {
            preview.issues.insert(e.to_string());
        }
    }
    for path in changed.icon_collisions() {
        preview.files.remove(path);
    }
    preview.finish(result);
    Ok(())
}
