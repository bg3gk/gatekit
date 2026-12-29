use super::*;

// Material coordinates repeat. Filtering in texel-centred coordinates
// avoids a one-pixel jump at UV seams, including mirrored islands.
#[inline]
pub(super) fn filtered(map: &RgbaImage, u: f32, v: f32) -> [u8; 4] {
    let axis = |s: f32, n: u32| {
        let wrapped = if (0.0..1.).contains(&s) {
            s
        } else {
            s.rem_euclid(1.)
        };
        let f = wrapped * n as f32 - 0.5;
        let i = f.floor();
        let low = if i < 0. { n - 1 } else { (i as u32).min(n - 1) };
        let high = if low == n - 1 { 0 } else { low + 1 };
        (low, high, f - i)
    };
    let (a, b, x) = axis(u, map.width());
    let (c, d, y) = axis(v, map.height());
    let [p, q, r, s] =
        [(a, c), (b, c), (a, d), (b, d)].map(|(i, j)| map.get_pixel(i, j).0.map(f32::from));
    std::array::from_fn(|k| {
        let top = p[k] + x * (q[k] - p[k]);
        let bottom = r[k] + x * (s[k] - r[k]);
        (top + y * (bottom - top) + 0.5) as u8
    })
}

#[test]
fn repeated_sampling_straddles_the_seam() {
    let map = RgbaImage::from_fn(2, 1, |x, _| Rgba([x as u8 * 200; 4]));
    assert_eq!(filtered(&map, 0.25, 0.5), [0; 4]);
    assert_eq!(filtered(&map, -0.25, 0.5), [200; 4]);
    assert_eq!(filtered(&map, 0., 0.5), [100; 4]);
    assert_eq!(filtered(&map, 1., -0.5), [100; 4]);
}
#[derive(Clone, Copy, Default)]
struct Hit {
    p: V,
    n: V,
    mat: usize,
    rgb: V,
    mask: f32,
    metal: f32,
    rough: f32,
    emission: [u8; 3],
}
struct View {
    axes: [V; 3],
    scale: f32,
    x: f32,
    y: f32,
    dist: f32,
}
impl View {
    fn project(&self, p: V) -> V {
        let [x, y, z] = self.axes.map(|axis| dot(axis, p));
        let s = self.scale / (1. + z * self.dist);
        [self.x + x * s, self.y - y * s, z]
    }
}
impl Fur {
    // StaticDepth uses the blue and alpha channels of IDMsk at UV0.
    // Hold the temporal dither at phase zero for a still portrait.
    fn visible(&self, [blue, alpha]: [f32; 2], facing: f32, x: f32, y: f32, u: f32) -> bool {
        let t = ((blue - self.soften_max) / (self.soften_min - self.soften_max)).clamp(0., 1.);
        let coverage = t * t * (3. - 2. * t) * alpha;
        let edge = (5. * (1. - (1. - facing.abs()).max(0.0001).powf(self.fresnel))).clamp(0., 1.);
        let phase =
            ((x + 2. * y - 1.5) * 0.2).fract() * 0.833 + (x * 2.4084 + y * 3.2535).fract() * 0.1666;
        coverage * edge + (phase + u * 1.1618).rem_euclid(1.) >= 1.
    }

    fn surface(&self, layers: &[RgbaImage; 3], [u, v, green]: V, [r, g, b]: V) -> (V, f32) {
        let base = filtered(&layers[0], u, v);
        let cloth = filtered(&layers[1], u, v);
        let weights = [0, 1, 2].map(|i| cloth[i] as f32 / 255.);
        let amount = weights.iter().sum::<f32>().min(1.);
        let secondary = (green * self.secondary_weight).min(1.);
        let gain = (1. + b * self.color_id * (1.8 * r - 0.8))
            * (1. + b * self.depth * (1.5 * g.max(0.0001).powf(2.2) - 0.5));
        let rgb = [0, 1, 2].map(|i| {
            let tint = dot(weights, self.palette.map(|c| c[i]));
            let color = (base[i] as f32 / 255.).powf(2.2) * (1. + amount * (tint - 1.));
            let mixed = color + secondary * (self.secondary[i] - color);
            (mixed * gain).clamp(0., 1.).powf(1. / 2.2) * 255.
        });
        let rough = self.roughness * (1. + self.roughness_id * (1.5 * (1. - g) - 0.5));
        (rgb, rough.clamp(0., 1.))
    }
}

// Both passes use identical coverage and hair cutouts. A light needs
// only depth, so its rasterizer never touches the camera's surface data.
fn raster<const SHADOW: bool>(
    sc: &Scene,
    view: &View,
    n: usize,
    buf: &mut [Hit],
    depth: &mut [f32],
) -> Result<(), String> {
    let mut budget = 256_000_000usize;
    for lashes in [false, true] {
        if SHADOW && lashes {
            break;
        }
        for (mi, m) in sc.actor.objects.iter().enumerate() {
            let maps = m.skin_maps.as_ref().unwrap_or(&sc.actor.maps);
            if lashes && mi != 0 {
                continue;
            }
            let xyz: Vec<_> = m.p.iter().map(|&p| view.project(p)).collect();
            for &([a, b, c], mat) in &m.faces {
                if mat == 0 || matches!(mat, 11 | 12) != lashes {
                    continue;
                }
                let garment = (mat >= GARMENT).then(|| &sc.actor.garments[mat - GARMENT]);
                let [pa, pb, pc] = [a, b, c].map(|j| xyz[j]);
                let [x, y, _] = pa;
                let [u, v, _] = sub(pb, pa);
                let [r, s, _] = sub(pc, pa);
                let det = u * s - v * r;
                if det.abs() < 1e-6 {
                    continue;
                }
                let range = |t: f32, j: f32, k: f32| {
                    t.min(t + j).min(t + k) as usize
                        ..((t.max(t + j).max(t + k) + 1.) as usize).min(n)
                };
                let xs = range(x, u, r);
                let ys = range(y, v, s);
                budget = budget
                    .checked_sub(xs.len() * ys.len())
                    .ok_or("portrait raster budget exceeded")?;
                for iy in ys {
                    for ix in xs.clone() {
                        let (dx, dy) = (ix as f32 + 0.5 - x, iy as f32 + 0.5 - y);
                        let f = (s * dx - r * dy) / det;
                        let g = (u * dy - v * dx) / det;
                        if f < 0. || g < 0. || f + g > 1. {
                            continue;
                        }
                        let interp = |i: f32, j: f32, k: f32| i + (j - i) * f + (k - i) * g;
                        let z = interp(pa[2], pb[2], pc[2]);
                        let index = iy * n + ix;
                        let uv = |i: usize| interp(m.uv[a][i], m.uv[b][i], m.uv[c][i]);
                        let sample = |idx: usize| {
                            let map = if idx == 4 { &m.hair_mask } else { &maps[idx] };
                            map.as_ref().map(|map| filtered(map, uv(0), uv(1)))
                        };
                        let vec = |data: &[V]| {
                            std::array::from_fn(|i| interp(data[a][i], data[b][i], data[c][i]))
                        };
                        if let Some(g) = garment
                            && let Some(fur) = &g.fur
                        {
                            if z > if SHADOW {
                                depth[index]
                            } else {
                                buf[index].p[2]
                            } {
                                continue;
                            }
                            let [r, g_id, b_id, alpha] =
                                filtered(&g.layers[2], uv(0), uv(1)).map(|v| v as f32 / 255.);
                            let normal = unit(vec(&m.n));
                            if !fur.visible(
                                [b_id, alpha],
                                dot(normal, view.axes[2]),
                                ix as f32 + 0.5,
                                iy as f32 + 0.5,
                                uv(0),
                            ) {
                                continue;
                            }
                            if SHADOW {
                                depth[index] = z;
                            } else {
                                let (rgb, rough) =
                                    fur.surface(&g.layers, vec(&m.fur_uv), [r, g_id, b_id]);
                                buf[index] = Hit {
                                    p: vec(&m.p),
                                    n: normal,
                                    mat,
                                    rgb,
                                    rough,
                                    ..Hit::default()
                                };
                            }
                            continue;
                        }
                        if SHADOW {
                            if z > depth[index] {
                                continue;
                            }
                            if mat == 4 && sample(mat).is_some_and(|rgba| rgba[3] < 70) {
                                continue;
                            }
                            if garment.is_some_and(|g| {
                                g.cutout && filtered(&g.layers[0], uv(0), uv(1))[3] < 128
                            }) {
                                continue;
                            }
                            depth[index] = z;
                            continue;
                        }
                        let hit = &mut buf[index];
                        if z > hit.p[2] + if lashes { 0.0004 } else { 0. } {
                            continue;
                        }
                        let col = if let Some(g) = garment {
                            let color = filtered(&g.layers[0], uv(0), uv(1));
                            if g.cutout && color[3] < 128 {
                                continue;
                            }
                            color
                        } else if matches!(mat, 1 | 2 | 3 | 5 | 6) {
                            [0; 4]
                        } else {
                            sample(if lashes { 11 } else { mat }).unwrap_or([80, 62, 56, 255])
                        };
                        if lashes {
                            let alpha = sc.paint.lashes(col);
                            if hit.mat != 0 {
                                hit.mask = hit.mask.max(alpha);
                                continue;
                            }
                            if mat == 12 || alpha < 0.33 {
                                hit.mask = hit.mask.max(alpha * 0.86);
                                continue;
                            }
                        }
                        if mat == 4 && col[3] < 70 {
                            continue;
                        }
                        let mut normal = unit(vec(&m.n));
                        let physical = garment
                            .map_or([0, 180, 255, 255], |g| filtered(&g.layers[2], uv(0), uv(1)));
                        let normal_map = if matches!(mat, 1 | 6) {
                            sample(6)
                        } else {
                            garment.map(|g| filtered(&g.layers[1], uv(0), uv(1)))
                        };
                        if let Some(t) = normal_map {
                            let dp = sub(m.p[b], m.p[a]);
                            let dq = sub(m.p[c], m.p[a]);
                            let du = m.uv[b][0] - m.uv[a][0];
                            let dv = m.uv[b][1] - m.uv[a][1];
                            let eu = m.uv[c][0] - m.uv[a][0];
                            let ev = m.uv[c][1] - m.uv[a][1];
                            let k = du * ev - dv * eu;
                            if k.abs() > 1e-10 {
                                let mut tang = unit(mul(sub(mul(dp, ev), mul(dq, dv)), 1. / k));
                                let mut bitang = unit(mul(sub(mul(dq, du), mul(dp, eu)), 1. / k));
                                // Orient GR2 tangent axes against the UV derivatives. Mirrored
                                // islands can flip either axis independently.
                                if !m.tangent.is_empty() && mat == 1 {
                                    let tx = unit([0, 1, 2].map(|i| {
                                        interp(m.tangent[a][i], m.tangent[b][i], m.tangent[c][i])
                                    }));
                                    let ty = unit(cross(normal, tx));
                                    if dot(ty, ty) > 0.5 {
                                        tang = mul(tx, dot(tx, tang).signum());
                                        bitang = mul(ty, dot(ty, bitang).signum());
                                    }
                                }
                                let mut tx = t[3] as f32 / 127.5 - 1.;
                                let mut ty = (t[1] as f32 / 127.5 - 1.)
                                    * if matches!(mat, 1 | 6) { 1. } else { -1. };
                                if mat == 1
                                    && let Some(detail) = &maps[28]
                                {
                                    // Head v3 packs its repeating tangent normal in ABG.
                                    let q = filtered(detail, uv(0) * 15., uv(1) * 15.)
                                        .map(|a| a as f32 / 127.5 - 1.);
                                    let dn = unit([q[3], q[2], q[1]]);
                                    let cancel = sample(12).unwrap_or_default();
                                    let w = 0.5
                                        * (1.
                                            - (cancel[0] as f32
                                                + cancel[2] as f32
                                                + sample(5).unwrap_or_default()[2] as f32)
                                                / 255.);
                                    tx += w * dn[0];
                                    ty += w * dn[2];
                                }
                                let detail = add(
                                    mul(normal, (1. - tx * tx - ty * ty).max(0.).sqrt()),
                                    add(mul(tang, tx), mul(bitang, ty)),
                                );
                                normal = if mat == 1 {
                                    unit(add(mul(detail, 0.84), mul(normal, 0.16)))
                                } else {
                                    unit(detail)
                                };
                            }
                        }
                        let rgb = match mat {
                            1 | 2 | 6 => [uv(0), uv(1), mi as f32],
                            3 => [80., 62., 56.],
                            4 | 5 => {
                                let base = if mat == 5 {
                                    sc.actor.scalp
                                } else if sc.actor.hair[0] > 200. {
                                    mul(sc.actor.hair, 0.83)
                                } else {
                                    sc.actor.hair
                                };
                                let base = if mat == 4 && sc.actor.highlight_amount > 0. {
                                    let mix =
                                        (col[1] as f32 / 255.).powi(2) * sc.actor.highlight_amount;
                                    add(mul(base, 1. - mix), mul(sc.actor.highlight, mix))
                                } else {
                                    base
                                };
                                mul(
                                    base,
                                    if mat == 5 {
                                        0.67
                                    } else {
                                        0.53 + col[0] as f32 / 235.
                                    },
                                )
                            }
                            7 => [155., 143., 122.],
                            8 => mul([64., 54., 49.], 0.32 + col[0] as f32 / 191.),
                            9 => [165., 159., 145.],
                            11 => [16., 9., 10.],
                            _ => std::array::from_fn(|i| col[i] as f32),
                        };
                        *hit = Hit {
                            p: vec(&m.p),
                            mat,
                            n: normal,
                            rgb,
                            mask: if garment.is_some() {
                                (1. - physical[2] as f32 / 255.) * 0.59
                            } else {
                                0.
                            },
                            rough: if mat == 1 && maps[27].is_some() {
                                sc.paint.roughness(maps, uv(0), uv(1))
                            } else {
                                physical[1] as f32 / 255.
                            },
                            metal: if matches!(mat, 1 | 6) {
                                sc.paint.metal(maps, uv(0), uv(1))
                            } else {
                                physical[0] as f32 / 255.
                            },
                            emission: garment.and_then(|g| g.glow.as_ref()).map_or(
                                [0; 3],
                                |(map, gain)| {
                                    let sample = filtered(map, uv(0), uv(1));
                                    let mask = (255. * sample[0] as f32).sqrt();
                                    std::array::from_fn(|i| (mask * gain[i]) as u8)
                                },
                            ),
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
pub(super) fn draw(sc: &Scene) -> Result<(RgbaImage, V), String> {
    let height = 256usize;
    let width = height;
    let ss = 3;
    let n = height * ss;
    // The stage uses a 300-unit camera aperture in a padded 450-unit frame.
    let nf = n as f32 * (300. / 450.);
    let distance = sc.origin[2] - sc.actor.camera[2];
    let scale = 150. / (sc.actor.fov * 0.5).to_radians().tan() / distance;
    let cx = 150. + (sc.origin[0] - sc.actor.camera[0]) * scale;
    let cy = 150. - (sc.origin[1] - sc.actor.camera[1]) * scale;
    let mut view = View {
        axes: [
            [1., 0., (150. - cx) / scale],
            [0., 1., (cy - 150.) / scale],
            [0., 0., 1.],
        ],
        scale,
        x: cx,
        y: cy,
        dist: 1. / distance,
    };
    {
        let mut left = 300f32;
        let mut right = 0f32;
        for m in sc.actor.objects.iter().take(sc.actor.head_parts.max(1)) {
            for &p in &m.p {
                let [x, _, _] = view.project(p);
                left = left.min(x);
                right = right.max(x)
            }
        }

        // Wide silhouettes can use both margins of the padded frame.
        view.x = if right - left > 274. {
            cx + 150. - (left + right) * 0.5
        } else {
            cx + (13. - left).max(0.).ceil() - (right - 287.).max(0.).ceil()
        };
        // The projected origin is the midpoint of the two eye meshes.
        view.y = 450. * super::layout::EYE_LINE;

        view.x += 75.;
    }
    let skull = &sc.actor.objects[0];
    let mut crown = 300f32;
    let mut min = 300f32;
    let mut max = 0f32;
    for &(face, material) in &skull.faces {
        if matches!(material, 1 | 5) {
            for index in face {
                let [x, y, _] = view.project(skull.p[index]);
                crown = crown.min(y);
                if y < view.y - 12. {
                    min = min.min(x);
                    max = max.max(x)
                }
            }
        }
    }
    let landmarks = [(min + max) * 0.5, crown, view.y].map(|x| x * height as f32 / 450.);
    view.x *= nf / 300.;
    view.y *= nf / 300.;
    view.scale *= nf / 300.;
    let mut pixels = vec![
        Hit {
            p: [0., 0., 100.],
            ..Hit::default()
        };
        n * n
    ];
    raster::<false>(sc, &view, n, &mut pixels, &mut [])?;
    let mut eyelids = vec![n; n];
    let mut bounds = [[nf, nf, 0., 0.]; 2];
    for (idx, h) in pixels.iter().enumerate() {
        if matches!(h.mat, 2 | 9) {
            eyelids[idx % n] = eyelids[idx % n].min(idx / n);
            let b = &mut bounds[usize::from(dot(h.p, sc.eyes[1]) > 0.)];
            let x = (idx % n) as f32;
            let y = (idx / n) as f32;
            b[0] = b[0].min(x);
            b[1] = b[1].min(y);
            b[2] = b[2].max(x);
            b[3] = b[3].max(y)
        }
    }
    let shadow_size = n.min(416);
    let shadow_scale = shadow_size as f32 * 2.1;
    let shadows: Vec<_> = sc
        .lights
        .iter()
        .map(|light| {
            let key = unit(light.dir);
            let n = shadow_size;
            let nf = n as f32;
            let ax = unit(cross(key, [0., 1., 0.]));
            let sv = View {
                axes: [ax, cross(ax, key), mul(key, -1.)],
                scale: shadow_scale,
                x: nf * 0.5,
                y: nf * 0.5,
                dist: 0.,
            };
            let mut depth = vec![100.; n * n];
            raster::<true>(sc, &sv, n, &mut [], &mut depth)?;
            Ok((sv, depth))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let disk: [V; 24] = std::array::from_fn(|i| {
        let (a, b) = (i as f32 * 2.4).sin_cos();
        [a, b, (i as f32 + 0.5) / 24.]
    });
    let ambient_samples = disk.map(|[a, b, r]| {
        let radius = nf / 600. + r * r * view.scale * 0.019;
        [a * radius, b * radius]
    });
    let shadow_samples: [V; 16] = std::array::from_fn(|i| {
        let [a, b, r] = disk[i];
        let radius = r.sqrt() * shadow_scale * 0.005;
        [a * radius, b * radius, 0.003 * r]
    });
    let shade = |x: usize, y: usize| {
        let h = pixels[y * n + x];
        if h.mat == 0 {
            return [0.; 4];
        }
        let hair = matches!(h.mat, 4 | 5);
        let eye = matches!(h.mat, 2 | 9);
        let skin = matches!(h.mat, 1 | 6);
        let norm = h.n;
        let mut base = h.rgb;
        if skin {
            let maps = &sc.actor.objects[base[2] as usize].skin_maps;
            base = match maps {
                Some(m) => sc.paint.surface(m, base[0], base[1], false),
                None => sc.paint.skin(&sc.actor.maps, base[0], base[1]),
            };
        } else if h.mat == 2 {
            base = sc
                .paint
                .iris(&sc.actor.maps, base[0], base[1], dot(h.p, sc.eyes[1]) < 0.);
        }
        let mut shine = 0.;
        if eye {
            let [l, t, r, b] = bounds[usize::from(dot(h.p, sc.eyes[1]) > 0.)];
            let dx = (x as f32 - l * 0.52 - r * 0.48) * 300. / nf;
            let dy = (y as f32 - t * 0.59 - b * 0.41) * 300. / nf;
            if h.mat == 9 {
                base = [175., 169., 162.]
            }
            shine = 156. * (-(dx * dx + dy * dy) / 1.04).exp()
                + 89. * (-((dx + 3.).powi(2) + dy * dy) / 0.84).exp();
            base = mul(base, 0.91);
            shine *= 1.20
        }
        let mut ao = 0.;
        for &[dx, dy] in &ambient_samples {
            let ix = (x as f32 + 0.5 + dx) as usize;
            let iy = (y as f32 + 0.5 + dy) as usize;
            if ix < n && iy < n {
                let delta = sub(pixels[iy * n + ix].p, h.p);
                let d = dot(delta, delta);
                if d < 0.0016 {
                    ao += (dot(norm, delta) / d.max(1e-9).sqrt() - 0.075).max(0.)
                        * (1. - d / 0.0016)
                        / 24.
                }
            }
        }
        let mut visibility = (1. - ao * if skin { 1.95 } else { 1.42 }).clamp(0.31, 1.);

        let metal = if h.mat >= GARMENT { h.metal } else { 0. };
        let mut out = mul(
            base,
            if skin || hair {
                0.375
            } else {
                0.335 * (1. - metal)
            },
        );
        if skin {
            out = add(out, [0., 1., 3.])
        }
        for (l, (sv, dep)) in sc.lights.iter().zip(&shadows) {
            let [sx, sy, z] = sv.project(h.p);
            let mut occ = 0.;
            let count = if l.key { 16 } else { 8 };
            for &[dx, dy, bias] in &shadow_samples[..count] {
                let ix = (sx + dx) as usize;
                let iy = (sy + dy) as usize;
                if ix < shadow_size
                    && iy < shadow_size
                    && dep[iy * shadow_size + ix] < z - 0.0016 - bias
                {
                    occ += 1. / count as f32
                }
            }
            let dir = unit(sub(l.dir, h.p));
            let nd = if hair {
                dot(norm, dir).abs()
            } else {
                dot(norm, dir)
            };
            let wrap = if skin { 0.20 } else { 0.035 };
            let diffuse = ((nd + wrap) / (1. + wrap)).max(0.);
            let hal = unit(add(dir, [0., 0., -1.]));
            let glint = dot(norm, hal).max(0.);
            let spec = if hair {
                glint.powi(12) * 32.
            } else if eye {
                0.
            } else if skin {
                let smooth = (1. - h.rough).clamp(0., 1.);
                glint.powf(12. + smooth * 29.) * (7. + 18. * smooth + 48. * h.metal)
                    + glint.powf(54. + smooth * 128.) * 72. * smooth * smooth
            } else {
                glint.powi(36) * 30. + glint.powf(16. + (1. - h.rough) * 100.) * h.metal * 235.
            };
            let gain = l.power
                * if l.key {
                    let falloff = if skin {
                        (1.03 - 0.7 * h.p[1]).clamp(0.85, 1.25)
                    } else {
                        1.
                    };
                    (1. - occ * 0.77) * falloff
                } else if l.rim {
                    (1. - 0.997 * occ) * if hair { 1.20 } else { 1.05 }
                } else {
                    0.72 * (1. - occ * 0.65)
                };
            let reflected = if metal > 0. {
                let smooth = 1. - h.rough;
                (0.22 + 0.78 * smooth) * glint.powf(18. + 130. * smooth) * 0.42
            } else {
                0.
            };
            for i in 0..3 {
                let tint = if l.key {
                    0.36 + 0.64 * l.rgb[i]
                } else {
                    l.rgb[i]
                };
                let rim = if l.rim {
                    diffuse.powi(2) * if hair { 145. } else { 94. }
                } else {
                    0.
                };
                let mut diffuse_light =
                    base[i] * diffuse * if l.rim { 0.42 } else { 0.96 } + spec + rim;
                if skin {
                    diffuse_light = if l.key {
                        base[i] * diffuse * 0.9 + spec * 1.5
                    } else if l.rim {
                        diffuse_light * 1.75
                    } else {
                        diffuse_light * 1.2
                    };
                } else if hair {
                    diffuse_light =
                        diffuse_light * (0.62 + 0.38 * l.rgb[i]) + if l.rim { 30. } else { 4. };
                }
                out[i] +=
                    gain * tint * (diffuse_light + metal * (base[i] * reflected - diffuse_light));
            }
        }
        if eye {
            out = add(mul(base, 0.46), mul(out, 0.32))
        }
        if h.mat == 2 && sc.actor.glow > 0. {
            visibility = visibility.max(0.8);
            out = add(out, mul(base, 0.10))
        }
        if skin {
            // Nearby lash lines occlude the lid fold. Scale the
            // contact radius by projected size, not texture resolution.
            let mut cover = 0f32;
            let reach = (view.scale * 0.013).ceil() as isize;
            for dx in [-reach / 2, 0, reach / 2] {
                if let Some(&edge) = eyelids.get(x.wrapping_add_signed(dx))
                    && edge < n
                    && edge > y
                {
                    let t = (edge - y) as f32 / view.scale;
                    cover =
                        cover.max((-(t / 0.009).powi(2)).exp() * if dx == 0 { 1. } else { 0.65 });
                }
            }
            visibility *= 1. - 0.21 * cover;
        }
        if skin || hair {
            for l in &sc.lights {
                if !l.rim {
                    continue;
                }
                let d = unit(l.dir);
                let mut edge = 0f32;
                for k in 1..=6 {
                    let px = (x as f32 + d[0] * k as f32 * nf / 300.) as usize;
                    let py = (y as f32 - d[1] * k as f32 * nf / 300.) as usize;
                    if px < n && py < n && pixels[py * n + px].p[2] > h.p[2] + 0.05 {
                        edge += 1. / 6.
                    }
                }
                out = add(
                    out,
                    mul(
                        l.rgb,
                        edge.powi(2) * l.power * if hair { 160. } else { 41. },
                    ),
                );
            }
        }
        if h.mat >= GARMENT && sc.actor.garments[h.mat - GARMENT].subsurface {
            // Approximate indirect scatter inside the mouth. Multiplying
            // baked occlusion by full screen-space AO crushes the enamel.
            out = add(out, mul(base, 0.34));
            visibility = visibility.max(0.8);
        } else if h.mat >= GARMENT {
            // Preserve the dyed base in shade. Smooth metals pick up a broader
            // reflection of the stage even outside the direct specular lobe.
            let rx = -2. * norm[2] * norm[0];
            let ry = -2. * norm[2] * norm[1];
            let reflection = (1. - h.rough) * (ry.max(0.).powi(4) + 0.33 * rx.powi(8));
            out = add(
                mul(out, 0.65 + 0.14 * h.metal),
                mul(base, 0.15 + metal * (0.05 + 2.4 * reflection)),
            );
        }
        if hair && let Some(l) = sc.lights.iter().find(|l| l.rim) {
            let d = unit(l.dir);
            let side = (dot(unit([h.p[0], h.p[1], 0.]), unit([d[0], d[1], 0.]))).max(0.);
            let shine = (1. - norm[2].abs()).clamp(0., 1.);
            out = add(out, mul(l.rgb, side.powi(4) * shine * 68.));
        }
        visibility *= 1. - (if eye { 0.49 } else { 0.79 }) * h.mask;
        if eye {
            out = mul(out, 1.14);
            shine *= 2.1;
        }
        if skin || hair {
            // Compress bright skin highlights with a shared gain to retain
            // their hue. Light strands reflect more neutral incident light.
            let luminance = dot(out, [0.213, 0.715, 0.072]);
            if skin {
                let gain = 1. - 0.23 * ((luminance - 115.) / 90.).clamp(0., 1.);
                out = mul(add(mul(out, 1.12), [-12.; 3]), gain);
            } else {
                let amount = (base[1] / 230.).clamp(0., 0.55);
                out = add(mul(out, 1. - amount), mul([luminance; 3], amount));
            }
        }
        if h.mat == 8 {
            out = mul(out, 0.88 + 0.23 * norm[0].abs());
            out = add(out, mul([19., 21., 19.], (-norm[2]).max(0.).powi(3)))
        }
        let mut color = [0.; 4];
        for i in 0..3 {
            let lit = (out[i] * visibility + shine * (1. - h.mask * 0.6) - 10.).max(0.);
            // Add emission after shadows, in approximately linear light.
            color[i] = if h.emission[i] == 0 {
                lit
            } else {
                (lit * lit + (h.emission[i] as f32).powi(2)).sqrt()
            }
            .min(255.)
        }
        color[3] = 255.;
        color
    };
    let sample_pixel = |x: usize, y: usize| {
        let mut sum = [0.; 4];
        for j in 0..ss {
            for i in 0..ss {
                let p = shade(x * ss + i, y * ss + j);
                for c in 0..4 {
                    sum[c] += p[c]
                }
            }
        }
        let count = (sum[3] / 255.).max(1.);
        Rgba([
            (sum[0] / count) as u8,
            (sum[1] / count) as u8,
            (sum[2] / count) as u8,
            (sum[3] / (ss * ss) as f32
                * super::layout::fade(y as f32 * 450. / (height as f32 * 32.))) as u8,
        ])
    };
    let mut result = RgbaImage::new(width as u32, height as u32);
    std::thread::scope(|scope| {
        let rows = height.div_ceil(6);
        for (j, strip) in result.as_mut().chunks_mut(rows * width * 4).enumerate() {
            let sample = &sample_pixel;
            scope.spawn(move || {
                for (k, px) in strip.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    px.copy_from_slice(&sample(k % width, k / width + rows * j).0)
                }
            });
        }
    });
    Ok((result, landmarks))
}

#[test]
fn fur_uses_separate_strand_and_cloth_coordinates_in_both_passes() {
    use super::super::bank::Catalog;
    use super::tests::{fixture, parameters};
    let mut actor = fixture();
    paint(
        &mut actor,
        &Catalog::default().assets(),
        &serde_json::json!({}),
        &parameters(),
    )
    .unwrap();
    let strip = |a, b| RgbaImage::from_fn(2, 1, |x, _| Rgba(if x == 0 { a } else { b }));
    actor.garments.push(Garment {
        subsurface: false,
        layers: [
            strip([0; 4], [255; 4]),
            strip([0; 4], [255, 0, 0, 255]),
            strip([0, 255, 0, 255], [0; 4]),
        ],
        cutout: false,
        glow: None,
        fur: Some(Fur {
            palette: [[1., 0., 0.], [1.; 3], [1.; 3]],
            secondary: [0., 1., 0.],
            secondary_weight: 1.,
            color_id: 1.,
            depth: 1.,
            roughness: 0.5,
            roughness_id: 0.5,
            soften_max: 2.5,
            soften_min: 0.6,
            fresnel: 3.,
        }),
    });
    let mut mesh = Mesh::default();
    for j in 0..3 {
        for (x, y) in [(0., 0.), (1., 0.), (0., 1.)] {
            mesh.p.push([j as f32 + x, -y, 0.]);
            mesh.n.push([0., 0., -1.]);
            mesh.uv.push([if j == 2 { 0.75 } else { 0.25 }, 0.5]);
            mesh.fur_uv.push([0.75, 0.5, if j == 1 { 1. } else { 0. }]);
        }
        mesh.faces.push(([3 * j, 3 * j + 1, 3 * j + 2], GARMENT));
    }
    actor.objects = vec![mesh];
    check(&actor).unwrap();
    let mut scene = Scene {
        paint: actor.paint.take().unwrap(),
        actor,
        lights: vec![],
        eyes: [[0.; 3]; 2],
        origin: [0.; 3],
    };
    let view = View {
        axes: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        scale: 1.,
        x: 0.,
        y: 0.,
        dist: 0.,
    };
    let mut hits = [Hit::default(); 9];
    let mut depth = [f32::INFINITY; 9];
    raster::<false>(&scene, &view, 3, &mut hits, &mut []).unwrap();
    raster::<true>(&scene, &view, 3, &mut [], &mut depth).unwrap();
    assert_eq!(hits[0].rgb, [255., 0., 0.]);
    assert_eq!(hits[0].rough, 0.375);
    assert_eq!(hits[1].rgb, [0., 255., 0.]);
    assert_eq!(hits[2].mat, 0);
    assert_eq!(&depth[..3], &[0., 0., f32::INFINITY]);
    scene.actor.objects[0].fur_uv.clear();
    assert!(check(&scene.actor).is_err());
}

#[test]
fn garment_layers_do_not_alias_face_maps_or_each_other() {
    use super::super::bank::Catalog;
    use super::tests::{fixture, parameters};
    use serde_json::json;
    let mut actor = fixture();
    paint(
        &mut actor,
        &Catalog::default().assets(),
        &json!({}),
        &parameters(),
    )
    .unwrap();
    let mut mesh = Mesh::default();
    // The last ID also exceeds the length of the face atlas.
    for j in 0..24 {
        let color = [j as u8 * 6, 90, 150, if j == 5 { 0 } else { 255 }];
        actor.garments.push(Garment {
            subsurface: false,
            fur: None,
            layers: [color, [0, 128, 0, 128], [j as u8, 150, 250, 255]]
                .map(|pixel| RgbaImage::from_pixel(1, 1, Rgba(pixel))),
            cutout: true,
            glow: (j == 3).then(|| {
                (
                    RgbaImage::from_pixel(1, 1, Rgba([64, 0, 0, 255])),
                    [0., 1., 0.],
                )
            }),
        });
        let start = mesh.p.len();
        for (x, y) in [(0., 0.), (1., 0.), (0., 1.), (1., 1.)] {
            mesh.p.push([j as f32 + x, -y, 0.]);
            mesh.n.push([0., 0., -1.]);
            mesh.uv.push([x, y]);
        }
        mesh.faces.extend([
            ([start, start + 1, start + 2], GARMENT + j),
            ([start + 2, start + 1, start + 3], GARMENT + j),
        ]);
    }
    actor.objects = vec![mesh];
    check(&actor).unwrap();
    let scene = Scene {
        paint: actor.paint.take().unwrap(),
        actor,
        lights: vec![],
        eyes: [[0.; 3]; 2],
        origin: [0.; 3],
    };
    let view = View {
        axes: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
        scale: 1.,
        x: 0.,
        y: 0.,
        dist: 0.,
    };
    let mut hits = vec![Hit::default(); 24 * 24];
    let mut depth = vec![f32::INFINITY; 24 * 24];
    raster::<false>(&scene, &view, 24, &mut hits, &mut []).unwrap();
    raster::<true>(&scene, &view, 24, &mut [], &mut depth).unwrap();
    for j in 0..24 {
        assert_eq!(depth[j].is_infinite(), j == 5);
        if j == 5 {
            assert_eq!(hits[j].mat, 0);
            continue;
        }
        assert_eq!(hits[j].mat, GARMENT + j);
        assert_eq!(hits[j].rgb, [j as f32 * 6., 90., 150.]);
        assert_eq!(hits[j].metal, j as f32 / 255.);
        assert_eq!(hits[j].emission, if j == 3 { [0, 127, 0] } else { [0; 3] });
    }
    let mut actor = scene.actor;
    actor.garments.pop();
    assert!(check(&actor).is_err());
}
