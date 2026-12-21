use super::*;
use keys::Record;

pub struct Query {
    pub path: Option<String>,
    pub kind: Option<String>,
    pub key: Option<String>,
    pub records: bool,
    pub conflicts: bool,
    pub start: usize,
    pub limit: usize,
    pub range: Option<(u64, usize)>,
}
impl Default for Query {
    fn default() -> Self {
        Self {
            path: None,
            kind: None,
            key: None,
            records: false,
            conflicts: false,
            start: 0,
            limit: 50,
            range: None,
        }
    }
}

struct NativeRow {
    key: Record,
    row: Option<Row>,
    package: Option<usize>,
    ordinal: u64,
}

#[derive(Default)]
struct State {
    physical: usize,
    gaps: usize,
    reasons: BTreeMap<String, usize>,
    decoded: u64,
    deleted: usize,
    total: usize,
    collisions: usize,
    kinds: BTreeMap<&'static str, usize>,
    scopes: BTreeMap<String, usize>,
    examples: Vec<Value>,
    output: Vec<Value>,
}
impl State {
    fn issue(&mut self, item: Member<'_>, reason: &str) {
        self.gaps += 1;
        *self
            .reasons
            .entry(reason.chars().take(128).collect())
            .or_default() += 1;
        if self.examples.len() < 16 {
            self.examples
                .push(json!({"file":item.describe(),"reason":reason}));
        }
    }
    fn include(&mut self, q: &Query, collision: bool) -> bool {
        self.collisions += usize::from(collision);
        if q.conflicts && !collision {
            return false;
        }
        self.total += 1;
        self.total > q.start && self.output.len() < q.limit
    }
}

impl Catalog {
    fn decode(
        &self,
        rows: Vec<(Row, &'static str)>,
        q: &Query,
        state: &mut State,
        native: &mut Vec<NativeRow>,
    ) -> io::Result<()> {
        for (row, kind) in rows {
            let m = self.get(row);
            let Some(len) = m.size() else { continue };
            let path = m.path().to_ascii_lowercase();
            if kind == "ui"
                && !path.ends_with("keyboard.xaml")
                && !path.ends_with("controller.xaml")
            {
                continue;
            }
            let limit = if kind == "localization" && path.ends_with(".loca") {
                64 << 20
            } else if kind == "timeline" {
                32 << 20
            } else {
                MAX
            };
            if len > limit as u64 || state.decoded + len > 4u64 << 30 {
                state.issue(m, "Metadata read budget exceeded");
                continue;
            }
            state.decoded += len;
            let result = m.range(0, len as usize).and_then(|bytes| {
                keys::decode(&path, kind, &bytes, (row.source as usize) < self.stock)
            });
            let records = match result {
                Ok(records) => records,
                Err(e) => {
                    state.issue(m, &e.to_string());
                    continue;
                }
            };
            for (ordinal, key) in records.into_iter().enumerate() {
                if q.key.as_ref().is_some_and(|k| *k != key.key) {
                    continue;
                }
                if native.len() >= 4_000_000 {
                    return Err(fail(
                        "Native key limit exceeded. Narrow the kind or path filter.",
                    ));
                }
                native.push(NativeRow {
                    key,
                    row: Some(row),
                    package: None,
                    ordinal: ordinal as u64,
                });
            }
        }
        Ok(())
    }

    fn records(&self, q: &Query, state: &mut State, mut native: Vec<NativeRow>) {
        if q.path.is_none() {
            for (i, index) in self.indexes.iter().enumerate() {
                for op in &index.operations {
                    let (kind, scope) = match op.record.schema.as_str() {
                        gatekit_packages::stats::SPELL => ("stats", "SpellData"),
                        gatekit_packages::stats::LIST => ("spell-list", "SpellList"),
                        other => ("operation", other),
                    };
                    if q.kind
                        .as_deref()
                        .is_some_and(|k| k != kind && k != "operation")
                    {
                        continue;
                    }
                    let (scope, key) = op
                        .native
                        .as_ref()
                        .map(|v| (v.scope.as_str(), &v.key))
                        .unwrap_or((scope, &op.record.id));
                    if q.key.as_ref().is_none_or(|k| k == key) {
                        native.push(NativeRow {
                            key: Record {
                                scope: scope.into(),
                                key: key.clone(),
                                label: Some(op.record.id.clone()),
                                link: None,
                            },
                            row: None,
                            package: Some(i),
                            ordinal: op.ordinal,
                        });
                    }
                }
            }
        }
        let slots = self
            .indexes
            .iter()
            .map(|i| {
                self.sources
                    .iter()
                    .rposition(|s| s.provider == i.package)
                    .map_or(u32::MAX, |p| p as u32)
            })
            .collect::<Vec<_>>();
        let rank = |r: &NativeRow| {
            (
                r.row.unwrap_or_else(|| Row {
                    source: slots[r.package.unwrap()],
                    member: u32::MAX,
                }),
                r.ordinal,
            )
        };
        native.sort_unstable_by(|a, b| {
            (&a.key.scope, &a.key.key)
                .cmp(&(&b.key.scope, &b.key.key))
                .then_with(|| rank(a).cmp(&rank(b)))
        });
        for matches in native.chunk_by(|a, b| a.key.scope == b.key.scope && a.key.key == b.key.key)
        {
            let key = &matches[0].key;
            *state
                .scopes
                .entry(key.scope.split('/').next().unwrap().into())
                .or_default() += 1;
            if state.include(q, matches.len() > 1) {
                let sources=matches.iter().map(|m|{
                    let op=m.package.map(|p|&self.indexes[p]);
                    let operation=op.and_then(|p|p.operations.iter().find(|o|o.ordinal==m.ordinal));
                    json!({"file":m.row.map(|r|self.get(r).describe()),"package":op.map(|p|&p.package),"operation":operation,"ordinal":m.ordinal,"label":m.key.label,"link":m.key.link})
                }).collect::<Vec<_>>();
                state
                    .output
                    .push(json!({"scope":key.scope,"key":key.key,"contributions":sources}));
            }
        }
    }

    pub fn query(&self, q: &Query) -> io::Result<Value> {
        let records = q.records || q.key.is_some();
        if q.limit > 1000 {
            return Err(fail("At most 1000 rows per page"));
        }
        if q.range.is_some_and(|(_, n)| n > 65536)
            || (q.range.is_some()
                && (q.path.is_none() || records || q.conflicts || q.start != 0 || q.limit == 0))
        {
            return Err(fail(
                "A byte range requires an exact physical path and at most 65536 bytes",
            ));
        }
        let filter = q
            .path
            .as_ref()
            .map(|p| p.replace('\\', "/").to_ascii_lowercase());
        let mut state = State::default();
        let mut decode = Vec::new();
        let selection = match (&filter, q.range) {
            (Some(path), Some(_)) => self.matches(path),
            _ => &self.rows,
        };
        for rows in selection.chunk_by(|a, b| {
            self.get(*a)
                .path()
                .eq_ignore_ascii_case(self.get(*b).path())
        }) {
            let first = self.get(rows[0]);
            let path = first.path().to_ascii_lowercase();
            if filter.as_ref().is_some_and(|p| {
                if q.range.is_some() {
                    p != &path
                } else {
                    !path.contains(p)
                }
            }) {
                continue;
            }
            let kind = keys::kind(&path);
            if q.kind.as_ref().is_some_and(|k| k != kind) {
                continue;
            }
            *state.kinds.entry(kind).or_default() += 1;
            state.physical += 1;
            let last = self.get(*rows.last().unwrap());
            state.deleted += usize::from(last.size().is_none());
            if records {
                if matches!(
                    kind,
                    "class"
                        | "progression"
                        | "spell-list"
                        | "bank"
                        | "dialog"
                        | "timeline"
                        | "template"
                        | "localization"
                        | "ui"
                        | "stats"
                        | "loot"
                ) {
                    decode.extend(rows.iter().map(|r| (*r, kind)));
                }
            } else if state.include(q, rows.len() > 1) {
                let members = rows
                    .iter()
                    .map(|r| self.get(*r).describe())
                    .collect::<Vec<_>>();
                let ambiguous = rows.len() > 1 && rows[rows.len() - 2].source == last.row.source;
                let mut result = json!({"path":first.path(),"kind":kind,"contributions":members,
                    "last":(!ambiguous).then(||last.describe()),"ambiguous":ambiguous});
                if let Some(conflict) = crate::resources::direct::conflict(self.providers(rows)) {
                    result["direct"] = json!(conflict);
                }
                if let Some((offset, length)) = q.range {
                    if ambiguous {
                        return Err(fail("Ambiguous member at the last queue position"));
                    }
                    let bytes = last.range(offset, length)?;
                    result["range"] = json!({"offset":offset,"bytes":bytes});
                }
                state.output.push(result);
            }
        }
        if q.range.is_some() && state.output.is_empty() {
            return Err(fail("Physical path not found"));
        }
        if records {
            // Read each pinned archive in directory order. Hash buckets
            // are useful for lookup but poor I/O order for packed metadata.
            decode.sort_unstable_by_key(|(row, _)| *row);
            let mut native = Vec::new();
            self.decode(decode, q, &mut state, &mut native)?;
            self.records(q, &mut state, native)
        }
        let queue=self.sources.iter().enumerate().map(|(i,s)|json!({"source":i,"provider":s.provider,"path":s.path,"members":s.len(),"priority":match &s.data{Data::Pak(d)=>Some(d.priority()),_=>None}})).collect::<Vec<_>>();
        Ok(
            json!({"generation":self.generation,"queue":queue,"members":self.rows.len(),
            "mode":if records{"records"}else{"paths"},"paths":state.physical,"deleted":state.deleted,
            "kinds":state.kinds,"scopes":state.scopes,"matches":state.total,"collisions":state.collisions,
            "decoded":state.decoded,"unreadable":state.gaps,"reasons":state.reasons,"diagnostics":state.examples,"rows":state.output}),
        )
    }
}
