//! One selection and field decision path for Manager and CLI.
pub mod catalog;
pub mod direct;
pub mod stats;
use crate::prepare::{Generator, Plan};
use crate::{fail, player::Library, profiles};
pub use gatekit_packages::resources::*;
use gatekit_session::packages::{CHOICES, Pinned, choices, index, pin_indexed};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::Path};

#[derive(Debug)]
pub struct View {
    pub indexes: Vec<Index>,
    pub choices: Vec<Decision>,
    pub resolution: Resolution,
    pub revision: String,
    pub generated: BTreeMap<String, Vec<Operation>>,
    pub direct: Vec<direct::Conflict>,
}

fn library(root: &Path) -> io::Result<Library> {
    Library::open(
        root.to_str()
            .ok_or_else(|| fail("Invalid workspace path"))?,
        &crate::profile::verify(root)?,
    )
}

pub(crate) fn static_inputs(
    root: &Path,
    inputs: Vec<stats::Input>,
    active: &[crate::packages::Package],
    indexes: Vec<Index>,
    decisions: &[Decision],
) -> io::Result<(Vec<Index>, Option<stats::Projection>)> {
    let generators = active.iter().flat_map(|p| p.manifest.generators.values());
    if !stats::needed(&inputs, &indexes, decisions, generators)? {
        return Ok((indexes, None));
    }
    let mut all = stats::stock(&crate::profile::verify(root)?.join("Data"))?;
    all.extend(inputs);
    let (indexes, projection) = stats::compile(&all, &indexes)?;
    Ok((indexes, Some(projection)))
}

#[derive(Default)]
pub(crate) struct PreparedFiles {
    pub stats: gatekit_packages::stats::Outputs,
    pub direct: direct::Plan,
}

/// Vanilla skips guest preparation, but ordinary PAKs share the same queue.
pub(crate) fn vanilla(
    root: &Path,
) -> io::Result<(gatekit_session::Prepared, PreparedFiles, Vec<Pinned>)> {
    let inputs = crate::content::stats_inputs(root, &[])?;
    let direct = direct::Plan::open(&inputs, &[])?;
    direct.validate()?;
    Ok((
        Default::default(),
        PreparedFiles {
            direct,
            ..Default::default()
        },
        Vec::new(),
    ))
}

fn generated(inputs: &[Index], built: &[Index]) -> BTreeMap<String, Vec<Operation>> {
    let mut outputs = BTreeMap::new();
    for (input, output) in inputs.iter().zip(built) {
        let extra = &output.operations[input.operations.len()..];
        if !extra.is_empty() {
            outputs.insert(input.package.clone(), extra.to_vec());
        }
    }
    outputs
}

fn current(lib: &Library, renderer: &str) -> io::Result<View> {
    let live = profiles::Activation::read(&lib.root).filter(|a| a.current(&lib.root));
    let target = profiles::renderer_target(live.as_ref().map_or(renderer, |a| &a.renderer))?;
    let catalog = lib.catalog()?;
    let (indexes, generators) = package_inputs(&catalog.packages, None)?;
    let choices = choices(&lib.state)?;
    let inputs = crate::content::stats_inputs(&lib.root, &catalog.packages)?;
    let direct = direct::Plan::open(&inputs, &indexes)?.conflicts;
    let (mut indexes, projection) =
        static_inputs(&lib.root, inputs, &catalog.packages, indexes, &choices)?;
    let mut outputs = BTreeMap::new();
    if !generators.is_empty() {
        let plan = Plan {
            indexes: &indexes,
            generators: &generators,
            choices: &choices,
            target,
        };
        if let Some(group) = plan.cached(&lib.root)? {
            let built = group.materialize(&plan)?;
            outputs = generated(&indexes, &built);
            indexes = built;
        }
    }
    let generated = outputs;
    let resolution = if let Some(native) = projection {
        let snapshot = native.finish(indexes, &choices)?;
        indexes = snapshot.indexes;
        snapshot.resolution
    } else {
        resolve(&indexes, &choices)?
    };
    let revision = format!(
        "{:x}",
        Sha256::digest(gatekit_packages::cbor::encode(&(
            target,
            indexes.iter().map(|i| &i.build).collect::<Vec<_>>(),
            &choices,
            &generated,
            &direct
        ))?)
    );
    Ok(View {
        indexes,
        choices,
        resolution,
        revision,
        generated,
        direct,
    })
}

pub fn inspect(root: &Path, renderer: &str) -> io::Result<View> {
    current(&library(root)?, renderer)
}

pub fn decide(root: &Path, renderer: &str, revision: &str, decision: Decision) -> io::Result<View> {
    edit(root, renderer, revision, decision, true)
}

pub fn clear(root: &Path, renderer: &str, revision: &str, decision: Decision) -> io::Result<View> {
    edit(root, renderer, revision, decision, false)
}

fn edit(
    root: &Path,
    renderer: &str,
    revision: &str,
    decision: Decision,
    apply: bool,
) -> io::Result<View> {
    let lib = library(root)?;
    let mut view = current(&lib, renderer)?;
    if view.revision != revision {
        return Err(fail("Resource inputs changed since preview"));
    }
    if !apply && !view.choices.contains(&decision) {
        return Err(fail("Unknown field decision"));
    }
    view.choices
        .retain(|d| d.record != decision.record || d.path != decision.path);
    if apply {
        view.choices.push(decision.clone());
        if resolve(&view.indexes, &view.choices)?
            .stale
            .contains(&decision)
        {
            return Err(fail(
                "Decision no longer matches the field and participants",
            ));
        }
    }
    let bytes = serde_json::to_vec_pretty(&view.choices)?;
    if bytes.len() > 4 << 20 {
        return Err(fail("Resource choices exceed 4 MiB"));
    }
    profiles::write_private(&lib.state.join(CHOICES), &bytes)?;
    current(&lib, renderer)
}

pub(crate) fn prepare(
    access: &profiles::Access,
    active: &[crate::packages::Package],
    state: &Path,
    target: &str,
) -> io::Result<(gatekit_session::Prepared, PreparedFiles, Vec<Pinned>)> {
    let mut pins = Vec::with_capacity(active.len());
    let (indexes, generators) = package_inputs(active, Some(&mut pins))?;
    let choices = choices(state)?;
    let mut archives = Vec::new();
    for (pkg, index) in active.iter().zip(&indexes) {
        if pkg.root.is_file()
            && index
                .files
                .iter()
                .any(|f| f.path.is_some() || f.role == "pak")
        {
            let bink = crate::content::Archive::open(&pkg.root)?
                .names()
                .any(|path| path.to_ascii_lowercase().ends_with(".bk2"));
            archives.push(gatekit_session::media::NativeArchive::new(
                &pkg.manifest.id,
                &pkg.root,
                &format!("GateKit_{}.pak", pkg.recommended_name),
                bink,
            )?);
        }
    }
    let inputs = crate::content::stats_inputs(&access.root, active)?;
    let direct = direct::Plan::open(&inputs, &indexes)?;
    direct.validate()?;
    let (mut indexes, projection) = static_inputs(&access.root, inputs, active, indexes, &choices)?;
    let indexed = projection.is_some();
    let mut outputs = BTreeMap::new();
    let mut files = BTreeMap::new();
    if generators.is_empty() {
        if let Some(native) = projection {
            (indexes, _, files) = native.finish(indexes, &choices)?.into_parts();
        } else {
            resolve(&indexes, &choices)?;
        }
    } else {
        let plan = Plan {
            indexes: &indexes,
            generators: &generators,
            choices: &choices,
            target,
        };
        let generation = |key: &str| u64::from_str_radix(&key[..16], 16).map_err(io::Error::other);
        plan.publish_checked(
            access,
            generation(&plan.inspect()?)?,
            || {
                let current = crate::packages::catalog(
                    &access.root.join("GateKitMods"),
                    state,
                    gatekit_session::BUILD,
                )?;
                let (inputs, latest_generators) = package_inputs(&current.packages, None)?;
                let latest = gatekit_session::packages::choices(state)?;
                let order = crate::content::stats_inputs(&access.root, &current.packages)?;
                let (inputs, _) =
                    static_inputs(&access.root, order, &current.packages, inputs, &latest)?;
                let key = Plan {
                    indexes: &inputs,
                    choices: &latest,
                    generators: &latest_generators,
                    ..plan
                }
                .inspect()?;
                Ok((generation(&key)?, key))
            },
            |built| {
                outputs = generated(&indexes, &built);
                if let Some(native) = projection {
                    let (_, resolution, rendered) = native.finish(built, &choices)?.into_parts();
                    files = rendered;
                    Ok(resolution)
                } else {
                    resolve(&built, &choices)
                }
            },
        )?;
    }
    let native = (!archives.is_empty()).then(|| gatekit_session::media::NativeView {
        mods: access.player.join("Mods"),
        archives,
    });
    let mut backing = BTreeMap::new();
    for pkg in active.iter().filter(|p| p.root.is_file()) {
        if pkg.root.parent() != Some(access.player.join("Mods").as_path())
            || backing
                .insert(pkg.recommended_name.clone(), pkg.root.clone())
                .is_some()
        {
            return Err(fail("Unexpected or ambiguous archive source"));
        }
    }
    Ok((
        gatekit_session::Prepared {
            modules: Vec::new(),
            physical: None,
            choices,
            outputs,
            native,
            archives: backing,
            catalog: if indexed { indexes } else { Vec::new() },
            catalog_digest: None,
        },
        PreparedFiles {
            stats: files,
            direct,
        },
        pins,
    ))
}

/// Each inspection obtains a fresh index. Read guest code from those same
/// handles and retain them through launch only when requested.
pub(crate) fn package_inputs(
    active: &[crate::packages::Package],
    mut retain: Option<&mut Vec<Pinned>>,
) -> io::Result<(Vec<Index>, Vec<Generator>)> {
    let mut indexes = Vec::with_capacity(active.len());
    let mut result = Vec::new();
    use gatekit_packages::resources::prepare;
    let mut budget = prepare::GRAPH_CODE;
    for pkg in active {
        if retain.is_none() && pkg.manifest.generators.is_empty() {
            indexes.push(index(pkg)?);
            continue;
        }
        let (mut pin, verified) = pin_indexed(pkg)?;
        indexes.push(verified);
        for (id, guest) in &pkg.manifest.generators {
            if result.len() >= prepare::MAX_GUESTS {
                return Err(fail("Too many Prepare generators"));
            }
            let wasm = pin.member(&guest.wasm, budget.min(prepare::CODE) as u64)?;
            budget -= wasm.len();
            result.push(Generator {
                id: id.clone(),
                owner: pkg.manifest.id.clone(),
                reads: guest.reads.clone(),
                writes: guest.writes.clone(),
                wasm,
            });
        }
        if let Some(pins) = &mut retain {
            pins.push(pin);
        }
    }
    Ok((indexes, result))
}
