//! Deterministic pre-launch generation. The caller owns the profile lease,
//! immutable file retention and the transaction publishing a verified group.
use crate::fail;
use gatekit_packages::resources::prepare::{GRAPH_CODE, MAX_GUESTS};
use gatekit_packages::{
    WASM_SCRATCH_BYTES as SCRATCH, cbor,
    resources::{Action, Decision, Index, Key, Operation, Resolution, resolve, resolve_inputs},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

mod guest;
mod publication;
pub use publication::Published;
#[cfg(test)]
mod tests;

const GRAPH_FUEL: u64 = 100_000_000;
const GRAPH_IO: usize = 2 << 20;

#[derive(Clone, Debug)]
pub struct Generator {
    pub id: String,
    pub owner: String,
    pub reads: Vec<Key>,
    pub writes: Vec<Key>,
    pub wasm: Vec<u8>,
}

pub struct Plan<'a> {
    /// Static contributions in content order, including data-only patches.
    pub indexes: &'a [Index],
    pub generators: &'a [Generator],
    pub choices: &'a [Decision],
    pub target: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub key: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Group {
    /// Bind exact output bytes to the publication reference. Callers must
    /// compare this digest with the retained reference on a cache hit.
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        field(&mut hash, self.key.as_bytes());
        for (file, bytes) in &self.files {
            field(&mut hash, file.as_bytes());
            field(&mut hash, bytes);
        }
        format!("{:x}", hash.finalize())
    }
    /// Replay validation without compiling or executing guest code.
    pub fn verify(&self, plan: &Plan<'_>) -> io::Result<Resolution> {
        resolve(&self.materialize(plan)?, plan.choices)
    }
    pub(crate) fn materialize(&self, plan: &Plan<'_>) -> io::Result<Vec<Index>> {
        let (key, order) = plan.schedule()?;
        if self.key != key || self.files.len() != order.len() {
            return Err(fail("Stale or incomplete Prepare group"));
        }
        let mut inputs = plan.indexes.to_vec();
        let mut budget = Budget::default();
        for i in order {
            let generator = &plan.generators[i];
            budget.input(plan, &inputs, generator)?;
            let bytes = self
                .files
                .get(&generator.file())
                .ok_or_else(|| fail("Missing Prepare output"))?;
            budget.merge(&mut inputs, generator, bytes)?;
        }
        Ok(inputs)
    }
}

impl Generator {
    fn file(&self) -> String {
        format!("{}/{}.cbor", self.owner, self.id)
    }
}

fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

impl Plan<'_> {
    /// Static validation is also available during inventory and preview.
    pub fn inspect(&self) -> io::Result<String> {
        self.schedule().map(|(key, _)| key)
    }

    fn schedule(&self) -> io::Result<(String, Vec<usize>)> {
        if self.generators.len() > MAX_GUESTS || self.target.is_empty() {
            return Err(fail("Invalid Prepare graph size or target"));
        }
        let mut hash = Sha256::new();
        // Include the implementation of the wire contract and resolver in
        // the cache identity so draft edits invalidate derived output.
        for source in [
            include_str!("guest.rs"),
            include_str!("mod.rs"),
            include_str!("../../../packages/src/resources/mod.rs"),
            include_str!("../../../packages/src/resources/prepare.rs"),
            include_str!("../../../packages/src/resources/resolve.rs"),
            include_str!("../../../packages/src/stats/mod.rs"),
            include_str!("../../../packages/src/stats/parse.rs"),
            include_str!("../resources/stats/mod.rs"),
            include_str!("../../../packages/src/cbor.rs"),
        ] {
            field(&mut hash, &Sha256::digest(source.replace("\r\n", "\n")));
        }
        field(&mut hash, self.target.as_bytes());
        field(&mut hash, &cbor::encode(self.choices)?);
        let mut owners = BTreeMap::new();
        let mut schemas = BTreeMap::new();
        let mut sources = BTreeSet::new();
        field(&mut hash, &(self.indexes.len() as u64).to_le_bytes());
        for index in self.indexes {
            field(&mut hash, &Sha256::digest(index.encode()?));
            if owners.insert(&index.package, index).is_some() {
                return Err(fail("Duplicate Prepare owner"));
            }
            for s in &index.schemas {
                schemas.insert(&s.id, s.digest()?);
            }
            sources.extend(index.operations.iter().map(|op| &op.record));
        }
        for index in self.indexes {
            for (id, sha) in &index.requires {
                if schemas.get(id) != Some(sha) {
                    return Err(fail("Incompatible Prepare schema"));
                }
            }
        }
        let mut code = GRAPH_CODE;
        let mut files = BTreeSet::new();
        let mut writers = BTreeMap::<&Key, BTreeSet<usize>>::new();
        for (i, g) in self.generators.iter().enumerate() {
            gatekit_packages::path::component(&format!("{}.cbor", g.id))?;
            if g.id.is_empty() || !files.insert(g.file().to_lowercase()) {
                return Err(fail("Invalid or duplicate Prepare generator ID"));
            }
            let owner = owners
                .get(&g.owner)
                .ok_or_else(|| fail("Missing Prepare owner"))?;
            if g.writes.is_empty() {
                return Err(fail("No declared Prepare outputs"));
            }
            let mut seen = BTreeSet::new();
            for key in g.reads.iter().chain(&g.writes) {
                if key.id.trim().is_empty()
                    || !(owner.schemas.iter().any(|s| s.id == key.schema)
                        || owner.requires.contains_key(&key.schema))
                {
                    return Err(fail(&format!(
                        "Undeclared Prepare type or missing ID for {key:?}"
                    )));
                }
                if !seen.insert(key) {
                    return Err(fail(&format!(
                        "Duplicate or cyclic Prepare access to {key:?}"
                    )));
                }
            }
            for key in &g.writes {
                writers.entry(key).or_default().insert(i);
            }
            code = code
                .checked_sub(g.wasm.len())
                .ok_or_else(|| fail("Prepare graph code budget exceeded"))?;
            guest::inspect(&g.wasm)?;
            field(&mut hash, g.owner.as_bytes());
            field(&mut hash, g.id.as_bytes());
            field(&mut hash, &cbor::encode(&g.reads)?);
            field(&mut hash, &cbor::encode(&g.writes)?);
            field(&mut hash, &Sha256::digest(&g.wasm));
        }
        let parents = parents(self.indexes);
        let mut pending = BTreeMap::<usize, BTreeSet<usize>>::new();
        for (i, g) in self.generators.iter().enumerate() {
            let deps = pending.entry(i).or_default();
            for key in dependencies(&parents, &g.reads) {
                if let Some(nodes) = writers.get(&key) {
                    deps.extend(nodes);
                } else if !sources.contains(&key) {
                    return Err(fail(&format!("Missing Prepare input {key:?} for {}", g.id)));
                }
            }
        }
        let mut order = Vec::new();
        while !pending.is_empty() {
            let Some(next) = pending
                .iter()
                .find_map(|(i, deps)| deps.is_empty().then_some(*i))
            else {
                let files = pending
                    .keys()
                    .map(|&i| self.generators[i].file())
                    .collect::<Vec<_>>();
                return Err(fail(&format!(
                    "Cyclic Prepare dependencies affecting {files:?}"
                )));
            };
            pending.remove(&next);
            for deps in pending.values_mut() {
                deps.remove(&next);
            }
            order.push(next);
        }
        Ok((format!("{:x}", hash.finalize()), order))
    }

    pub fn execute(&self) -> io::Result<Group> {
        let (key, order) = self.schedule()?;
        let mut files = BTreeMap::new();
        let mut inputs = self.indexes.to_vec();
        let mut budget = Budget::default();
        let mut remaining = GRAPH_FUEL;
        for i in order {
            let generator = &self.generators[i];
            let bytes = budget.input(self, &inputs, generator)?;
            let output = guest::run(
                &generator.wasm,
                &bytes,
                &mut remaining,
                GRAPH_IO - budget.output,
            )
            .map_err(|e| fail(&format!("{}: {e}", generator.file())))?;
            budget.merge(&mut inputs, generator, &output)?;
            files.insert(generator.file(), output);
        }
        resolve(&inputs, self.choices)?;
        Ok(Group { key, files })
    }
}

fn parents(indexes: &[Index]) -> BTreeMap<&Key, Vec<Key>> {
    let mut parents = BTreeMap::<&Key, Vec<Key>>::new();
    for op in indexes.iter().flat_map(|i| &i.operations) {
        if let Action::Define {
            using: Some(id), ..
        } = &op.action
            && id != &op.record.id
        {
            parents.entry(&op.record).or_default().push(Key {
                schema: op.record.schema.clone(),
                id: id.clone(),
            });
        }
    }
    parents
}

fn dependencies(parents: &BTreeMap<&Key, Vec<Key>>, reads: &[Key]) -> BTreeSet<Key> {
    let mut pending = reads.to_vec();
    let mut keys = BTreeSet::new();
    while let Some(key) = pending.pop() {
        if keys.insert(key.clone())
            && let Some(extra) = parents.get(&key)
        {
            pending.extend_from_slice(extra);
        }
    }
    keys
}

#[derive(Default)]
struct Budget {
    input: usize,
    output: usize,
}

impl Budget {
    fn input(
        &mut self,
        plan: &Plan<'_>,
        indexes: &[Index],
        generator: &Generator,
    ) -> io::Result<Vec<u8>> {
        let keys = dependencies(&parents(indexes), &generator.reads);
        let bytes = resolve_inputs(
            indexes,
            plan.choices,
            &generator.reads,
            &keys,
            SCRATCH.min(GRAPH_IO - self.input),
        )?;
        self.input += bytes.len();
        Ok(bytes)
    }

    fn merge(
        &mut self,
        indexes: &mut [Index],
        generator: &Generator,
        bytes: &[u8],
    ) -> io::Result<()> {
        if bytes.len() > SCRATCH || bytes.len() > GRAPH_IO - self.output {
            return Err(fail("Prepare output budget exceeded"));
        }
        self.output += bytes.len();
        let mut ops: Vec<Operation> = cbor::decode(bytes)?;
        if cbor::encode(&ops)? != bytes {
            return Err(fail("Noncanonical Prepare operations"));
        }
        let mut declared = generator.writes.iter().collect::<BTreeSet<_>>();
        let owner = indexes
            .iter_mut()
            .find(|i| i.package == generator.owner)
            .unwrap();
        for (i, op) in ops.iter_mut().enumerate() {
            if op.ordinal != i as u64 || !generator.writes.contains(&op.record) {
                return Err(fail("Unexpected Prepare output or ordinal"));
            }
            if let Action::Define {
                using: Some(id), ..
            } = &op.action
                && id != &op.record.id
                && !generator.reads.contains(&Key {
                    schema: op.record.schema.clone(),
                    id: id.clone(),
                })
            {
                return Err(fail("Undeclared Prepare parent"));
            }
            declared.remove(&op.record);
            let base = match owner.operations.last() {
                Some(op) => op
                    .ordinal
                    .checked_add(1)
                    .ok_or_else(|| fail("Prepare ordinal overflow"))?,
                None => 0,
            };
            op.ordinal = base
                .checked_add(op.ordinal)
                .ok_or_else(|| fail("Prepare ordinal overflow"))?;
        }
        if !declared.is_empty() {
            return Err(fail("Missing declared Prepare output"));
        }
        owner.operations.extend(ops);
        Ok(())
    }
}
