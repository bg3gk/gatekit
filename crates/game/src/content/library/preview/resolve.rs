//! One mixed-language resolution for the inspector and native publication.
//! Native-only rows are observations. We neither rewrite them nor infer their
//! precedence from modsettings or from the order of archive table entries.
use super::*;
use gatekit_i18n::{Entry, Export, Variant};

type Key = (Variant, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Stock,
    Native,
    Declared,
    Override,
}

struct Candidate {
    managed: Option<Rc<Managed>>,
    entry: Entry,
    source: String,
    path: String,
    locale: String,
    fallback: usize,
    position: usize,
    origin: Origin,
}

impl Candidate {
    fn precedence(&self) -> (std::cmp::Reverse<usize>, usize) {
        (std::cmp::Reverse(self.fallback), self.position)
    }
    fn is_export(&self) -> bool {
        matches!(self.origin, Origin::Declared | Origin::Override)
    }
}

#[derive(Default)]
pub(super) struct Resolution {
    rows: BTreeMap<Key, Vec<Candidate>>,
    stock: BTreeSet<String>,
    pub interest: BTreeSet<String>,
}

impl Resolution {
    pub fn new(exports: Vec<Export>, positions: &Positions) -> Self {
        let mut result = Self::default();
        for e in exports {
            let source = format!("gatekit:{}", e.source);
            let position = positions.get(&source).copied().unwrap_or(0);
            let direct = e.owner == "bg3";
            if direct || e.entry.handle != gatekit_i18n::stable_handle(&e.owner, &e.key) {
                result.stock.insert(e.entry.handle.clone());
            }
            result.interest.insert(e.entry.handle.clone());
            result.push(
                e.variant,
                Candidate {
                    managed: None,
                    entry: e.entry,
                    source,
                    position,
                    path: format!("{}/{}", e.owner, e.key),
                    locale: e.language,
                    fallback: e.language_rank,
                    origin: if direct {
                        Origin::Override
                    } else {
                        Origin::Declared
                    },
                },
            );
        }
        result
    }

    fn push(&mut self, variant: Variant, candidate: Candidate) {
        let key = (variant, candidate.entry.handle.clone());
        self.rows.entry(key).or_default().push(candidate);
    }

    pub fn native(
        &mut self,
        item: native::Native,
        position: usize,
        locale: &str,
        fallback: usize,
        managed: Option<Rc<Managed>>,
    ) {
        if fallback != 0 && !self.interest.contains(&item.entry.handle) {
            return;
        }
        self.push(
            item.variant,
            Candidate {
                managed,
                entry: item.entry,
                source: item.source,
                path: item.path,
                locale: locale.into(),
                fallback,
                position,
                origin: Origin::Native,
            },
        );
    }

    pub fn add_stock(&mut self, data: &Path, catalog: &Messages) -> io::Result<()> {
        if self.stock.is_empty() {
            return Ok(());
        }
        for (fallback, locale) in catalog.fallbacks().enumerate() {
            let Some(lang) = gatekit_i18n::bg3_language(locale) else {
                continue;
            };
            let relative = if lang == "English" {
                "Localization/English.pak".into()
            } else {
                format!("Localization/{lang}/{lang}.pak")
            };
            let path = data.join(relative);
            if !path.try_exists()? {
                continue;
            }
            let path = profile::resolve(&path)?;
            for item in native::scan(&path, &[], lang, Some(&self.stock))? {
                self.push(
                    item.variant,
                    Candidate {
                        managed: None,
                        entry: item.entry,
                        source: "bg3".into(),
                        path: item.path,
                        locale: locale.into(),
                        fallback,
                        position: 0,
                        origin: Origin::Stock,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn finish(self, locale: &str, mut preview: Option<&mut Preview>) -> io::Result<Plan> {
        let mut plan = Plan::default();
        // A localized default precedes any grammatical variant in a more
        // distant language. A direct variant override may also need the base
        // declaration's version when the source has no separate variant.
        let mut defaults = BTreeMap::new();
        for ((variant, handle), rows) in &self.rows {
            if *variant == Variant::default() {
                let rank = rows.iter().map(|r| r.fallback).min().unwrap();
                defaults.insert(handle.clone(), (rank, version(rows)));
            }
        }
        for ((variant, handle), mut rows) in self.rows {
            let exported = rows.iter().any(Candidate::is_export);
            if !exported && rows.len() < 2 {
                continue;
            }
            rows.sort_by(|a, b| {
                a.precedence()
                    .cmp(&b.precedence())
                    .then_with(|| a.source.cmp(&b.source))
                    .then_with(|| a.entry.version.cmp(&b.entry.version))
                    .then_with(|| a.entry.text.cmp(&b.entry.text))
            });
            let winner = rows.last().unwrap();
            if variant != Variant::default()
                && defaults
                    .get(&handle)
                    .is_some_and(|(rank, _)| *rank < winner.fallback)
            {
                continue;
            }
            let mut ambiguous = (winner.position == 0 && winner.origin != Origin::Stock)
                || rows
                    .iter()
                    .any(|r| r.precedence() == winner.precedence() && r.entry != winner.entry);
            let mut entry = winner.entry.clone();
            if winner.origin == Origin::Override {
                // A handle-only override changes the text. Retain the version
                // of the resource being translated, including base-game rows.
                match version(&rows).or_else(|| defaults.get(&handle).and_then(|(_, v)| *v)) {
                    Some(Ok(v)) => entry.version = v,
                    Some(Err(())) => ambiguous = true,
                    None => {}
                }
            }
            let mut unmanaged = false;
            if exported && !ambiguous {
                // Every representation of an overridden entry must agree,
                // including archives that carry both XML and LOCA.
                for row in &rows {
                    if row.origin != Origin::Native || row.fallback != 0 || row.entry == entry {
                        continue;
                    }
                    if let Some(provider) = &row.managed
                        && row.position != 0
                    {
                        plan.replace(provider, &row.path, &handle);
                    } else {
                        unmanaged = true;
                    }
                }
            }
            let resolved = exported && !ambiguous && !unmanaged;
            let stock = rows
                .iter()
                .any(|r| r.origin == Origin::Stock && r.fallback == 0 && r.entry == entry)
                && !rows
                    .iter()
                    .any(|r| r.origin == Origin::Native && r.fallback == 0 && r.entry != entry);
            let source = if resolved {
                winner.source.clone()
            } else {
                String::new()
            };
            if let Some(p) = preview.as_deref_mut() {
                rows.dedup_by(|a, b| {
                    a.source == b.source && a.locale == b.locale && a.entry == b.entry
                });
                if rows.len() > 1 || ambiguous {
                    let history = rows
                        .iter()
                        .map(|r| {
                            json!({
                                "source":r.source,"position":r.position,"operation":"Replace",
                                "value":bounded(&r.entry.text),"version":r.entry.version,
                                "language":r.locale,"path":r.path,
                            })
                        })
                        .collect::<Vec<_>>();
                    let status = if resolved { "override" } else { "conflict" };
                    let reason = if resolved {
                        "last_translation"
                    } else {
                        "unverified_native"
                    };
                    p.conflict(json!({
                        "kind":"translation","key":label(locale,"bg3",&handle,variant),
                        "status":status,"reason_code":reason,"source":source,"history":history,
                        "result":resolved.then(||bounded(&entry.text)), "version":resolved.then_some(entry.version),
                    }));
                }
            } else if unmanaged {
                return Err(fail(&format!(
                    "Cannot reconcile an unmanaged or unranked native translation for {handle}"
                )));
            } else if exported && ambiguous {
                return Err(fail(&format!("Ambiguous native localization for {handle}")));
            }
            if resolved && !stock {
                plan.groups.entry(variant).or_default().push(entry)
            }
        }
        Ok(plan)
    }
}

/// Several mirrors at the same rank can supply a version only by agreement.
fn version(rows: &[Candidate]) -> Option<Result<u16, ()>> {
    let base = rows
        .iter()
        .filter(|r| r.origin != Origin::Override)
        .max_by_key(|r| r.precedence())?;
    let agreed = rows
        .iter()
        .filter(|r| r.origin != Origin::Override && r.precedence() == base.precedence())
        .all(|r| r.entry.version == base.entry.version);
    Some(if agreed {
        Ok(base.entry.version)
    } else {
        Err(())
    })
}
