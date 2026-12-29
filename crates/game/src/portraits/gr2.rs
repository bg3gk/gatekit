use super::render::Mesh;
use super::{Assets, R, knit};
use glam::{Mat4, Vec3};
use std::collections::BTreeMap;
pub(super) fn u(b: &[u8], i: usize) -> usize {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize
}

pub(super) fn bone_count(b: &[u8], at: usize) -> R<usize> {
    match u(b, at) {
        n @ 0..=4096 => Ok(n),
        _ => Err("Oversized portrait skeleton or animation".into()),
    }
}

pub(super) type P = (usize, usize);
pub(super) struct Data {
    pub(super) sec: Vec<Vec<u8>>,
    map: BTreeMap<P, P>,
}
impl Data {
    pub(super) fn read(c: &Assets, b: &[u8]) -> R<Self> {
        assert_eq!(u(b, 32), 7);
        assert_eq!(u(b, 36), b.len());
        let mut sec = vec![];
        assert!(u(b, 48) <= 128);
        let mut total = 0;
        let mut map = BTreeMap::new();
        for k in 0..u(b, 48) {
            let a = &b[32 + u(b, 44) + k * 44..];
            // Each relocation also becomes a pair of section-relative pointers.
            let bytes = u(a, 12) + u(a, 32) * (12 + size_of::<(P, P)>());
            total += bytes;
            if total > 192 << 20 {
                return Err("Oversized GR2 sections".into());
            }
            c.charge(bytes)?;
            let raw = |start: usize, n: usize, sz: usize| {
                if sz == 0 {
                    vec![]
                } else {
                    match u(a, 0) {
                        4 => knit::decode(&b[start..start + n], sz),
                        0 => b[start..start + sz].to_vec(),
                        _ => panic!(),
                    }
                }
            };
            sec.push(raw(u(a, 4), u(a, 8), u(a, 12)));
            let r = u(a, 28);
            let n = u(a, 32) * 12;
            if n > 0 {
                let rel = if u(a, 0) == 4 {
                    raw(r + 4, u(b, r), n)
                } else {
                    raw(r, n, n)
                };
                for row in rel.as_chunks::<12>().0 {
                    map.insert((k, u(row, 0)), (u(row, 4), u(row, 8)));
                }
            }
        }
        Ok(Self { sec, map })
    }
    pub(super) fn b(&self, p: P) -> &[u8] {
        &self.sec[p.0][p.1..]
    }
    pub(super) fn ptr(&self, p: P, i: usize) -> P {
        self.map[&(p.0, p.1 + i)]
    }
    pub(super) fn name(&self, p: P, i: usize) -> R<&str> {
        let raw = self.b(self.ptr(p, i));
        let end = raw
            .iter()
            .take(512)
            .position(|&b| b == 0)
            .ok_or("Invalid GR2 name")?;
        Ok(std::str::from_utf8(&raw[..end])?)
    }
}

#[derive(Default)]
struct Geometry {
    vertices: usize,
    indices: usize,
}

impl Geometry {
    fn add(&mut self, c: &Assets, vertices: usize, indices: usize, fur: bool) -> R<()> {
        // Multiple parts can refer to the same streams but each gets its own mesh.
        self.vertices += vertices;
        self.indices += indices;
        if vertices == 0
            || indices == 0
            || !indices.is_multiple_of(3)
            || self.vertices > 1_000_000
            || self.indices > 6_000_000
        {
            return Err("Invalid GR2 geometry size".into());
        }
        let floats = if fur { 15 } else { 12 };
        c.charge(
            size_of::<Mesh>()
                + vertices * floats * size_of::<f32>()
                + indices / 3 * size_of::<([usize; 3], usize)>(),
        )?;
        Ok(())
    }
}

#[test]
fn repeated_parts_share_vertex_and_index_limits() -> R<()> {
    let catalog = super::Catalog::default();
    let assets = catalog.assets();
    let mut vertices = Geometry::default();
    vertices.add(&assets, 500_001, 3, false)?;
    assert!(vertices.add(&assets, 500_001, 3, false).is_err());
    let mut faces = Geometry::default();
    faces.add(&assets, 3, 3_000_003, false)?;
    assert!(faces.add(&assets, 3, 3_000_003, false).is_err());
    Ok(())
}

#[test]
fn rig_tables_and_names_are_bounded_before_copying() {
    assert!(bone_count(&4097u32.to_le_bytes(), 0).is_err());
    let mut data = Data {
        sec: vec![vec![b'a'; 513]],
        map: BTreeMap::from([((0, 0), (0, 0))]),
    };
    data.sec[0][512] = 0;
    assert!(data.name((0, 0), 0).is_err());
    data.sec[0][511] = 0;
    assert_eq!(data.name((0, 0), 0).unwrap().len(), 511);
}

pub fn parse(
    c: &Assets,
    b: &[u8],
    skin: &BTreeMap<String, Mat4>,
    attachment: Option<Mat4>,
    hidden: Option<&[bool; 256]>,
) -> R<Vec<(usize, String, Mesh)>> {
    let mut meshes_out = vec![];
    let mut fully_masked = false;
    assert_eq!((u(b, 60), u(b, 64)), (0, 0));
    let g = Data::read(c, b)?;
    let mut geometry = Geometry::default();
    let meshes = g.ptr((0, 0), 88);
    assert!(u(&g.sec[0], 84) <= 1024);
    for i in 0..u(&g.sec[0], 84) {
        let m = g.ptr(meshes, i * 8);
        let id = g.name(m, 0)?;
        if id.contains("_LOD") {
            continue;
        }
        let v = g.ptr(m, 8);
        let t = g.ptr(m, 28);
        let vp = g.ptr(v, 12);
        let ty = g.ptr(v, 0);
        let mut stride = 0;
        let mut q = None;
        let mut uv = None;
        let mut uv1 = None;
        let mut mask = None;
        let mut weights = None;
        let mut indices = None;
        for j in 0..32 {
            let p = (ty.0, ty.1 + j * 44);
            let h = g.b(p);
            let k = u(h, 0);
            if k == 0 {
                break;
            }
            let w = u(h, 20).max(1);
            match g.name(p, 4)? {
                "BoneWeights" => weights = Some((stride, w)),
                "BoneIndices" => indices = Some((stride, w)),
                "DiffuseColor0" if (k, w) == (14, 4) => mask = Some(stride + 1),
                "TextureCoordinates1" if (k, w) == (21, 2) => uv1 = Some(stride),
                "Position" => assert_eq!((stride, k, w), (0, 10, 3)),
                "QTangent" => {
                    assert_eq!((k, w), (17, 4));
                    q = Some(stride)
                }
                "TextureCoordinates0" => {
                    assert_eq!((k, w), (21, 2));
                    uv = Some(stride)
                }
                _ => {}
            }
            stride += w * match k {
                10 => 4,
                17 | 21 => 2,
                12 | 14 => 1,
                _ => panic!(),
            };
        }
        let nv = u(g.b(v), 8);
        let ni = u(g.b(t), 24);
        if !(1..4096).contains(&stride) {
            return Err("Invalid GR2 vertex stride".into());
        }
        let (at, step, count) = if ni > 0 {
            (28, 2usize, ni)
        } else {
            (16, 4, u(g.b(t), 12))
        };
        let fur = uv1.zip(mask);
        geometry.add(c, nv, count, fur.is_some())?;
        let vertices = &g.b(vp)[..stride * nv];
        let faces = &g.b(g.ptr(t, at))[..count * step];
        let mut pos = Vec::with_capacity(nv);
        let mut norm = Vec::with_capacity(nv);
        let mut uv0 = Vec::with_capacity(nv);
        let mut fur_uv = Vec::with_capacity(if fur.is_some() { nv } else { 0 });
        let mut tangent = Vec::with_capacity(nv);
        let bb = g.ptr(m, 52);
        let mut binds = vec![];
        let bones = bone_count(g.b(m), 48)?;
        if attachment.is_some() && (weights.is_some() || bones != 1) {
            return Err(format!("expected rigid attachment for {id}").into());
        }
        for j in 0..bones {
            let key = g.name((bb.0, bb.1 + j * 44), 0)?;
            binds.push(
                attachment
                    .or_else(|| skin.get(key).copied())
                    .ok_or_else(|| format!("missing bone {key} for {id}"))?,
            );
        }
        for e in vertices.chunks_exact(stride) {
            let mut mat = Mat4::ZERO;
            if let Some((o, w)) = weights {
                assert_eq!(indices, Some((o + w, w)));
                let mut total = 0.;
                for j in 0..w {
                    let weight = e[o + j] as f32;
                    if weight > 0. {
                        mat += binds[e[o + w + j] as usize] * weight;
                        total += weight;
                    }
                }
                assert!(total > 0.);
                mat *= 1. / total;
            } else {
                assert_eq!(binds.len(), 1);
                mat = binds[0]
            }
            let xyz = std::array::from_fn::<_, 3, _>(|k| f32::from_bits(u(e, k * 4) as u32));
            assert!(xyz.iter().all(|v| v.is_finite()));
            pos.push(mat.transform_point3(Vec3::from(xyz)).to_array());
            uv0.push([half(s(e, uv.unwrap())), half(s(e, uv.unwrap() + 2))]);
            if let Some((at, green)) = fur {
                fur_uv.push([half(s(e, at)), half(s(e, at + 2)), e[green] as f32 / 255.]);
            }
            let [x, y, z, w] =
                std::array::from_fn(|k| s(e, q.unwrap() + 2 * k) as i16 as f32 / 32767.);
            if [x, y, z, w] == [0.; 4] {
                norm.push([0.; 3]);
                tangent.push([0.; 4]);
                continue;
            }
            if (x * x + y * y + z * z + w * w - 1.).abs() >= 0.001 {
                return Err(format!("invalid QTangent in {id}").into());
            }
            let q = glam::Quat::from_xyzw(x, y, z, w);
            norm.push(mat.transform_vector3(q * -Vec3::Z).normalize().to_array());
            tangent.push(
                mat.transform_vector3(q * Vec3::X)
                    .normalize()
                    .extend(w.signum())
                    .to_array(),
            );
        }
        let mut tri = Vec::with_capacity(count / 3);
        for e in faces.chunks_exact(3 * step) {
            let idx = [0, 1, 2].map(|j| {
                if step == 2 {
                    s(e, 2 * j) as usize
                } else {
                    u(e, 4 * j)
                }
            });
            assert!(idx.iter().all(|&n| n < nv));
            tri.push((idx, 0));
        }
        mend_tangents(&tri, &mut norm, &mut tangent, &pos, &uv0)?;
        if let Some((offset, hidden)) = body_mask(mask, hidden)? {
            let regions = |i: usize| g.b(vp)[i * stride + offset];
            collapse_hidden(&mut pos, &mut tri, regions, hidden);
            if tri.is_empty() {
                fully_masked = true;
                continue;
            }
        }
        assert!(!id.contains(['\r', '\n']));
        meshes_out.push((
            i,
            id.to_owned(),
            Mesh {
                p: pos,
                n: norm,
                uv: uv0,
                fur_uv,
                tangent,
                faces: tri,
                hair_mask: None,
                skin_maps: None,
            },
        ));
    }
    if meshes_out.is_empty() && !fully_masked {
        return Err("no LOD0".into());
    }
    Ok(meshes_out)
}

fn body_mask(
    offset: Option<usize>,
    hidden: Option<&[bool; 256]>,
) -> R<Option<(usize, &[bool; 256])>> {
    let Some(channels) = hidden.filter(|channels| channels.contains(&true)) else {
        return Ok(None);
    };
    Ok(Some((
        offset.ok_or("missing body vertex mask stream")?,
        channels,
    )))
}

#[test]
fn required_body_mask_cannot_be_silently_ignored() {
    let mut channels = [false; 256];
    assert!(body_mask(None, Some(&channels)).unwrap().is_none());
    channels[50] = true;
    assert!(body_mask(None, Some(&channels)).is_err());
    assert_eq!(
        body_mask(Some(7), Some(&channels)).unwrap(),
        Some((7, &channels))
    );
}

// The body vertex shader moves masked vertices to the model origin.
// A face with two collapsed corners has no area. Keep mixed triangles
// with a single collapsed vertex and preserve their original UVs.
fn collapse_hidden(
    pos: &mut [[f32; 3]],
    tri: &mut Vec<([usize; 3], usize)>,
    region: impl Fn(usize) -> u8,
    hidden: &[bool; 256],
) {
    let covered = |i| hidden[region(i) as usize];
    for (i, p) in pos.iter_mut().enumerate() {
        if covered(i) {
            *p = [0.; 3];
        }
    }
    tri.retain(|&([a, b, c], _)| {
        if covered(a) {
            !covered(b) && !covered(c)
        } else {
            !covered(b) || !covered(c)
        }
    });
}

#[test]
fn body_mask_collapses_only_selected_vertices() {
    let mut pos = [[1.; 3], [2.; 3], [3.; 3], [4.; 3], [5.; 3], [6.; 3]];
    let mut faces = vec![
        ([0, 1, 2], 0),
        ([1, 2, 3], 0),
        ([2, 3, 4], 0),
        ([3, 4, 5], 0),
    ];
    let mut hidden = [false; 256];
    hidden[50] = true;
    collapse_hidden(
        &mut pos,
        &mut faces,
        |i| if i < 3 { 50 } else { 110 },
        &hidden,
    );
    assert_eq!(pos, [[0.; 3], [0.; 3], [0.; 3], [4.; 3], [5.; 3], [6.; 3]]);
    assert_eq!(faces, [([2, 3, 4], 0), ([3, 4, 5], 0)]);
}
// Some exported hair cards contain isolated zero QTangents. Interpolate
// only from connected vertices of the same card, respecting UV seams.
fn mend_tangents(
    faces: &[([usize; 3], usize)],
    normals: &mut [[f32; 3]],
    tangents: &mut [[f32; 4]],
    positions: &[[f32; 3]],
    uv: &[[f32; 2]],
) -> R<()> {
    if !normals.contains(&[0.; 3]) {
        return Ok(());
    }
    let mut adjacent = BTreeMap::new();
    for &(face, _) in faces {
        // Whole patches can have no encoded frame. Use the same indexed
        // topology for geometric normals and the UV derivative for tangents.
        if face.iter().all(|&i| normals[i] == [0.; 3]) {
            let [a, b, c] = face.map(|i| Vec3::from(positions[i]));
            let [p, q, r] = face.map(|i| glam::Vec2::from(uv[i]));
            let (ab, ac) = (b - a, c - a);
            let (du, dv) = (q - p, r - p);
            let det = du.perp_dot(dv);
            let gn = ab.cross(ac);
            let gt = if det == 0. {
                ab
            } else {
                (ab * dv.y - ac * du.y) * det.signum()
            };
            for i in face {
                let (n, t, h) = adjacent.entry(i).or_insert((Vec3::ZERO, Vec3::ZERO, 0f32));
                *n += gn;
                *t += gt;
                *h += det.signum();
            }
            continue;
        }
        for i in face {
            if normals[i] != [0.; 3] {
                continue;
            }
            let (n, t, hand) = adjacent.entry(i).or_insert((Vec3::ZERO, Vec3::ZERO, 0f32));
            for j in face {
                *n += Vec3::from(normals[j]);
                let [x, y, z, w] = tangents[j];
                *t += Vec3::new(x, y, z);
                *hand += w;
            }
        }
    }
    for (i, (n, t, hand)) in adjacent {
        let n = n.try_normalize().ok_or("missing connected normal")?;
        let t = (t - n * t.dot(n))
            .try_normalize()
            .ok_or("missing connected tangent")?;
        normals[i] = n.to_array();
        tangents[i] = t.extend(hand.signum()).to_array();
    }
    Ok(())
}

#[test]
fn missing_tangent_requires_connected_geometry() {
    let mut n = [[0.; 3], [0., 0., -1.], [0., 0., -1.], [0., 1., 0.]];
    let mut t = [
        [0.; 4],
        [1., 0., 0., -1.],
        [1., 0., 0., -1.],
        [0., 0., 1., 1.],
    ];
    let faces = [([0, 1, 2], 0)];
    let pos = [[0.; 3], [1., 0., 0.], [0., 1., 0.]];
    let uv = [[0.; 2], [1., 0.], [0., 1.]];
    mend_tangents(&faces, &mut n, &mut t, &pos, &uv).unwrap();
    assert_eq!(n[0], n[1]);
    assert_eq!(t[0], t[1]);
    n.fill([0.; 3]);
    mend_tangents(&faces, &mut n, &mut t, &pos, &uv).unwrap();
    assert_eq!(n[1], [0., 0., 1.]);
    assert_eq!(t[1], [1., 0., 0., 1.]);
    assert!(mend_tangents(&faces, &mut [[0.; 3]; 4], &mut t, &[[0.; 3]; 3], &uv).is_err());
}

fn s(e: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(e[i..i + 2].try_into().unwrap())
}
fn half(x: u16) -> f32 {
    let sign = if x >= 32768 { -1. } else { 1. };
    let exp = (x >> 10) & 31;
    assert!(exp < 31);
    let m = (x & 1023) as f32;
    if exp == 0 {
        sign * m * 2f32.powi(-24)
    } else {
        sign * (1. + m / 1024.) * 2f32.powi(exp as i32 - 15)
    }
}
