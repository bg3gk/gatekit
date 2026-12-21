use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub record: Key,
    pub path: Vec<String>,
    pub participants: String,
    pub selected: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Contribution {
    pub package: String,
    pub variant: String,
    pub build: String,
    pub operation: Operation,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Record {
    pub native: Option<Native>,
    /// None is a tombstone, absent keys have never been defined.
    pub value: Option<Value>,
    pub parent: Option<Key>,
    pub history: Vec<Contribution>,
    /// The index into history records the exact winner in this generation.
    pub overrides: Vec<Override>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Override {
    pub decision: Decision,
    pub history_index: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Resolution {
    pub records: BTreeMap<Key, Record>,
    pub stale: Vec<Decision>,
    pub references: BTreeMap<Key, BTreeSet<Key>>,
    schemas: BTreeMap<String, Schema>,
}

#[derive(Debug, Serialize)]
pub struct Explanation<'a> {
    pub result: Option<&'a Value>,
    pub reason: Reason,
    pub history: Vec<&'a Contribution>,
    pub selected: Option<&'a Contribution>,
    pub inherited_from: Option<&'a Key>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Player,
    ContentOrder,
    ListEdits,
    Inherited,
    Deleted,
    Absent,
}

impl Resolution {
    /// Keep explanations lazy. Large catalogs need a history per operation,
    /// not a materialized trace for every possible field.
    pub fn explain(&self, key: &Key, path: &[String]) -> io::Result<Explanation<'_>> {
        use Action::*;
        let record = self
            .records
            .get(key)
            .ok_or_else(|| invalid("Missing resource"))?;
        self.schemas[&key.schema].field(path)?;
        let mut trace = Explanation {
            result: record.value.as_ref().and_then(|v| at(v, path)),
            reason: Reason::Absent,
            history: vec![],
            selected: None,
            inherited_from: None,
        };
        for c in &record.history {
            let op = &c.operation;
            if op.path != path && !op.path.is_empty() {
                continue;
            }
            match &op.action {
                Define { using, value } if at(value, path).is_none() => {
                    if using.as_deref() == Some(key.id.as_str()) {
                        continue;
                    }
                    trace.selected = None;
                    trace.inherited_from = using.as_ref().and(record.parent.as_ref());
                    trace.reason = if trace.inherited_from.is_some() {
                        Reason::Inherited
                    } else {
                        Reason::Absent
                    };
                }
                Add { .. }
                | Append { .. }
                | Remove { .. }
                | InsertAfter { .. }
                | InsertBefore { .. } => {
                    trace.selected = None;
                    trace.reason = Reason::ListEdits;
                }
                _ => {
                    trace.inherited_from = None;
                    trace.selected = Some(c);
                    trace.reason = if matches!(op.action, Delete) {
                        Reason::Deleted
                    } else {
                        Reason::ContentOrder
                    };
                }
            }
            trace.history.push(c);
        }
        if let Some(winner) = record.overrides.iter().find(|o| o.decision.path == path) {
            trace.reason = Reason::Player;
            trace.selected = Some(&record.history[winner.history_index]);
            trace.inherited_from = None;
        }
        Ok(trace)
    }

    /// The build and ordinal locate the player's selection once. Persist only
    /// its unique field semantics so unrelated rebuilds cannot move it.
    pub fn choose(
        &self,
        key: &Key,
        path: &[String],
        package: &str,
        ordinal: u64,
    ) -> io::Result<Decision> {
        let record = self
            .records
            .get(key)
            .ok_or_else(|| invalid("Missing resource"))?;
        let field = self.schemas[&key.schema].field(path)?;
        let choices = choices(record, field, &self.schemas[&key.schema])?;
        let selected = choices
            .iter()
            .find(|c| c.source.package == package && c.source.operation.ordinal == ordinal)
            .ok_or_else(|| invalid("Not a selectable field replacement"))?;
        if choices
            .iter()
            .filter(|c| c.identity == selected.identity)
            .count()
            != 1
        {
            return Err(invalid("Ambiguous field replacement"));
        }
        Ok(Decision {
            record: key.clone(),
            path: path.to_vec(),
            participants: participants(&choices)?,
            selected: selected.identity.clone(),
        })
    }
}

struct Choice<'a> {
    source: &'a Contribution,
    history_index: usize,
    value: Option<&'a Value>,
    identity: String,
}

fn participants(choices: &[Choice<'_>]) -> io::Result<String> {
    let mut ids = choices.iter().map(|c| &c.identity).collect::<Vec<_>>();
    ids.sort_unstable();
    digest(&ids)
}

fn choices<'a>(
    record: &'a Record,
    field: &'a Field,
    schema: &Schema,
) -> io::Result<Vec<Choice<'a>>> {
    use Action::*;
    let mut result = vec![];
    let contract = schema.digest()?;
    for (history_index, source) in record.history.iter().enumerate() {
        let op = &source.operation;
        let (kind, value) = if op.path.is_empty() {
            match &op.action {
                Replace { value } if at(value, &field.path).is_none() => ("replace_absent", None),
                Create { value } | Replace { value } | Define { value, .. } => {
                    let Some(v) = at(value, &field.path) else {
                        continue;
                    };
                    ("set", Some(v))
                }
                Delete => {
                    result.clear();
                    continue;
                }
                _ => unreachable!(),
            }
        } else if op.path == field.path {
            match &op.action {
                Set { value } => ("set", Some(value)),
                Reset => ("reset", field.reset.as_ref()),
                Delete => ("delete", None),
                _ => {
                    return Err(invalid(
                        "List edits cannot be selected as field replacements",
                    ));
                }
            }
        } else {
            continue;
        };
        let original = if op.path.is_empty() {
            op.original.as_ref().and_then(|v| at(v, &field.path))
        } else {
            op.original.as_ref()
        };
        let identity = digest(&(
            &contract,
            &source.package,
            &source.variant,
            &op.record,
            &record.native,
            &field.path,
            kind,
            value,
            original,
        ))?;
        result.push(Choice {
            source,
            history_index,
            value,
            identity,
        });
    }
    Ok(result)
}

fn write(value: &mut Value, path: &[String], replacement: Option<Value>) {
    let (leaf, parents) = path.split_last().unwrap();
    let mut target = value;
    for segment in parents {
        let obj = target.as_object_mut().unwrap();
        if replacement.is_none() && !obj.contains_key(segment) {
            return;
        }
        target = obj
            .entry(segment)
            .or_insert_with(|| Value::Object(Default::default()));
    }
    let obj = target.as_object_mut().unwrap();
    if let Some(v) = replacement {
        obj.insert(leaf.clone(), v);
    } else {
        obj.remove(leaf);
    }
}

fn apply(value: &mut Value, op: &Operation, schema: &Schema) -> io::Result<()> {
    use Action::*;
    match &op.action {
        Set { value: v } => write(value, &op.path, Some(v.clone())),
        Reset => write(value, &op.path, schema.field(&op.path)?.reset.clone()),
        Delete => write(value, &op.path, None),
        action => {
            let mut target = value;
            for p in &op.path {
                target = target
                    .get_mut(p)
                    .ok_or_else(|| invalid(format!("Missing list {:?}", op.path)))?;
            }
            let list = target
                .as_array_mut()
                .ok_or_else(|| invalid("Expected list"))?;
            match action {
                Add { value } => {
                    if !list.contains(value) {
                        list.push(value.clone())
                    }
                }
                Append { value } => list.push(value.clone()),
                Remove { value } => list.retain(|v| v != value),
                InsertBefore { anchor, value } | InsertAfter { anchor, value } => {
                    let mut positions = list.iter().enumerate().filter(|(_, v)| *v == anchor);
                    let Some((position, _)) = positions.next() else {
                        return Err(invalid("Missing insertion anchor"));
                    };
                    if positions.next().is_some() {
                        return Err(invalid("Ambiguous insertion anchor"));
                    }
                    list.insert(
                        position + usize::from(matches!(action, InsertAfter { .. })),
                        value.clone(),
                    );
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(())
}

// A package can supply an arbitrarily long inheritance chain. Walk the
// dependency graph on the heap, resolving player choices before children.
fn order(records: &BTreeMap<Key, Record>) -> io::Result<Vec<Key>> {
    let mut children = BTreeMap::<&Key, Vec<&Key>>::new();
    let mut counts = BTreeMap::new();
    let mut ready = vec![];
    for (key, record) in records {
        let mut count = 0;
        for c in &record.history {
            if let Action::Define {
                using: Some(id), ..
            } = &c.operation.action
                && *id != key.id
            {
                let parent = Key {
                    schema: key.schema.clone(),
                    id: id.clone(),
                };
                let (parent, _) = records
                    .get_key_value(&parent)
                    .ok_or_else(|| invalid(format!("Missing parent {parent:?}")))?;
                children.entry(parent).or_default().push(key);
                count += 1;
            }
        }
        if count == 0 {
            ready.push(key);
        }
        counts.insert(key, count);
    }
    let mut ordered = Vec::with_capacity(records.len());
    while let Some(key) = ready.pop() {
        ordered.push(key.clone());
        for child in children.remove(key).unwrap_or_default() {
            let count = counts.get_mut(child).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.push(child);
            }
        }
    }
    if let Some((key, _)) = counts.into_iter().find(|(_, count)| *count != 0) {
        return Err(invalid(format!("Cyclic inheritance affecting {key:?}")));
    }
    Ok(ordered)
}

fn expand(
    key: &Key,
    records: &mut BTreeMap<Key, Record>,
    schemas: &BTreeMap<String, Schema>,
    pending: &mut BTreeMap<Key, Vec<Decision>>,
    stale: &mut Vec<Decision>,
) -> io::Result<()> {
    let Some(mut record) = records.remove(key) else {
        return Err(invalid(format!("Missing parent {key:?}")));
    };
    let schema = &schemas[&key.schema];
    use Action::*;
    for source in &record.history {
        let op = &source.operation;
        match &op.action {
            Create { value } | Replace { value } => {
                if matches!(op.action, Create { .. }) == record.value.is_some() {
                    return Err(invalid(format!(
                        "Expected an existing record for Replace or an absent record for Create: {key:?}"
                    )));
                }
                record.value = Some(value.clone());
                record.parent = None;
            }
            Define { using, value } => {
                let mut base = match using {
                    Some(id) if *id == key.id => record
                        .value
                        .take()
                        .ok_or_else(|| invalid(format!("Missing previous definition {key:?}")))?,
                    Some(id) => {
                        let parent = Key {
                            schema: key.schema.clone(),
                            id: id.clone(),
                        };
                        record.parent = Some(parent.clone());
                        records[&parent]
                            .value
                            .clone()
                            .ok_or_else(|| invalid(format!("Deleted parent {parent:?}")))?
                    }
                    None => {
                        record.parent = None;
                        Value::Object(Default::default())
                    }
                };
                for f in &schema.fields {
                    if let Some(v) = at(value, &f.path) {
                        write(&mut base, &f.path, Some(v.clone()));
                    }
                }
                record.value = Some(base);
            }
            Delete if op.path.is_empty() => {
                if record.value.take().is_none() {
                    return Err(invalid(format!("Deleting missing record {key:?}")));
                }
                record.parent = None;
            }
            _ => apply(
                record
                    .value
                    .as_mut()
                    .ok_or_else(|| invalid(format!("Missing target {key:?}")))?,
                op,
                schema,
            )?,
        }
    }
    for d in pending.remove(key).unwrap_or_default() {
        let selected = schema
            .field(&d.path)
            .and_then(|f| choices(&record, f, schema))
            .ok()
            .and_then(|cs| {
                if participants(&cs).ok().as_ref() != Some(&d.participants) {
                    return None;
                }
                let mut matching = cs.into_iter().filter(|c| c.identity == d.selected);
                let choice = matching.next()?;
                matching.next().is_none().then_some(choice)
            });
        if let Some(c) = selected {
            let history_index = c.history_index;
            let v = c.value.cloned();
            write(record.value.as_mut().unwrap(), &d.path, v);
            record.overrides.push(Override {
                decision: d,
                history_index,
            });
        } else {
            stale.push(d);
        }
    }
    records.insert(key.clone(), record);
    Ok(())
}

/// Inputs are already in the selected content order. A failed resolution
/// leaves all inputs untouched, including decisions from other generations.
pub fn resolve(indexes: &[Index], decisions: &[Decision]) -> io::Result<Resolution> {
    compose(indexes, decisions, None, |_, _| Ok(()))
}

/// Read a stage's declared inputs while unrelated generators still have
/// outstanding writes. Include using ancestors in the working set, but only
/// expose explicitly requested values to the guest. The complete group must
/// pass resolve() before publication, including all cross-record links.
pub fn resolve_inputs(
    indexes: &[Index],
    decisions: &[Decision],
    reads: &[Key],
    dependencies: &BTreeSet<Key>,
    limit: usize,
) -> io::Result<Vec<u8>> {
    // The keys alone include the outer array header. Each [Key, value]
    // needs one additional array header byte. Stop before expanding later
    // children if an inherited record exhausts the transfer budget.
    let exceeded = || invalid("Prepare input budget exceeded");
    let mut remaining = limit.checked_sub(reads.len()).ok_or_else(exceeded)?;
    cbor::charge(reads, &mut remaining).map_err(|_| exceeded())?;
    let mut requested: BTreeSet<_> = reads.iter().collect();
    if requested.len() != reads.len() {
        return Err(invalid("Repeated Prepare input"));
    }
    let snapshot = compose(indexes, decisions, Some(dependencies), |key, snapshot| {
        if requested.remove(key) {
            cbor::charge(&snapshot.records[key].value, &mut remaining).map_err(|_| exceeded())?;
        }
        Ok(())
    })?;
    let ordered = reads
        .iter()
        .map(|key| {
            let value = snapshot
                .records
                .get(key)
                .and_then(|r| r.value.as_ref())
                .ok_or_else(|| invalid(format!("Missing Prepare input {key:?}")))?;
            Ok((key, value))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let bytes = cbor::encode(&ordered)?;
    if bytes.len() != limit - remaining {
        return Err(invalid("Unexpected Prepare CBOR length"));
    }
    Ok(bytes)
}

fn compose(
    indexes: &[Index],
    decisions: &[Decision],
    selection: Option<&BTreeSet<Key>>,
    mut resolved: impl FnMut(&Key, &Resolution) -> io::Result<()>,
) -> io::Result<Resolution> {
    let mut out = Resolution::default();
    let mut packages = BTreeSet::new();
    let mut contracts = BTreeMap::new();
    let mut native = BTreeMap::new();
    let mut pending = BTreeMap::<Key, Vec<Decision>>::new();
    for index in indexes {
        index.validate()?;
        if !packages.insert(&index.package) {
            return Err(invalid(format!("Duplicate provider {}", index.package)));
        }
        for schema in &index.schemas {
            contracts.insert(schema.id.clone(), schema.digest()?);
            out.schemas.insert(schema.id.clone(), schema.clone());
        }
    }
    for index in indexes {
        for (id, sha) in &index.requires {
            if contracts.get(id) != Some(sha) {
                return Err(invalid(format!(
                    "Missing or incompatible schema {id} for {}",
                    index.package
                )));
            }
        }
        for op in &index.operations {
            let key = &op.record;
            if selection.is_some_and(|keys| !keys.contains(key)) {
                continue;
            }
            out.schemas[&key.schema].check(op)?;
            pending.entry(key.clone()).or_default();
            let record = out.records.entry(key.clone()).or_default();
            if let Some(n) = &op.native {
                if record.native.as_ref().is_some_and(|old| old != n)
                    || native
                        .insert((&key.schema, n), key)
                        .is_some_and(|other| other != key)
                {
                    return Err(invalid(format!("Ambiguous native key {n:?}")));
                }
                record.native = Some(n.clone());
            }
            if record.history.last().is_some_and(|c| {
                matches!(c.operation.action, Action::Delete) && c.operation.path.is_empty()
            }) && !matches!(op.action, Action::Create { .. })
            {
                return Err(invalid(format!(
                    "Explicit Create required after deleting {key:?}"
                )));
            }
            record.history.push(Contribution {
                package: index.package.clone(),
                variant: index.variant.clone(),
                build: index.build.clone(),
                operation: op.clone(),
            });
        }
    }
    let mut seen = BTreeSet::new();
    for d in decisions {
        if !seen.insert((&d.record, &d.path)) {
            return Err(invalid("Duplicate field decision"));
        }
        if let Some(items) = pending.get_mut(&d.record) {
            items.push(d.clone());
        } else {
            out.stale.push(d.clone());
        }
    }
    for key in order(&out.records)? {
        expand(
            &key,
            &mut out.records,
            &out.schemas,
            &mut pending,
            &mut out.stale,
        )?;
        resolved(&key, &out)?;
    }
    for (key, r) in &out.records {
        let Some(value) = &r.value else { continue };
        if let Some(parent) = &r.parent {
            out.references
                .entry(parent.clone())
                .or_default()
                .insert(key.clone());
        }
        for f in &out.schemas[&key.schema].fields {
            let Some(v) = at(value, &f.path) else {
                if f.required {
                    return Err(invalid(format!(
                        "Missing required field {:?} in {key:?}",
                        f.path
                    )));
                }
                continue;
            };
            if f.unique {
                let mut seen = std::collections::HashSet::new();
                for item in v.as_array().unwrap() {
                    if !seen.insert(item) {
                        return Err(invalid(format!(
                            "Duplicate item in {:?} in {key:?}",
                            f.path
                        )));
                    }
                }
            }
            if selection.is_none()
                && let Some(schema) = &f.reference
            {
                let items = v
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(v));
                for item in items {
                    let target = Key {
                        schema: schema.clone(),
                        id: item.as_str().unwrap().into(),
                    };
                    if !out.records.get(&target).is_some_and(|r| r.value.is_some()) {
                        return Err(invalid(format!(
                            "Missing reference from {key:?} to {target:?}"
                        )));
                    }
                    out.references
                        .entry(target)
                        .or_default()
                        .insert(key.clone());
                }
            }
        }
    }
    Ok(out)
}
