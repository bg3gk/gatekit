//! Verify the assets referenced by the selected templates.
use super::{Archive, Fields, Path, Value, digest, io, json, lsf, need, require};

const MODELS: &str = "9a9bfce38bb8ac90525e31d54bd7479e7356fae137a23c3845a1d8ea95900938";
const MATERIALS: &str = "7ba8492a0c8ae180b61ce3941895bc68515cc3c266f0c377f8a8d15dc824892d";
const MATERIAL: &str = "Public/Shared/Assets/Materials/Effects/ParticleSystem/VFX_ParticleSystem_AlphaBlend_Unlit_Emissive_TwoSided_Default_01.lsf";

pub struct Assets {
    models: Archive,
    visuals: Vec<lsf::Node>,
    pub stock: Fields,
}

fn resource<'a>(
    nodes: &'a [lsf::Node],
    key: &str,
    expected: &str,
) -> io::Result<(usize, &'a Fields)> {
    let mut matches = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.name == "Resource" && n.attrs.get(key).is_some_and(|v| v == expected));
    let (i, node) = matches
        .next()
        .ok_or_else(|| io::Error::other(format!("Missing resource {expected}")))?;
    require(matches.next().is_none(), "Duplicate resource")?;
    Ok((i, &node.attrs))
}

impl Assets {
    pub fn open(data: &Path) -> io::Result<Self> {
        let mut stock = Fields::from([
            ("Models.pak#index".into(), MODELS.into()),
            ("Materials.pak#index".into(), MATERIALS.into()),
        ]);
        let mut visuals = vec![];
        let mut archive = Archive::open(&data.join("Shared.pak"))?;
        for part in [
            "Books/[PAK]_Generic",
            "Loot/[PAK]_Generic",
            "Weapons/[PAK]_Humans",
        ] {
            let path = format!("Public/Shared/Content/Assets/{part}/_merged.lsf");
            let raw = archive.read(&path)?;
            stock.insert(path, digest(&raw));
            visuals.extend(
                lsf::decode(&raw)?
                    .into_iter()
                    .filter(|n| n.name == "Resource"),
            );
        }
        let mut materials = Archive::verified_stock_index(&data.join("Materials.pak"), MATERIALS)?;
        let bytes = materials.read(MATERIAL)?;
        require(
            bytes.starts_with(b"LSOF"),
            "Expected a stock material resource",
        )?;
        stock.insert(MATERIAL.into(), digest(&bytes));
        let models = Archive::verified_stock_index(&data.join("Models.pak"), MODELS)?;
        Ok(Self {
            models,
            visuals,
            stock,
        })
    }

    pub fn visual(&mut self, id: &str, expected: &str) -> io::Result<Value> {
        let (_, fields) = resource(&self.visuals, "ID", id)?;
        let path = need(fields, "SourceFile")?;
        require(
            need(fields, "Name")? == expected && path.ends_with(&format!("/{expected}.GR2")),
            "Wrong model binding",
        )?;
        if !self.stock.contains_key(path) {
            let raw = self.models.read(path)?;
            require(raw.len() > 32, "Truncated model")?;
            self.stock.insert(path.into(), digest(&raw));
        }
        Ok(json!({"id":id,"name":expected,"model":path,"skeleton":fields.get("SkeletonResource")}))
    }
}
