//! Resolve material parameters before shading. Textures stay in their native
//! UV space. Only visible samples incur pigment and cosmetic calculations.
use super::super::{A, Assets, texture::dds};
use super::{Input, V, raster::filtered as tex};
use image::RgbaImage;
use serde_json::Value;
use std::sync::Arc;

type Maps = super::SkinMaps;
const NIL: &str = "00000000-0000-0000-0000-000000000000";
const SHARED: &str = "Generated/Public/Shared/Assets/Characters/_Models/_SharedAssets";

fn vector<const N: usize>(s: &str) -> Option<[f32; N]> {
    let mut parts = s
        .trim_start_matches("type13 [")
        .trim_end_matches(']')
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|s| !s.is_empty());
    let mut v = [0.; N];
    for x in &mut v {
        *x = parts
            .next()?
            .parse::<f32>()
            .ok()
            .filter(|x| x.is_finite())?;
    }
    parts.next().is_none().then_some(v)
}
fn color(a: &A, k: &str) -> Option<V> {
    vector(a.get(k)?)
}
fn number(a: &A, k: &str, d: f32) -> f32 {
    a.get(k)
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(d)
}
fn mix(a: f32, b: f32, w: f32) -> f32 {
    a + (b - a) * w.clamp(0., 1.)
}
fn gamma(t: f32) -> f32 {
    255. * t.clamp(0., 1.).powf(1. / 2.2)
}
fn srgb(t: f32) -> f32 {
    255. * if t <= 0.0031308 {
        12.92 * t
    } else {
        1.055 * t.powf(1. / 2.4) - 0.055
    }
}
fn sample(m: &Maps, i: usize, u: f32, v: f32) -> [f32; 4] {
    m[i].as_ref()
        .map_or([0.; 4], |t| tex(t, u, v).map(|x| x as f32 / 255.))
}
fn read(c: &Assets, path: &str) -> Result<Arc<RgbaImage>, String> {
    let (_, b) = c.read(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(Arc::new(dds(&b)?))
}

fn preset(c: &Assets, id: &str, a: &mut A) -> Result<(), String> {
    if id == NIL {
        return Ok(());
    }
    let id = c
        .choice(id)
        .and_then(|r| r.get("MaterialPresetUUID"))
        .map_or(id, String::as_str);
    let item = c
        .item(id)
        .ok_or_else(|| format!("missing material preset {id}"))?;
    for (tag, row) in &item.rows {
        if tag == "Texture2DParameters" || row.get("Enabled").is_some_and(|v| v == "0") {
            continue;
        }
        if let (Some(k), Some(v)) = (
            row.get("Parameter").or_else(|| row.get("ParameterName")),
            row.get("Value"),
        ) {
            a.insert(k.clone(), v.clone());
        }
    }
    Ok(())
}

fn parameters(c: &Assets, s: &Value, defaults: &A) -> Result<A, String> {
    let mut a = defaults.clone();
    if let Some(values) = s["effective"].as_object() {
        for (k, v) in values {
            if let Some(v) = v.as_str() {
                a.insert(k.clone(), v.to_owned());
            }
        }
    }
    for id in s["presets"].as_array().into_iter().flatten() {
        preset(
            c,
            id.as_str()
                .or_else(|| id["id"].as_str())
                .ok_or("missing preset UUID")?,
            &mut a,
        )?;
    }
    // Persistent script material overrides supersede the original palette.
    let mut changed = A::new();
    for id in s["script"].as_array().into_iter().flatten() {
        let id = id.as_str().ok_or("invalid script material override")?;
        let refs = c
            .choice(id)
            .and_then(|r| r.get("_params"))
            .ok_or_else(|| format!("missing script material override {id}"))?;
        for key in refs.split_whitespace() {
            let param = c
                .choice(key)
                .ok_or_else(|| format!("missing override parameter {key}"))?;
            let k = param.get("ParameterName").ok_or("unnamed override")?;
            let value = param
                .get("ParameterValue")
                .ok_or("missing override value")?
                .replace(';', " ");
            if changed
                .insert(k.clone(), value.clone())
                .is_some_and(|v| v != value)
            {
                return Err(format!("ambiguous override for {k}"));
            }
        }
    }
    a.extend(changed);
    Ok(a)
}

struct Iris {
    white: V,
    blood: V,
    primary: V,
    secondary: V,
    glow: V,
    red: f32,
    strength: f32,
    edge: f32,
}
impl Iris {
    fn new(a: &A) -> Result<Self, String> {
        let primary = color(a, "Eyes_IrisColour").ok_or("missing iris pigment")?;
        let glow = color(a, "Eyes_GlowColour")
            .unwrap_or_default()
            .map(|v| v * number(a, "GlowBrightness", 0.) / 15.);
        Ok(Self {
            white: color(a, "Eyes_ScleraColour").ok_or("missing sclera pigment")?,
            blood: color(a, "Eyes_BloodColour").unwrap_or_default(),
            primary,
            secondary: color(a, "Eyes_IrisSecondaryColour").unwrap_or(primary),
            glow,
            red: number(a, "Redness", 1.),
            strength: number(a, "SecondaryColourIntensity", 1.),
            edge: number(a, "IrisEdgeStrength", 1.),
        })
    }
    fn shade(&self, [vein, detail, rim, flare]: [f32; 4], [ao, region, pupil, _]: [f32; 4]) -> V {
        [0, 1, 2].map(|j| {
            let sclera =
                self.white[j] * (0.4 + 0.85 * vein) + self.blood[j] * 0.2 * self.red * (1. - vein);
            let iris = mix(self.primary[j], self.secondary[j], flare * self.strength)
                * (0.24 + 1.36 * detail)
                * (1. - self.edge * rim)
                + self.glow[j] * (detail * 0.8 + flare * 0.25);
            gamma(mix(0.002, mix(iris, sclera, region), pupil) * (0.5 + 0.5 * ao))
        })
    }
}

fn eyes(c: &Assets, s: &Value, a: &A, m: &mut Maps) -> Result<[Iris; 2], String> {
    let mut left = a.clone();
    let mut right = a.clone();
    for (side, attrs) in [("left_eye", &mut left), ("right_eye", &mut right)] {
        if let Some(id) = s["colors"][side]["preset"].as_str() {
            preset(c, id, attrs)?
        }
    }
    if number(a, "Ersatz", 0.) > 0. {
        // The operation changes the character's right eye only. Both eyes
        // may share UVs, so choose by geometry and use the material's masks.
        let mut choices = c
            .named("EYES_VoloErsatz")
            .filter(|i| i.rows.iter().any(|(k, _)| k == "Texture2DParameters"));
        let item = choices.next().ok_or("missing prosthetic eye material")?;
        if choices.next().is_some() {
            return Err("ambiguous prosthetic eye material".into());
        }
        right.clear();
        for (kind, row) in &item.rows {
            let Some(k) = row.get("ParameterName") else {
                continue;
            };
            if kind == "Texture2DParameters" {
                let slot = match k.as_str() {
                    "ColorsMask" => 25,
                    "RegionMask" => 26,
                    _ => continue,
                };
                let path = row
                    .get("ID")
                    .and_then(|id| c.item(id))
                    .and_then(|t| t.a.get("SourceFile"))
                    .ok_or("missing prosthetic eye mask")?;
                m[slot] = Some(read(c, path)?);
            } else if let Some(v) = row.get("Value") {
                right.insert(k.clone(), v.clone());
            }
        }
        if m[25].is_none() || m[26].is_none() {
            return Err("incomplete prosthetic eye".into());
        }
    }
    Ok([Iris::new(&left)?, Iris::new(&right)?])
}

#[derive(Default)]
struct Pigment {
    color: V,
    amount: f32,
    tile: u32,
    channel: usize,
}
fn tile(a: &A, k: &str, count: u32) -> Result<u32, String> {
    let id = number(a, k, -1.);
    if id.fract() != 0. || id < 0. || id >= count as f32 {
        return Err(format!("invalid {k}"));
    }
    Ok(id as u32)
}
fn cosmetics(c: &Assets, s: &Value, a: &A, m: &mut Maps) -> Result<[Pigment; 3], String> {
    let mut layers: [Pigment; 3] = Default::default();
    layers[0].amount = number(a, "LipsMakeupIntensity", 0.);
    layers[0].color = color(a, "Lips_Makeup_Color")
        .or_else(|| color(a, "LipsMakeupColor"))
        .unwrap_or_default();
    // Origin skin presets can supply ink without a separate creation choice.
    // An explicit choice below can replace or disable the preset.
    let intensity = number(a, "TattooIntensity", 0.);
    if intensity > 0.
        && a.contains_key("TattooAtlas")
        && let Some(ink) = color(a, "TattooColor")
    {
        layers[1].amount = intensity;
        layers[1].color = ink;
        layers[1].tile = tile(a, "TattooIndex", 16)?;
    }
    layers[2].amount = number(a, "MakeupIntensity", 0.);
    layers[2].color = color(a, "MakeupColor").unwrap_or_default();
    if layers[2].amount > 0. {
        layers[2].tile = tile(a, "MakeUpIndex", 16)?
    }
    for row in s["materials"].as_array().into_iter().flatten() {
        let i = match row["slot"].as_str() {
            Some("LipsMakeup") => 0,
            Some("Tattoo") => 1,
            Some("Makeup") => 2,
            _ => continue,
        };
        let id = row["preset"].as_str().ok_or("missing cosmetic preset")?;
        let amount = row["values"][0]
            .as_f64()
            .ok_or("missing cosmetic strength")? as f32;
        if amount <= 0. || id == NIL {
            layers[i] = Pigment::default();
            continue;
        }
        let mut config = A::new();
        preset(c, id, &mut config)?;
        let key = row["secondary"].as_str().ok_or("missing cosmetic colour")?;
        let hex = c
            .choice(key)
            .and_then(|r| r.get("Color"))
            .and_then(|x| x.strip_prefix('#'))
            .filter(|x| x.len() == 8)
            .ok_or_else(|| format!("missing ColorDefinitions entry {key}"))?;
        let [op, r, g, b] = u32::from_str_radix(hex, 16)
            .map_err(|e| e.to_string())?
            .to_be_bytes();
        let p = &mut layers[i];
        p.color = [r, g, b].map(|x| (x as f32 / 255.).powf(2.2));
        p.amount = amount * op as f32 / 255.;
        if i == 1 {
            p.tile = tile(&config, "TattooIndex", 16)?;
            let w = vector::<4>(
                config
                    .get("TattooIntensity")
                    .ok_or("missing tattoo vector")?,
            )
            .ok_or("invalid tattoo vector")?;
            if w.iter().filter(|v| **v > 0.).count() != 1 {
                return Err("unsupported tattoo channels".into());
            }
            p.channel = w[..3]
                .iter()
                .position(|v| *v > 0.)
                .ok_or("unsupported tattoo channel")?;
            p.amount *= w[p.channel];
        } else if i == 2 {
            p.tile = tile(&config, "MakeUpIndex", 16)?
        }
    }
    // Avoid a full atlas decode when this material layer is disabled.
    // An explicit binding must resolve in this generation.
    for (i, key, name) in [
        (1, "TattooAtlas", "Tattoo_A_MSK1"),
        (2, "MakeUpAtlas", "Makeup_A_MSK2"),
    ] {
        if layers[i].amount > 0. && m[29 + i].is_none() {
            let shared = format!("{SHARED}/SHARED_Atlas/Resources/Skin_Atlas_Head_SHR_{name}.DDS");
            let path = if let Some(id) = a.get(key) {
                c.item(id)
                    .and_then(|r| r.a.get("SourceFile"))
                    .ok_or_else(|| format!("missing {key} {id}"))?
            } else {
                &shared
            };
            let bytes = c.read(path).map_err(|e| e.to_string())?.1;
            m[29 + i] = Some(Arc::new(super::super::texture::atlas(
                &bytes,
                layers[i].tile,
            )?));
        }
    }
    Ok(layers)
}

pub(in super::super) struct Paint {
    lip_roughness: f32,
    eye: [Iris; 2],
    lash_power: f32,
    layers: [Pigment; 3],
    scar: Option<u32>,
    pigment: Pigments,
    scales: Option<Scales>,
    brow: V,
}
struct Scales {
    scales: Pigments,
    accent: Pigments,
    weight: f32,
    tint: [V; 2],
    intensity: [f32; 2],
    metal: [f32; 3],
}
struct Pigments {
    pigment: [V; 4],
    amounts: [f32; 5],
    threshold: f32,
    multiplier: f32,
}
impl Pigments {
    fn blend(&self, other: &Self, w: f32) -> Self {
        Self {
            pigment: std::array::from_fn(|i| {
                std::array::from_fn(|j| mix(self.pigment[i][j], other.pigment[i][j], w))
            }),
            amounts: std::array::from_fn(|i| mix(self.amounts[i], other.amounts[i], w)),
            threshold: mix(self.threshold, other.threshold, w),
            multiplier: mix(self.multiplier, other.multiplier, w),
        }
    }
    fn read(a: &A, prefix: &str) -> Result<Self, String> {
        let key = |s: &str| format!("{prefix}{s}");
        Ok(Self {
            threshold: number(a, &key("MelaninDarkThreshold"), 0.9),
            multiplier: number(a, &key("MelaninDarkMultiplier"), 2.),
            pigment: [
                color(a, &key("HemoglobinColor")).ok_or("missing hemoglobin pigment")?,
                color(a, &key("MelaninColor")).ok_or("missing melanin pigment")?,
                color(a, &key("VeinColor")).unwrap_or_default(),
                color(a, &key("YellowingColor")).unwrap_or([1.; 3]),
            ],
            amounts: [
                "HemoglobinAmount",
                "MelaninAmount",
                "MelaninRemovalAmount",
                "VeinAmount",
                "YellowingAmount",
            ]
            .map(|k| number(a, &key(k), 0.)),
        })
    }
}

fn eye_masks(c: &Assets, params: &A, m: &mut Maps) -> Result<(), String> {
    if m[2].is_some() && m[3].is_some() {
        return Ok(());
    }
    // An instance may have both mask overrides disabled. In that case
    // the shader's texture parameters supply the base bindings.
    let shader = params.get("EyeShader").ok_or("missing eye shader")?;
    let (_, bytes) = c.read(shader).map_err(|e| e.to_string())?;
    let rows = gatekit_packages::lsf::decode_stock_bank(&bytes).map_err(|e| e.to_string())?;
    for (i, name) in [(2, "ColorsMask"), (3, "RegionMask")] {
        if m[i].is_some() {
            continue;
        }
        let mut ids = rows
            .iter()
            .filter(|r| {
                r.name == "Texture2DParameters"
                    && r.attrs.get("ParameterName").is_some_and(|n| n == name)
            })
            .filter_map(|r| r.attrs.get("ID"));
        let id = ids.next().ok_or_else(|| format!("no default {name}"))?;
        if ids.any(|v| v != id) {
            return Err(format!("conflicting {name} in eye shader"));
        }
        let path = c
            .item(id)
            .and_then(|v| v.a.get("SourceFile"))
            .ok_or_else(|| format!("missing eye texture {id}"))?;
        m[i] = Some(read(c, path)?);
    }
    Ok(())
}

pub(in super::super) fn paint(
    input: &mut Input,
    c: &Assets,
    s: &Value,
    params: &A,
) -> Result<(), String> {
    let a = parameters(c, s, params)?;
    let m = &mut input.maps;
    eye_masks(c, params, m)?;
    let scaled = a.contains_key("sc_MelaninColor") && a.contains_key("sk_MelaninColor");
    for id in [1, 2, 3, 5, 6, 11, 12] {
        if id == 12 && !scaled && number(&a, "MelaninRemovalAmount", 0.) == 0. {
            continue;
        }
        if m[id].is_none() {
            return Err(format!("missing head texture {id}"));
        }
    }
    let eye = eyes(c, s, &a, m)?;
    let layers = cosmetics(c, s, &a, m)?;
    let scar = if s["materials"].as_array().into_iter().flatten().any(|r| {
        r["slot"] == "Scar"
            && r["preset"] != NIL
            && r["values"][0].as_f64().unwrap_or_default() > 0.
    }) {
        if m[29].is_none() {
            m[29] = Some(read(
                c,
                &format!("{SHARED}/SHARED_Skin/Resources/SKIN_Shared_Scars_MSK.DDS"),
            )?);
        }
        Some(tile(&a, "ScarIndex", 10)?)
    } else {
        None
    };
    input.hair = color(&a, "Hair_Color")
        .or_else(|| color(&a, "Hair_Scalp_Color"))
        .or_else(|| {
            (!input
                .objects
                .iter()
                .any(|mesh| mesh.faces.iter().any(|f| matches!(f.1, 4 | 5))))
            .then_some([0.; 3])
        })
        .ok_or("missing hair pigment")?
        .map(srgb);
    input.scalp = color(&a, "Hair_Scalp_Color").map_or(input.hair, |v| v.map(srgb));
    input.highlight = color(&a, "Highlight_Color").unwrap_or_default().map(gamma);
    input.highlight_amount = number(&a, "Highlight_Intensity", 0.);
    input.glow = number(&a, "GlowBrightness", 0.);
    input.paint = Some(Paint {
        lip_roughness: number(&a, "LipsMakeupRoughness", 1.).clamp(0., 1.),
        eye,
        layers,
        scar,
        lash_power: 2. * (1. - number(&a, "LashesAlphaIntensity", 0.6)).max(0.),
        brow: color(&a, "Eyebrow_Color").unwrap_or([0.074, 0.038, 0.022]),
        pigment: Pigments::read(&a, if scaled { "sk_" } else { "" })?,
        scales: if scaled {
            Some(Scales {
                scales: Pigments::read(&a, "sc_")?,
                accent: Pigments::read(&a, "acc_")?,
                weight: number(&a, "NonSkin_Weight", 1.),
                tint: ["Accent_G", "Accent_B"].map(|k| color(&a, k).unwrap_or_default()),
                intensity: ["Accent_G_Intensity", "Accent_B_Intensity"].map(|k| number(&a, k, 0.)),
                metal: ["sc_metalness", "Accent_G_metalness", "Accent_B_metalness"]
                    .map(|k| number(&a, k, 0.)),
            })
        } else {
            None
        },
    });
    Ok(())
}

impl Paint {
    pub(super) fn roughness(&self, m: &Maps, u: f32, v: f32) -> f32 {
        let [curve, brow, lips, _] = sample(m, 5, u, v);
        let rough = mix(1., sample(m, 27, u, v)[0], curve);
        mix(mix(rough, self.lip_roughness, lips), 0.8, brow)
    }
    pub(super) fn metal(&self, m: &Maps, u: f32, v: f32) -> f32 {
        let Some(s) = &self.scales else { return 0. };
        let [_, g, b, _] = sample(m, 13, u, v);
        let metal = sample(m, 12, u, v)[0] * s.metal[0];
        let metal = mix(metal, metal.max(s.metal[1]), g);
        mix(metal, metal.max(s.metal[2]), b).clamp(0., 1.)
    }
    pub(super) fn iris(&self, m: &Maps, u: f32, v: f32, right: bool) -> V {
        let i = if right && m[25].is_some() { 25 } else { 2 };
        self.eye[usize::from(right)].shade(sample(m, i, u, v), sample(m, i + 1, u, v))
    }
    pub(super) fn lashes(&self, p: [u8; 4]) -> f32 {
        let [r, g, _, _] = p.map(|x| x as f32 / 255.);
        ((1. - r) * g + (r * g).max(0.0001).powf(self.lash_power)).min(1.)
    }
    pub(super) fn skin(&self, m: &Maps, u: f32, v: f32) -> V {
        self.surface(m, u, v, true)
    }
    pub(super) fn surface(&self, m: &Maps, u: f32, v: f32, face: bool) -> V {
        let values = sample(m, 1, u, v);
        let [curve, brow, lips, _] = sample(m, 5, u, v);
        let [scale, removal, _, _] = if self.scales.is_some() || self.pigment.amounts[2] != 0. {
            sample(m, 12, u, v)
        } else {
            [0.; 4]
        };
        let shade = |pigment: &Pigments| {
            let [h, melanin, vein, yellow] = values;
            let [mh, mm, mrem, mv, my] = pigment.amounts;
            let [hc, mc, vc, yc] = pigment.pigment;
            let level = |z: f32| 1. - (-z.max(0.).powi(2)).exp();
            let ph = level((h * mh).clamp(0., 1.));
            let dark = 1. - melanin;
            let pm = level(
                (mix(
                    dark.min(pigment.threshold),
                    pigment.multiplier,
                    (dark - pigment.threshold) / (1. - pigment.threshold).max(0.00001),
                ) + mm)
                    * (1. - removal * mrem),
            );
            let base = [0, 1, 2].map(|j| {
                mix(hc[j].max(0.0001).powf(ph), vc[j], vein * mv)
                    * mc[j].max(0.0001).powf(pm)
                    * mix(1., yc[j], yellow * my)
                    * [0.95222, 0.7440979, 0.5952425][j]
            });
            let lum = base[0] * 0.2126 + base[1] * 0.7152 + base[2] * 0.0722;
            base.map(|x| mix(lum, x, 1. - ph * pm))
        };
        let mut out = if let Some(s) = &self.scales {
            // Interpolate the parameters before the nonlinear pigment calculation.
            let [r, g, b, _] = sample(m, 13, u, v);
            let base = shade(
                &self
                    .pigment
                    .blend(&s.scales, scale * s.weight)
                    .blend(&s.accent, r),
            );
            let strength = g * s.intensity[0] + b * s.intensity[1];
            [0, 1, 2].map(|i| mix(base[i], s.tint[0][i] * g + s.tint[1][i] * b, strength))
        } else {
            shade(&self.pigment)
        };
        if !face {
            return out.map(gamma);
        }
        let atlas = |id, idx: u32, cols: u32, rows: u32| {
            sample(
                m,
                id,
                (u.rem_euclid(1.) + (idx % cols) as f32) / cols as f32,
                (v.rem_euclid(1.) + (idx / cols) as f32) / rows as f32,
            )
        };
        if let Some(id) = self.scar {
            let [nx, ny, cut, _] = atlas(29, id, 5, 2);
            for j in 0..3 {
                let tone = ([121., 64., 58.][j] + (nx + ny - 1.) * 245.) / 255.;
                out[j] = mix(
                    out[j],
                    tone.clamp(0., 1.).powf(2.2),
                    (cut * 3.).sqrt() * 0.65,
                );
            }
        }
        // CLEA blue masks the lips. The tattoo channel comes from the
        // preset. Makeup uses red, before the eyebrow pass.
        for (i, p) in self.layers.iter().enumerate() {
            if p.amount <= 0. {
                continue;
            }
            let weight = match i {
                0 => lips,
                1 => atlas(30, p.tile, 4, 4)[p.channel] * curve,
                _ => atlas(31, p.tile, 4, 4)[0],
            } * p.amount;
            for (ch, tint) in out.iter_mut().zip(p.color) {
                *ch = mix(*ch, tint, weight)
            }
        }
        if self.scales.is_some() {
            return out.map(gamma);
        }
        [0, 1, 2].map(|j| gamma(mix(out[j], self.brow[j] * brow, brow)))
    }
}
