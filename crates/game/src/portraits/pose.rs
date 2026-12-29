use super::gr2::{Data, P, bone_count, u};
use super::{Assets, Item, R, ZERO, get};
use glam::{Mat3, Mat4, Quat, Vec3};
use std::collections::BTreeMap;
type Map = BTreeMap<String, Mat4>;
fn f<const N: usize>(b: &[u8], offset: usize) -> [f32; N] {
    std::array::from_fn(|i| f32::from_bits(u(b, offset + i * 4) as u32))
}
fn packed_rotation(a: &Data, p: P, last: bool) -> Quat {
    let c = a.ptr(p, 20);
    let h = a.b(c);
    let d = a.b(a.ptr(c, 12));
    let size = if h[0] == 8 { 2 } else { 1 };
    let f = |j: usize| {
        if size == 2 {
            u16::from_le_bytes([d[j * 2], d[j * 2 + 1]]) as usize
        } else {
            d[j] as usize
        }
    };
    let count = u(h, 8) / 4;
    assert_eq!(f(0), 0);
    let start = if last { 4 * count - 3 } else { count };
    let v = [f(start), f(start + 1), f(start + 2)];
    let mask = 1usize << (size * 8 - 1);
    let big = ((v[1] / mask) << 1) + (v[2] / mask);
    let mut q = [0f32; 4];
    let mut sum = 0.;
    for (i, component) in v.into_iter().enumerate() {
        let j = (big + i + 1) % 4;
        let tag = (h[2 + j / 2] >> (4 * (j % 2))) & 15;
        let t = (component % mask) as f32 / (mask - 1) as f32;
        let y = match tag & 7 {
            0 => 2. * t - 1.,
            2 => 0.5 * t - 0.75,
            4 => 0.5 * t + 0.25,
            5 => 0.5 * t - 0.25,
            6 => 0.25 * t - 0.125,
            7 => 0.25 * t,
            _ => panic!("tag {tag}"),
        };
        q[j] = y * std::f32::consts::FRAC_1_SQRT_2 * if tag >= 8 { -1. } else { 1. };
        sum += q[j] * q[j];
    }
    assert!(sum < 1.);
    q[big] = (1. - sum).sqrt() * if v[0] >= mask { -1. } else { 1. };
    Quat::from_array(q)
}
fn resolve<'a>(c: &'a Assets, id: &str) -> R<&'a Item> {
    c.item(id)
        .ok_or_else(|| format!("missing bank item {id}").into())
}
fn bytes(c: &Assets, id: &str) -> R<Vec<u8>> {
    let path = get(&resolve(c, id)?.a, "SourceFile");
    Ok(c.read(path)?.1)
}
struct Clip<'a> {
    rig: &'a str,
    animation: &'a str,
    source: &'a str,
}
fn clip<'a>(c: &'a Assets, id: &str) -> R<Clip<'a>> {
    let v = resolve(c, id)?;
    let rig = get(&v.a, "SkeletonResource");
    let mut seen = vec![];
    for (_, r) in v.rows.iter().filter(|(t, _)| t == "AnimationWaterfall") {
        let set = get(r, "Object");
        seen.push(set);
        let Some(s) = c.item(set) else {
            continue;
        };
        for (_, row) in s.rows.iter().filter(|(t, _)| t == "Object") {
            if get(row, "MapKey") != "9acc8342-26ac-48ac-b569-18c07296456b" {
                continue;
            }
            let anim = get(row, "ID");
            let spec = &resolve(c, anim)?.a;
            let mut source = get(spec, "SkeletonResource");
            // Some clips point at the character visual that owns the source rig.
            if !source.is_empty() && source != ZERO && source != rig {
                let row = &resolve(c, source)?.a;
                if let Some(base) = row.get("BaseVisual") {
                    source = resolve(c, base)?
                        .a
                        .get("SkeletonResource")
                        .ok_or("missing source rig")?;
                }
            }
            return Ok(Clip {
                rig,
                animation: anim,
                source,
            });
        }
    }
    Err(format!("missing portrait animation {id}, sets {seen:?}").into())
}
pub fn skin(
    c: &Assets,
    body: &str,
    head: &str,
    hair: &str,
    beard: &str,
) -> R<(Map, Map, BTreeMap<String, Map>)> {
    let mut remapped = BTreeMap::new();
    let mut world = Map::new();
    let mut skin = Map::new();
    for (visual, attachment) in [(body, false), (head, false), (hair, true), (beard, true)] {
        if attachment && (visual.is_empty() || visual == ZERO) {
            continue;
        }
        let (rig, source, animation, remap) = if attachment {
            let row = &resolve(c, visual)?.a;
            let rig = get(row, "SkeletonResource");
            let remap = matches!(get(row, "NeedsSkeletonRemap"), "1" | "true" | "True");
            // Some attachments embed their skeleton directly in the mesh file.
            let rig = if rig.is_empty() || rig == ZERO {
                visual
            } else {
                rig
            };
            (rig, "", None, remap)
        } else {
            let clip = clip(c, visual)?;
            (
                clip.rig,
                clip.source,
                Some(Data::read(c, &bytes(c, clip.animation)?)?),
                false,
            )
        };
        let g = Data::read(c, &bytes(c, rig)?)?;
        if u(&g.sec[0], 48) == 0 {
            if attachment && rig == visual {
                continue;
            }
            return Err(format!("missing portrait skeleton {rig}").into());
        }
        let mut palette = Map::new();
        let mut src = BTreeMap::new();
        if !source.is_empty() && source != ZERO && source != rig {
            let z = Data::read(c, &bytes(c, source)?)?;
            let sk = z.ptr(z.ptr((0, 0), 52), 0);
            let b = z.ptr(sk, 12);
            for i in 0..bone_count(z.b(sk), 8)? {
                let p = (b.0, b.1 + i * 164);
                let h = z.b(p);
                src.insert(
                    z.name(p, 0)?.to_string(),
                    (
                        Vec3::from_array(f(h, 16)),
                        Quat::from_array(f(h, 28)).normalize(),
                    ),
                );
            }
        }
        let mut tracks = BTreeMap::new();
        if let Some(a) = &animation {
            let t = a.ptr((1, 0), 24);
            for i in 0..bone_count(&a.sec[1], 20)? {
                let p = (1, t.1 + 60 * i);
                let name = a.name(p, 0)?;
                let [r, v, s] = [12, 28, 44].map(|j| a.b(a.ptr(p, j + 8)));
                let scale = match s[0] {
                    2 => Mat4::IDENTITY,
                    3 if s[1] == 0 && u(s, 4) == 9 => {
                        let data = a.b(a.ptr(a.ptr(p, 52), 8));
                        scale_shear(data)?
                    }
                    _ => return Err("unsupported scale".into()),
                };
                let q = match r[0] {
                    2 => Some(Quat::IDENTITY),
                    5 => Some(Quat::from_array(f(r, 4)).normalize()),
                    8 | 9 => Some(packed_rotation(a, p, false)),
                    _ => return Err("unsupported portrait animation curve".into()),
                };
                let x = match v[0] {
                    2 => Some(Vec3::ZERO),
                    4 => Some(Vec3::from_array(f(v, 4))),
                    18 => {
                        let knots = a.b(a.ptr(a.ptr(p, 36), 32));
                        assert_eq!(u(v, 28), 6);
                        let off = Vec3::from_array(f(v, 16));
                        let sc = Vec3::from_array(f(v, 4));
                        let first = Vec3::splat(knots[3] as f32);
                        Some(off + sc * first)
                    }
                    _ => return Err("unsupported portrait animation curve".into()),
                };
                tracks.insert(
                    name,
                    (
                        x,
                        q,
                        scale,
                        if r[0] == 8 || r[0] == 9 {
                            Some(packed_rotation(a, p, true))
                        } else {
                            None
                        },
                    ),
                );
            }
        }
        let sk = g.ptr(g.ptr((0, 0), 52), 0);
        let b = g.ptr(sk, 12);
        let mut bones: Vec<(Mat4, Mat4)> = vec![];
        let mut err = 0f32;
        for i in 0..bone_count(g.b(sk), 8)? {
            let p = (b.0, b.1 + i * 164);
            let n = g.name(p, 0)?;
            let h = g.b(p);
            let (bp, ap) = if i == 0 {
                (Mat4::IDENTITY, Mat4::IDENTITY)
            } else {
                bones[u(h, 8)]
            };
            let tr = Vec3::from_array(f(h, 16));
            let q = Quat::from_array(f(h, 28)).normalize();
            let scale = Mat4::from_mat3(Mat3::from_cols_array(&f(h, 44)));
            let bind = bp * Mat4::from_rotation_translation(q, tr) * scale;
            let inv = Mat4::from_cols_array(&f(h, 80));
            err = err.max(
                (bind * inv - Mat4::IDENTITY)
                    .to_cols_array()
                    .iter()
                    .map(|v| v.abs())
                    .fold(0., f32::max),
            );
            let (x, r, posed_scale, final_q) =
                tracks.remove(n).unwrap_or((None, None, scale, None));
            if let Some(end) = final_q {
                assert!(end.angle_between(q).to_degrees() < 0.4);
            }
            let (mut rot, mut loc) = (r.unwrap_or(q), x.unwrap_or(tr));
            if let Some(&(orig, oq)) = src.get(n) {
                if x.is_some() {
                    loc = tr + (loc - orig);
                }
                if r.is_some() {
                    rot = rot * oq.conjugate() * q;
                }
            }
            assert!(rot.is_finite() && loc.is_finite());
            let mut pos = ap * Mat4::from_rotation_translation(rot, loc) * posed_scale;
            if let Some(&body) = world.get(n) {
                pos = body;
            }
            bones.push((bind, pos));
            // Shared hair and beard sockets follow the target pose, but
            // vertices are authored in the attachment rig's own bind space.
            if attachment {
                palette.insert(
                    n.to_owned(),
                    attachment_transform(remap, skin.get(n), pos, inv),
                );
            } else {
                world.insert(n.to_string(), pos);
                skin.entry(n.to_string()).or_insert(pos * bind.inverse());
            }
        }
        assert!(err < 0.00004);
        if attachment {
            remapped.insert(visual.to_owned(), palette);
        } else if visual == body {
            let rig = resolve(c, rig)?;
            for (_, a) in rig.rows.iter().filter(|(k, _)| k == "Sockets") {
                let name = get(a, "Name");
                let Some(&parent) = world.get(get(a, "Bone")) else {
                    continue;
                };
                if !name.is_empty() {
                    world.insert(
                        name.to_owned(),
                        parent * socket(get(a, "Position"), get(a, "Rotation"))?,
                    );
                }
            }
        }
    }
    // Rigid attachments need the posed bone itself, without inverse bind.
    Ok((skin, world, remapped))
}

// A non-remapped shared bone already uses the body's bind space. A local
// spring bone, like a remapped socket, only exists in the attachment rig.
fn attachment_transform(remap: bool, shared: Option<&Mat4>, world: Mat4, inverse: Mat4) -> Mat4 {
    if !remap && let Some(matrix) = shared {
        return *matrix;
    }
    world * inverse
}

// Socket positions are relative to the body bone. They place shared
// attachments on the current skeleton before applying the mesh inverse bind.
fn socket(position: &str, rotation: &str) -> R<Mat4> {
    fn vector<const N: usize>(s: &str) -> R<[f32; N]> {
        let mut v = [0.; N];
        let mut parts = s.split_whitespace();
        for x in &mut v {
            *x = parts
                .next()
                .ok_or("short socket transform")?
                .parse::<f32>()?
        }
        if parts.next().is_some() || !v.iter().all(|x| x.is_finite()) {
            return Err("invalid socket transform".into());
        }
        Ok(v)
    }
    let p = Vec3::from_array(vector(position)?);
    let q = Quat::from_array(vector(rotation)?);
    if !q.is_normalized() {
        return Err("invalid socket rotation".into());
    }
    Ok(Mat4::from_rotation_translation(q, p))
}

// A constant GR2 scale/shear track stores nine column-major controls
// behind a pointer. Preserve off-diagonal terms on attachment bones.
fn scale_shear(data: &[u8]) -> R<Mat4> {
    if data.len() < 36 {
        return Err("truncated scale track".into());
    }
    let scale = Mat3::from_cols_array(&f(data, 0));
    if !scale.is_finite() || !scale.determinant().is_finite() || scale.determinant() == 0. {
        return Err("invalid scale track".into());
    }
    Ok(Mat4::from_mat3(scale))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_uses_its_own_bind_space_only_where_required() {
        let root = Mat4::from_translation(Vec3::Y * 1.18);
        let inverse = Mat4::from_translation(Vec3::Y * -1.76);
        let shared = Mat4::IDENTITY;
        let bind = Vec3::Y * 1.76;
        for (remap, existing) in [(true, Some(&shared)), (false, None)] {
            let p = attachment_transform(remap, existing, root, inverse).transform_point3(bind);
            assert!((p.y - 1.18).abs() < 1e-5);
        }
        assert_eq!(
            attachment_transform(false, Some(&shared), root, inverse),
            shared
        );
    }

    #[test]
    fn socket_is_local_to_its_parent() {
        let parent = Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let m = parent * socket("1 0 0", "0 0 0 1").unwrap();
        assert!((m.transform_point3(Vec3::ZERO) - Vec3::Y).length() < 1e-5);
        assert!(socket("0 0 0", "0 0 0 0").is_err());
        assert!(socket("0 nan 0", "0 0 0 1").is_err());
    }
    #[test]
    fn constant_scale_shear_preserves_attachment_axes() {
        let bytes = [1.2_f32, 0., 0., 0., 1., -0.015, 0., -0.015, 1.]
            .map(f32::to_le_bytes)
            .concat();
        let m = scale_shear(&bytes).unwrap();
        assert_eq!(m.transform_vector3(Vec3::X), Vec3::X * 1.2);
        assert_eq!(m.transform_vector3(Vec3::Y), Vec3::new(0., 1., -0.015));
        assert!(scale_shear(&bytes[..35]).is_err());
        assert!(scale_shear(&[0; 36]).is_err());
        assert!(scale_shear(&[255; 36]).is_err());
    }
}
