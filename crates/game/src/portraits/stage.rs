use super::{
    A, Catalog, R, get,
    render::{Input, Light},
};
use gatekit_packages::lsf;
use std::collections::BTreeMap;

type Point = [f32; 3];
fn vector(s: &str) -> R<Point> {
    let mut iter = s.split_whitespace().map(str::parse::<f32>);
    let [Some(Ok(x)), Some(Ok(y)), Some(Ok(z)), None] = std::array::from_fn(|_| iter.next()) else {
        return Err(format!("invalid vector {s}").into());
    };
    if ![x, y, z].iter().all(|n| n.is_finite()) {
        return Err("non-finite vector".into());
    }
    Ok([x, y, z])
}

pub struct Stage(BTreeMap<String, Vec<(Point, A)>>);
impl Stage {
    pub fn fingerprint(&self, marker: &str) -> R<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let input = self.setup(marker)?;
        let mut hash = Sha256::new();
        for x in input.camera.into_iter().chain([input.fov]) {
            hash.update(x.to_le_bytes());
        }
        for l in input.lights {
            for x in l.position.into_iter().chain(l.rgb).chain([l.intensity]) {
                hash.update(x.to_le_bytes());
            }
            hash.update([l.key as u8, l.rim as u8]);
        }
        Ok(hash.finalize().into())
    }

    pub fn read(c: &Catalog) -> R<Self> {
        let mut stage = Self(BTreeMap::new());
        for path in c.paths().filter(|p| {
            p.contains("/levels/sys_portraitplayerrace_a/")
                && (p.contains("/triggers/") || p.contains("/lights/"))
                && p.ends_with(".lsf")
        }) {
            let rows = lsf::decode(&c.read(path)?.1)?;
            for t in rows.iter().filter(|n| n.name == "Transform") {
                let Some(obj) = t
                    .parent
                    .and_then(|i| rows.get(i))
                    .filter(|n| n.name == "GameObjects")
                else {
                    continue;
                };
                let name = get(&obj.attrs, "Name").to_ascii_lowercase();
                if name.starts_with("icon_")
                    || name.starts_with("camera_icon_")
                    || name.starts_with("light_")
                {
                    let mut attrs = obj.attrs.clone();
                    if name.starts_with("light_")
                        && let Some((base, _)) = c.roots.get(get(&attrs, "TemplateName"))
                    {
                        for k in ["LightType", "Enabled", "Color", "Intensity"] {
                            if let Some(value) = base.get(k) {
                                attrs.entry(k.to_owned()).or_insert_with(|| value.clone());
                            }
                        }
                    }
                    stage
                        .0
                        .entry(name)
                        .or_default()
                        .push((vector(get(&t.attrs, "Position"))?, attrs));
                }
            }
        }
        Ok(stage)
    }
    pub fn setup(&self, marker: &str) -> R<Input> {
        let name = marker.to_ascii_lowercase();
        let one = |k: &str| match self.0.get(k).map(Vec::as_slice) {
            Some([r]) => Ok(r),
            _ => Err(format!("missing or ambiguous stage marker {k}")),
        };
        let origin = one(&name)?.0;
        let relative = |p: Point| std::array::from_fn(|i| p[i] - origin[i]);
        let (camera, attr) = one(&format!("camera_{name}"))?;
        let mut input = Input {
            camera: relative(*camera),
            fov: get(attr, "FOV").parse()?,
            ..Default::default()
        };
        let label = name.strip_prefix("icon_").ok_or("invalid icon marker")?;
        let mut prefix = format!("light_{label}_");
        // Some stock stages pluralize the race only on the camera and marker.
        if !self.0.keys().any(|k| k.starts_with(&prefix))
            && let Some((race, body @ ("male" | "female"))) = label.rsplit_once('_')
            && let Some(single) = race.strip_suffix('s')
            && !self.0.contains_key(&format!("icon_{single}_{body}"))
        {
            prefix = format!("light_{single}_{body}_");
        }
        for (key, rows) in &self.0 {
            let Some(label) = key.strip_prefix(&prefix) else {
                continue;
            };
            if label.starts_with("strong_") {
                continue;
            }
            for (p, a) in rows {
                if get(a, "LightType") != "2" || get(a, "Enabled") == "0" {
                    continue;
                }
                // Another set can reuse the same names on a distant stage.
                // Assign matching lights to the closest stage in the floor plane.
                let distance = |q: Point| (p[0] - q[0]).hypot(p[2] - q[2]);
                if self.0.iter().any(|(k, markers)| {
                    k.starts_with("icon_")
                        && markers.iter().any(|(q, _)| distance(*q) < distance(origin))
                }) {
                    continue;
                }
                input.lights.push(Light {
                    position: relative(*p),
                    rgb: vector(get(a, "Color"))?,
                    intensity: get(a, "Intensity").parse()?,
                    key: label.starts_with("key"),
                    rim: label.starts_with("rim"),
                });
            }
        }
        if input.lights.is_empty() {
            return Err(format!("no lights for {marker}").into());
        }
        Ok(input)
    }
}
