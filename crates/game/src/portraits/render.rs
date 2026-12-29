//! Software portraits. Game-stage coordinates are in metres, with the
//! camera looking down +Z. Keep alpha straight outside filtering operations.
use image::{Rgba, RgbaImage};
use std::sync::Arc;

mod layout;
mod paint;
mod raster;
#[cfg(test)]
mod tests;
pub(super) use layout::{Portrait, compose};
pub(super) use paint::paint;
use raster::draw;
type V = [f32; 3];
fn unit(a: V) -> V {
    let s = dot(a, a).max(1e-9).sqrt();
    a.map(|v| v / s)
}
fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn add(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] + b[i])
}
fn mul(a: V, s: f32) -> V {
    a.map(|x| x * s)
}
fn sub(a: V, b: V) -> V {
    add(a, mul(b, -1.))
}
fn cross([x, y, z]: V, [u, v, w]: V) -> V {
    [y * w - z * v, z * u - x * w, x * v - y * u]
}

pub(super) type SkinMaps = [Option<Arc<RgbaImage>>; 32];
#[derive(Default)]
pub(super) struct Mesh {
    pub skin_maps: Option<SkinMaps>,
    pub hair_mask: Option<Arc<RgbaImage>>,
    pub p: Vec<V>,
    pub n: Vec<V>,
    pub tangent: Vec<[f32; 4]>,
    pub uv: Vec<[f32; 2]>,
    // TEXCOORD1.xy and COLOR0.g on meshes with both streams.
    pub fur_uv: Vec<V>,
    pub faces: Vec<([usize; 3], usize)>,
}

pub(super) struct Light {
    pub position: V,
    pub rgb: V,
    pub intensity: f32,
    pub key: bool,
    pub rim: bool,
}

// Garment IDs index complete material sets independently of face atlas slots.
pub(super) const GARMENT: usize = 13;
pub(super) struct Garment {
    pub subsurface: bool,
    pub layers: [RgbaImage; 3],
    pub fur: Option<Fur>,
    pub cutout: bool,
    pub glow: Option<(RgbaImage, V)>,
}

pub(super) struct Fur {
    pub palette: [V; 3],
    pub secondary: V,
    pub secondary_weight: f32,
    pub color_id: f32,
    pub depth: f32,
    pub roughness: f32,
    pub roughness_id: f32,
    pub soften_max: f32,
    pub soften_min: f32,
    pub fresnel: f32,
}

#[derive(Default)]
pub(super) struct Input {
    /// Posed head first, then attachments in stage space.
    pub objects: Vec<Mesh>,
    pub head_parts: usize,
    pub maps: [Option<Arc<RgbaImage>>; 32],
    pub garments: Vec<Garment>,
    pub hair: V,
    pub scalp: V,
    pub glow: f32,
    pub highlight: V,
    pub highlight_amount: f32,
    pub camera: V,
    pub fov: f32,
    pub lights: Vec<Light>,
    pub paint: Option<paint::Paint>,
}

/// Semantic group tags used on character meshes. Hair shader and equipment
/// bindings can select different texture sets on the same visual.
pub(super) fn material(group: &str, slot: &str) -> usize {
    let tag = group.to_ascii_lowercase();
    if slot == "horns" || tag.contains("horns") {
        8
    } else if tag.contains("eyestone") {
        9
    } else if tag.contains("accessories") {
        7
    } else if matches!(slot, "hair" | "beard") {
        4
    } else if tag.contains("eyelashes") {
        11
    } else if tag.contains("eyeshadow") {
        12
    } else if tag.contains("tearline") {
        0
    } else if tag.contains("eyes") {
        2
    } else if tag.contains("mouth") {
        3
    } else if tag.contains("scalp") {
        5
    } else {
        1
    }
}

struct Source {
    dir: V,
    rgb: V,
    power: f32,
    key: bool,
    rim: bool,
}
struct Scene {
    actor: Input,
    paint: paint::Paint,
    lights: Vec<Source>,
    eyes: [V; 2],
    origin: V,
}

fn check(input: &Input) -> Result<(), String> {
    if input.objects.is_empty()
        || input
            .maps
            .iter()
            .flatten()
            .any(|t| t.width() == 0 || t.height() == 0)
    {
        return Err("missing portrait geometry or empty texture".into());
    }
    if !(1.0..160.).contains(&input.fov)
        || !input.camera.iter().all(|x| x.is_finite())
        || input.lights.len() > 24
        || input.lights.iter().any(|l| {
            !l.position.iter().chain(&l.rgb).all(|x| x.is_finite())
                || !l.intensity.is_finite()
                || l.intensity < 0.
        })
    {
        return Err("invalid portrait stage".into());
    }
    for m in &input.objects {
        if m.n.len() != m.p.len()
            || m.p.len() != m.uv.len()
            || (!m.tangent.is_empty() && m.tangent.len() != m.p.len())
            || m.p
                .iter()
                .chain(&m.n)
                .flatten()
                .chain(m.uv.iter().flatten())
                .chain(m.tangent.iter().flatten())
                .any(|x| !x.is_finite())
        {
            return Err("invalid portrait vertices".into());
        }
        let mut fur = false;
        for &(indices, id) in &m.faces {
            if (id == 6 && m.skin_maps.is_none()) || indices.iter().any(|i| *i >= m.p.len()) {
                return Err("invalid face binding".into());
            }
            if id == 4
                && m.hair_mask
                    .as_ref()
                    .is_none_or(|t| t.width() == 0 || t.height() == 0)
            {
                return Err("missing hair mask".into());
            }
            if matches!(id, 1 | 2 | 8 | 11) && input.maps[id].is_none() {
                return Err(format!("missing portrait texture {id}"));
            }
            if id >= GARMENT {
                let g = input
                    .garments
                    .get(id - GARMENT)
                    .ok_or_else(|| format!("incomplete garment material {id}"))?;
                fur |= g.fur.is_some();
            }
        }
        if fur && (m.fur_uv.len() != m.p.len() || m.fur_uv.iter().flatten().any(|v| !v.is_finite()))
        {
            return Err("missing or invalid fur coordinates".into());
        }
    }
    if input
        .garments
        .iter()
        .flat_map(|g| g.layers.iter().chain(g.glow.iter().map(|(map, _)| map)))
        .any(|map| map.width() == 0 || map.height() == 0)
    {
        return Err("empty garment texture".into());
    }
    Ok(())
}

// Find the centres of the two eye meshes without assuming a race or height.
fn centers(head: &Mesh) -> Result<[V; 2], String> {
    let mut eyes = [[0.; 3]; 2];
    let mut mid = 0.;
    let range = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
    for pass in 0..=6 {
        let mut bounds = [range; 2];
        for &(face, mat) in &head.faces {
            if !matches!(mat, 2 | 9) {
                continue;
            }
            for p in face.map(|i| head.p[i]) {
                let b = &mut bounds[usize::from(pass > 0 && p[0] > mid)];
                for j in 0..3 {
                    b[0][j] = b[0][j].min(p[j]);
                    b[1][j] = b[1][j].max(p[j]);
                }
            }
        }
        eyes = bounds.map(|[lo, hi]| mul(add(lo, hi), 0.5));
        mid = if pass == 0 {
            eyes[0][0]
        } else {
            (eyes[0][0] + eyes[1][0]) * 0.5
        };
        if !mid.is_finite() {
            return Err("missing eye geometry".into());
        }
    }
    Ok(eyes)
}

pub(super) fn portrait(mut input: Input) -> Result<Portrait, String> {
    check(&input)?;
    let eyes = centers(&input.objects[0])?;
    let origin = mul(add(eyes[0], eyes[1]), 0.5);
    if origin[2] - input.camera[2] < 0.05 {
        return Err("face behind portrait camera".into());
    }
    for m in &mut input.objects {
        for p in &mut m.p {
            *p = sub(*p, origin)
        }
    }
    let eyes = eyes.map(|p| sub(p, origin));
    let key = input
        .lights
        .iter()
        .filter(|l| l.key)
        .map(|l| l.intensity)
        .reduce(f32::max)
        .filter(|k| *k > 0.)
        .ok_or("missing portrait key light")?;
    // Approximate exposure relative to the strongest key. Keep all stage
    // colours, including coloured rims, independent of character identity.
    let lights = input
        .lights
        .drain(..)
        .filter(|l| l.intensity > 0.)
        .map(|l| {
            let energy = (l.intensity / key).sqrt().min(3.);
            let mut dir = sub(l.position, origin);
            // The point source approximation overstates nearby falloff.
            // Keep a finite distance for key lights close to the face.
            if l.key && dot(dir, dir) < 1.0 {
                dir = unit(dir);
            }
            let power = energy
                * if l.rim {
                    1.1
                } else if l.key {
                    1.18
                } else {
                    0.94
                };
            Source {
                dir,
                // Shading multiplies display-encoded pigments. Encode the
                // stage colour once, leaving power and attenuation linear.
                rgb: l.rgb.map(|v| v.max(0.).powf(1. / 2.2)),
                power,
                key: l.key,
                rim: l.rim,
            }
        })
        .collect();
    let scene = Scene {
        paint: input.paint.take().ok_or("missing portrait materials")?,
        actor: input,
        lights,
        eyes,
        origin,
    };
    let (image, [center, skull, eye_y]) = draw(&scene)?;
    if !(0.0..image.width() as f32).contains(&center)
        || !(0.0..eye_y).contains(&skull)
        || eye_y >= image.height() as f32
        || !image.pixels().any(|p| p[3] > 0)
    {
        return Err("portrait outside frame".into());
    }
    Ok(Portrait {
        image,
        center,
        eye_y,
    })
}
