use super::{
    A, Assets, Item, R, V, ZERO, get, gr2, pose,
    render::{self, Input, Mesh},
    stage::Stage,
    texture, tiles, tint,
};
use glam::{Mat4, Vec2, Vec3};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
type Skin = BTreeMap<String, Mat4>;

fn binding<'a>(item: &'a Item, group: &str, index: usize, single_part: bool) -> R<&'a str> {
    let rows = || {
        item.rows
            .iter()
            .filter(|(t, r)| t == "Objects" && matches!(get(r, "LOD"), "" | "0"))
            .map(|(_, r)| r)
    };
    let mut named = rows().filter(|r| get(r, "ObjectID").rsplit('.').nth(1) == Some(group));
    let mut numbered = rows().filter(|r| {
        get(r, "ObjectID")
            .rsplit('.')
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            == Some(index)
    });
    let row = match (named.next(), named.next()) {
        (Some(r), None) => Some(r),
        _ => match (numbered.next(), numbered.next()) {
            (Some(r), None) => Some(r),
            // GR2 indices include lower detail meshes. When the authored
            // name also differs, a single LOD0 pair is still unambiguous.
            _ if single_part && rows().count() == 1 => rows().next(),
            _ => None,
        },
    };
    row.and_then(|r| r.get("MaterialID"))
        .map(String::as_str)
        .filter(|id| !id.is_empty() && *id != ZERO)
        .ok_or_else(|| format!("missing material binding for {group} in {}", item.bank).into())
}
#[test]
fn lone_lod_zero_binding_is_independent_of_mesh_order() {
    let mut item = Item {
        a: A::new(),
        bank: String::new(),
        rows: vec![(
            "Objects".into(),
            A::from([
                ("ObjectID".into(), "Old.Mesh.0".into()),
                ("MaterialID".into(), "surface".into()),
            ]),
        )],
    };
    assert_eq!(binding(&item, "Renamed", 1, true).unwrap(), "surface");
    assert!(binding(&item, "Renamed", 1, false).is_err());
    item.rows.push(item.rows[0].clone());
    assert!(binding(&item, "Renamed", 1, true).is_err());
    item.rows[1].1.insert("LOD".into(), "1".into());
    assert_eq!(binding(&item, "Renamed", 1, true).unwrap(), "surface");
    item.rows[0].1.remove("MaterialID");
    assert!(binding(&item, "Renamed", 1, true).is_err());
}
fn resource<'a>(c: &'a Assets, id: &str) -> R<&'a Item> {
    c.item(id)
        .ok_or_else(|| format!("missing bank item {id}").into())
}
fn mesh(c: &Assets, item: &Item, skin: &Skin) -> R<Vec<(usize, String, Mesh)>> {
    let path = get(&item.a, "SourceFile");
    gr2::parse(c, &c.read(path)?.1, skin, None, None).map_err(|e| format!("{path}: {e}").into())
}
fn append(out: &mut Mesh, mut part: Mesh, material: usize) {
    let start = out.p.len();
    out.p.append(&mut part.p);
    out.n.append(&mut part.n);
    out.uv.append(&mut part.uv);
    out.tangent.append(&mut part.tangent);
    out.faces.extend(
        part.faces
            .into_iter()
            .map(|(f, _)| (f.map(|i| i + start), material)),
    );
}

fn skin_maps(c: &Assets, mat: &Item, maps: &mut render::SkinMaps) -> R<()> {
    let shader = get(&mat.a, "SourceFile").to_ascii_lowercase();
    if shader.ends_with("/char_skin_head_v3.lsf") && maps[27].is_none() {
        // The shared shading mask has no parameter name. Resolve its slot
        // from the same deferred shader that supplies the detail normal.
        let rows = c.shader(&shader)?;
        for (sampler, idx, side) in [("12", 27, 512), ("9", 28, 64)] {
            let mut bindings = rows
                .iter()
                .filter(|r| r.name == "StaticDeferred" && get(&r.attrs, "DxPsIndex") == sampler)
                .filter_map(|r| rows.get(r.parent?))
                .filter(|r| r.name == "Texture2DParameters");
            let Some(row) = bindings.next() else {
                return Err(format!("missing skin sampler {sampler}").into());
            };
            if bindings.next().is_some() {
                return Err(format!("ambiguous skin sampler {sampler}").into());
            }
            let key = get(&row.attrs, "ParameterName");
            let id = mat
                .rows
                .iter()
                .find(|(tag, r)| {
                    !key.is_empty()
                        && tag == "Texture2DParameters"
                        && get(r, "ParameterName") == key
                        && get(r, "Enabled") != "0"
                })
                .map_or_else(|| get(&row.attrs, "ID"), |(_, r)| get(r, "ID"));
            maps[idx] = Some(Arc::new(texture::mip(c, id, side)?));
        }
    }
    for (tag, r) in &mat.rows {
        let tid = get(r, "ID");
        if tag == "VirtualTextureParameters" {
            let gt = get(&resource(c, tid)?.a, "GTexFileName");
            let [surface, normal, pigments] = tiles::extract(c, gt)?;
            maps[1] = Some(Arc::new(pigments));
            maps[5] = Some(Arc::new(surface));
            maps[6] = Some(Arc::new(normal));
        } else if tag == "Texture2DParameters" {
            let map = match get(r, "ParameterName") {
                "HMVY" => 1,
                "CLEA" => 5,
                "normalmap" => 6,
                "CancelMSK" if c.item(tid).is_some() => 12,
                "AccentMSK" => 13,
                _ => continue,
            };
            maps[map] = Some(Arc::new(texture::load(c, tid)?));
        }
    }
    if maps[1].is_none() {
        return Err(format!("missing pigment map for {}", get(&mat.a, "Name")).into());
    }
    Ok(())
}

// On mirrored UV islands the packed tangent frame can point the decoded
// normal into the mesh. Check the area-weighted winding before reversing it.
// Preserve the authored smoothing and the tangent along increasing U.
fn orient_scaled_skin(part: &mut Mesh) {
    let mut mirrored = vec![Vec3::ZERO; part.p.len()];
    for &([a, b, c], _) in &part.faces {
        let [u, v, w] = [a, b, c].map(|i| Vec2::from(part.uv[i]));
        if (v - u).perp_dot(w - u) < 0. {
            let [p, q, r] = [a, b, c].map(|i| Vec3::from(part.p[i]));
            let area = (q - p).cross(r - p);
            for i in [a, b, c] {
                mirrored[i] += area;
            }
        }
    }
    for (n, winding) in part.n.iter_mut().zip(mirrored) {
        if winding.dot(Vec3::from(*n)) < 0. {
            *n = n.map(|x| -x);
        }
    }
}

#[test]
fn mirrored_crest_restores_only_inward_normals() {
    let mut part = Mesh {
        p: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        uv: vec![[2., 0.], [1., 0.], [2., 1.]],
        n: vec![[0.6, 0., -0.8], [0., 0., 1.], [0., 0., -1.]],
        faces: vec![([0, 1, 2], 1)],
        ..Mesh::default()
    };
    orient_scaled_skin(&mut part);
    assert_eq!(part.n, [[-0.6, 0., 0.8], [0., 0., 1.], [0., 0., 1.]]);
    part.uv.swap(0, 1);
    part.n[0] = [0., 0., -1.];
    orient_scaled_skin(&mut part);
    assert_eq!(part.n[0], [0., 0., -1.]);
}

fn face(
    c: &Assets,
    input: &mut Input,
    skin: &Skin,
    remapped: &BTreeMap<String, Skin>,
    m: &V,
) -> R<A> {
    let mut params = [A::new(), A::new(), A::new()];
    let mut hair_masks = BTreeMap::new();
    let mut ornaments = BTreeMap::new();
    let mut used = BTreeSet::new();
    for slot in [
        "head",
        "hair",
        "horns",
        "beard",
        "dragonborn_top",
        "dragonborn_jaw",
        "dragonborn_chin",
    ] {
        let Some(id) = m[slot].as_str().filter(|s| !s.is_empty() && *s != ZERO) else {
            continue;
        };
        if !used.insert(id) {
            continue;
        }
        let item = resource(c, id)?;
        let mut object = Mesh::default();
        let mut strands = Vec::new();
        let rig = if matches!(slot, "hair" | "beard") {
            remapped.get(id).unwrap_or(skin)
        } else {
            skin
        };
        let parts = mesh(c, item, rig)?;
        let single = parts.len() == 1;
        for (i, group, mut part) in parts {
            let mut code = render::material(&group, slot);
            if code == 0 {
                continue;
            }
            let mid = binding(item, &group, i, single)?;
            let mat = resource(c, mid)?;
            let shader = get(&mat.a, "SourceFile").to_ascii_lowercase();
            let skin =
                shader.contains("skin_head") && (code != 8 || shader.contains("skin_head_dgb"));
            if shader.ends_with("/helper_invisible.lsf") {
                continue;
            }
            if skin {
                if shader.contains("skin_head_dgb") {
                    orient_scaled_skin(&mut part);
                }
                if slot != "head" {
                    let mut maps = Default::default();
                    skin_maps(c, mat, &mut maps)?;
                    part.skin_maps = Some(maps);
                    for f in &mut part.faces {
                        f.1 = 1;
                    }
                    strands.push(part);
                    continue;
                }
                skin_maps(c, mat, &mut input.maps)?;
            }
            if (code == 3 || matches!(slot, "hair" | "beard" | "horns"))
                && mat.rows.iter().any(|(t, r)| {
                    t == "VirtualTextureParameters" && matches!(get(r, "Enabled"), "1" | "true")
                })
            {
                // Mouth interiors (including teeth) and jewellery on hair
                // visuals carry their own diffuse, surface and normal maps.
                let id = match ornaments.entry(mid) {
                    std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        *e.insert(material(c, input, mat, "", None)?)
                    }
                };
                for f in &mut part.faces {
                    f.1 = id;
                }
                strands.push(part);
                continue;
            }
            let lashes = shader.contains("char_lashes");
            let eye = shader.contains("char_eye_");
            if eye {
                params[0].insert("EyeShader".into(), shader.clone());
            }
            for (tag, r) in &mat.rows {
                let key = get(r, "ParameterName");
                if tag != "Texture2DParameters" {
                    if let Some(value) = r.get("Value")
                        && (skin || lashes || eye)
                        && !key.is_empty()
                    {
                        params[if skin {
                            2
                        } else if lashes {
                            1
                        } else {
                            0
                        }]
                        .insert(key.to_owned(), value.clone());
                    }
                    continue;
                }
                let tid = get(r, "ID");
                if skin && matches!(key, "MakeUpAtlas" | "TattooAtlas") && tid != ZERO {
                    params[2].insert(key.to_string(), tid.to_owned());
                    continue;
                }
                let map = match key {
                    "ColorsMask" if eye => 2,
                    "RegionMask" if eye => 3,
                    "ID_Depth_Root_Alpha_MSKA" if shader.contains("char_hair") => {
                        let mask = match hair_masks.entry(tid) {
                            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                            std::collections::btree_map::Entry::Vacant(e) => {
                                e.insert(Arc::new(texture::load(c, tid)?))
                            }
                        };
                        part.hair_mask = Some(Arc::clone(mask));
                        code = 4;
                        continue;
                    }
                    "basecolor" | "BaseColor" | "BaseColorMap" | "Diffuse" | "Albedo"
                    | "BaseColor_NonSkin"
                        if code == 8 =>
                    {
                        8
                    }
                    "ID_Depth_Root_Alpha_MSKA" if lashes => 11,
                    _ => continue,
                };
                if input.maps[map].is_none() {
                    input.maps[map] = Some(Arc::new(texture::load(c, tid)?));
                }
            }
            if code == 4 {
                if part.hair_mask.is_none() {
                    return Err(format!("missing hair mask for {group} ({shader})").into());
                }
                for f in &mut part.faces {
                    f.1 = code;
                }
                strands.push(part);
            } else {
                append(&mut object, part, code);
            }
        }
        if !object.faces.is_empty() {
            input.objects.push(object);
        }
        input.objects.extend(strands);
    }
    Ok(params.into_iter().flatten().collect())
}

fn accessories(c: &Assets, input: &mut Input, world: &Skin, m: &V) -> R<()> {
    let mut materials = BTreeMap::new();
    for row in m["slots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["SlotName"] == "Piercing")
    {
        let id = row["VisualResource"]
            .as_str()
            .ok_or("missing piercing visual")?;
        if id == ZERO {
            continue;
        }
        let name = row["BoneName"]
            .as_str()
            .ok_or("missing piercing attachment")?;
        let bone = *world
            .get(name)
            .ok_or_else(|| format!("missing attachment {name}"))?;
        let item = resource(c, id)?;
        let path = get(&item.a, "SourceFile");
        let parts = gr2::parse(c, &c.read(path)?.1, world, Some(bone), None)
            .map_err(|e| format!("{path}: {e}"))?;
        let single = parts.len() == 1;
        for (i, group, mut obj) in parts {
            let mid = binding(item, &group, i, single)?;
            let code = match materials.entry(mid) {
                std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    *e.insert(material(c, input, resource(c, mid)?, "", None)?)
                }
            };
            for f in &mut obj.faces {
                f.1 = code;
            }
            input.objects.push(obj);
        }
    }
    Ok(())
}

fn material(
    c: &Assets,
    input: &mut Input,
    mat: &Item,
    dye: &str,
    defaults: Option<&A>,
) -> R<usize> {
    let shader = get(&mat.a, "SourceFile").to_ascii_lowercase();
    let source = if shader.ends_with("/char_arm_fur_hairshading.lsf") {
        tint::Source::Fur
    } else {
        let (_, vt) = mat
            .rows
            .iter()
            .find(|(t, r)| {
                t == "VirtualTextureParameters" && matches!(get(r, "Enabled"), "1" | "true")
            })
            .ok_or_else(|| format!("no virtual texture for {}", get(&mat.a, "Name")))?;
        let gt = get(&resource(c, get(vt, "ID"))?.a, "GTexFileName");
        let layers = tiles::extract(c, gt)?;
        tint::Source::Virtual {
            layers,
            cutout: shader.contains("_alphatest_"),
        }
    };
    let code = render::GARMENT + input.garments.len();
    input
        .garments
        .push(tint::apply(c, mat, dye, defaults, source)?);
    Ok(code)
}

// The green byte of DiffuseColor0 names disjoint regions on body meshes.
fn hide_body_regions(
    item: &Item,
    channels: &BTreeMap<String, u8>,
    hidden: &mut [bool; 256],
) -> R<()> {
    for (tag, row) in &item.rows {
        if tag != "VertexColorMaskSlots" {
            continue;
        }
        let name = get(row, "Object");
        let channel = channels
            .get(name)
            .ok_or_else(|| format!("missing body mask channel {name}"))?;
        hidden[*channel as usize] = true;
    }
    Ok(())
}

#[test]
fn leggings_only_outfit_preserves_the_shoulder_layer() {
    let mut item = Item {
        a: A::from([("SourceFile".into(), "DGB_F_CLT_Pants_C.GR2".into())]),
        rows: vec![],
        bank: String::new(),
    };
    let mut mask = [false; 256];
    let channels = BTreeMap::from([
        ("Thighs".into(), 185),
        ("Torso".into(), 50),
        ("Shoulders".into(), 30),
        ("decolletage_02".into(), 130),
    ]);
    let region = |name: &str| {
        (
            "VertexColorMaskSlots".to_owned(),
            A::from([("Object".to_owned(), name.to_owned())]),
        )
    };
    item.rows.push(region("Thighs"));
    hide_body_regions(&item, &channels, &mut mask).unwrap();
    assert!(mask[185] && !mask[30] && !mask[50]);
    item.rows = vec![region("Torso"), region("decolletage_02")];
    hide_body_regions(&item, &channels, &mut mask).unwrap();
    assert!(mask[50] && mask[130] && !mask[30] && !mask[110]);
    item.rows.push(region("Shoulders"));
    hide_body_regions(&item, &channels, &mut mask).unwrap();
    assert!(mask[30] && mask[185]);
}

fn clothing(c: &Assets, input: &mut Input, skin: &Skin, m: &V) -> R<()> {
    let camp = super::cache::camp_clothing(m)?;
    let mut template = m["template"].as_str().ok_or("missing visual template")?;
    let mut history = BTreeSet::new();
    let race = loop {
        if !history.insert(template) || history.len() > 64 {
            return Err("character template cycle".into());
        }
        let a = &c
            .root(template)
            .ok_or_else(|| format!("missing character root {template}"))?
            .0;
        if let Some(race) = a.get("EquipmentRace").filter(|r| r.as_str() != ZERO) {
            break race;
        }
        template = a
            .get("TemplateName")
            .filter(|r| r.as_str() != ZERO)
            .or_else(|| a.get("ParentTemplateId"))
            .ok_or_else(|| format!("no equipment race for {template}"))?;
    };
    let mut slots = BTreeSet::new();
    let mut hidden = [false; 256];
    let channels = super::bank::Catalog::mask_channels(
        &c.read("Mods/Shared/EquipmentSettings/VisualSlots.lsx")?.1,
    )?;
    for layer in m["gear"].as_array().ok_or("equipment unavailable")? {
        let slot = layer["slot"].as_u64().ok_or("unknown slot")?;
        if !super::cache::visible(layer, camp)? {
            continue;
        }
        if !slots.insert(slot) {
            return Err("ambiguous equipment".into());
        }
        let mut template = layer["visual_template"]
            .as_str()
            .filter(|s| !s.is_empty() && *s != ZERO)
            .or_else(|| layer["template"].as_str())
            .ok_or("missing template")?;
        let mut chain = vec![];
        let mut defaults = None;
        let mut materials = BTreeMap::new();
        while let Some((a, v)) = c.root(template) {
            if chain.len() >= 64 {
                return Err("equipment inheritance cycle".into());
            }
            chain.push(v);
            if defaults.is_none()
                && a.keys().any(|k| {
                    k.starts_with("colour.")
                        || matches!(k.as_str(), "forced_colour" | "default_colour")
                })
            {
                defaults = Some(a);
            }
            template = get(a, "ParentTemplateId");
        }
        // A more specific shape wins even when its visual comes from a parent template.
        let mut shape = race;
        let mut seen = BTreeSet::new();
        let candidates = loop {
            if !seen.insert(shape) {
                return Err("equipment race cycle".into());
            }
            if let Some(ids) = chain.iter().find_map(|map| map.get(shape)) {
                break ids;
            }
            shape = &c
                .setting(shape)
                .ok_or_else(|| format!("missing equipment for {}", layer["template"]))?
                .1;
        };
        let before = input.objects.len();
        for id in candidates {
            let item = resource(c, id)?;
            hide_body_regions(item, &channels, &mut hidden)?;
            let parts = mesh(c, item, skin)?;
            let single = parts.len() == 1;
            for (i, group, mut obj) in parts {
                let mid = binding(item, &group, i, single)?;
                let mat = resource(c, mid)?;
                let dye = layer["dye"].as_str().unwrap_or_default();
                let code = if let Some(code) = materials.get(mid) {
                    *code
                } else {
                    let shader = get(&mat.a, "SourceFile").to_ascii_lowercase();
                    // Cloth simulation proxies can accompany a fully textured mesh.
                    // A Cloth group with its own material is still visible geometry.
                    if group.contains("_Cloth_")
                        && shader.ends_with("/engine_default_mesh_lit_opaque.lsf")
                    {
                        continue;
                    }
                    let code = material(c, input, mat, dye, defaults)?;
                    materials.insert(mid, code);
                    code
                };
                for f in &mut obj.faces {
                    f.1 = code;
                }
                input.objects.push(obj);
            }
        }
        if before == input.objects.len() {
            return Err(format!(
                "empty equipment visual for {} ({shape}): {candidates:?}",
                layer["template"]
            )
            .into());
        }
    }
    if slots.contains(&if camp { 17 } else { 1 })
        && let Some(id) = m["body_set"]
            .as_str()
            .filter(|s| !s.is_empty() && *s != ZERO)
    {
        let item = resource(c, id)?;
        let path = get(&item.a, "SourceFile");
        let mask =
            matches!(get(&item.a, "SupportsVertexColorMask"), "1" | "true").then_some(&hidden);
        let parts = gr2::parse(c, &c.read(path)?.1, skin, None, mask)
            .map_err(|e| format!("{path}: {e}"))?;
        // Masking may have removed entire groups before binding.
        let single = mask.is_none() && parts.len() == 1;
        for (i, group, mut obj) in parts {
            let mat = resource(c, binding(item, &group, i, single)?)?;
            // Cinematic skin materials can carry the same pigment maps
            // directly instead of using the standard body virtual texture.
            if !get(&mat.a, "SourceFile")
                .to_ascii_lowercase()
                .contains("skin_body")
                && !mat.rows.iter().any(|(tag, row)| {
                    tag == "Texture2DParameters" && get(row, "ParameterName") == "HMVY"
                })
            {
                continue;
            }
            let mut maps = Default::default();
            skin_maps(c, mat, &mut maps)?;
            obj.skin_maps = Some(maps);
            for f in &mut obj.faces {
                f.1 = 6;
            }
            input.objects.push(obj);
        }
    }
    Ok(())
}
pub fn build(
    c: &Assets,
    stage: &Stage,
    m: &V,
    check: &dyn Fn() -> std::io::Result<()>,
) -> R<Input> {
    check()?;
    let mut input = stage.setup(m["scene"].as_str().ok_or("missing stage")?)?;
    let (skin, world, remapped) = pose::skin(
        c,
        m["body"].as_str().ok_or("missing body")?,
        m["head"].as_str().ok_or("missing head")?,
        m["hair"].as_str().filter(|s| !s.is_empty()).unwrap_or(ZERO),
        m["beard"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(ZERO),
    )?;
    check()?;
    let params = face(c, &mut input, &skin, &remapped, m)?;
    check()?;
    render::paint(&mut input, c, m, &params)?;
    check()?;
    accessories(c, &mut input, &world, m)?;
    input.head_parts = input.objects.len();
    check()?;
    clothing(c, &mut input, &skin, m)?;
    Ok(input)
}
