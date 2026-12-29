use super::{A, Assets, Item, R, ZERO, get, render::Garment, texture};
use image::RgbaImage;
use std::collections::BTreeMap;

type Color = [f32; 3];

fn color(value: &str) -> R<Color> {
    let mut words = value.split_whitespace();
    let mut rgb = [0f32; 3];
    for v in &mut rgb {
        *v = words
            .next()
            .ok_or("missing garment colour component")?
            .parse()?;
        if !v.is_finite() || *v < 0. {
            return Err("invalid garment colour".into());
        }
    }
    if words.next().is_some() {
        return Err("extra garment colour component".into());
    }
    Ok(rgb)
}

pub enum Source {
    Virtual {
        layers: [RgbaImage; 3],
        cutout: bool,
    },
    Fur,
}

pub fn apply(
    db: &Assets,
    material: &Item,
    dye: &str,
    defaults: Option<&A>,
    source: Source,
) -> R<Garment> {
    let mut palette = BTreeMap::new();
    let mut mask = None;
    let mut glowmap = None;
    let mut multiplier = 1f32;
    for (kind, p) in &material.rows {
        if !matches!(get(p, "Enabled"), "1" | "true") {
            continue;
        }
        let label = get(p, "ParameterName");
        match (kind.as_str(), label) {
            ("Vector3Parameters", _) => {
                palette.insert(label, color(get(p, "Value"))?);
            }
            ("Texture2DParameters", "MSKColor" | "MSKcloth") => {
                mask = Some((texture::load(db, get(p, "ID"))?, label == "MSKcloth"));
            }
            ("Texture2DParameters", "Glowmap") => {
                glowmap = Some(texture::load(db, get(p, "ID"))?);
            }
            ("ScalarParameters", "GlowMultiplier") => {
                multiplier = get(p, "Value")
                    .parse()
                    .map_err(|_| "invalid garment glow multiplier")?;
                if !multiplier.is_finite() || multiplier < 0. {
                    return Err("invalid garment emission".into());
                }
            }
            _ => {}
        }
    }
    let mut preset = |id: &str| -> R<()> {
        if id.is_empty() || id == ZERO {
            return Ok(());
        }
        let item = db.item(id).ok_or_else(|| format!("missing dye {id}"))?;
        for (kind, p) in &item.rows {
            if kind == "Vector3Parameters" && matches!(get(p, "Enabled"), "1" | "true") {
                palette.insert(get(p, "Parameter"), color(get(p, "Value"))?);
            }
        }
        Ok(())
    };
    if let Some(a) = defaults {
        preset(get(a, "default_colour"))?;
        preset(get(a, "forced_colour"))?;
    }
    preset(dye)?;
    if (dye.is_empty() || dye == ZERO)
        && let Some(a) = defaults
        && !a.contains_key("forced_colour")
    {
        for (k, v) in a {
            if let Some(label) = k.strip_prefix("colour.") {
                palette.insert(label, color(v)?);
            }
        }
    }
    let Source::Virtual { mut layers, cutout } = source else {
        let parameter = |kind: &str, name: &str| {
            material
                .rows
                .iter()
                .find(|(tag, row)| {
                    tag == kind
                        && get(row, "ParameterName") == name
                        && matches!(get(row, "Enabled"), "1" | "true")
                })
                .map(|(_, row)| row)
                .ok_or_else(|| format!("missing fur parameter {name}"))
        };
        let scalar = |name: &str| -> R<f32> {
            let v: f32 = get(parameter("ScalarParameters", name)?, "Value").parse()?;
            if !v.is_finite() {
                return Err(format!("invalid fur parameter {name}").into());
            }
            Ok(v)
        };
        let map =
            |name: &str| texture::load(db, get(parameter("Texture2DParameters", name)?, "ID"));
        let fur = super::render::Fur {
            palette: ["Color_01", "Color_02", "Color_03"]
                .map(|name| palette.get(name).copied().unwrap_or([1.; 3])),
            secondary: *palette
                .get("Secondary_Color")
                .ok_or("missing secondary fur colour")?,
            secondary_weight: scalar("Secondary_Color_weight")?,
            color_id: scalar("Color_ID_Influence")?,
            depth: scalar("Depth_Influence")?,
            roughness: scalar("Roughness_Base")?,
            roughness_id: scalar("Roughness_ID_Influence")?,
            soften_max: scalar("DitherSoftenMaximum")?,
            soften_min: scalar("DitherSoftenMinimum")?,
            fresnel: scalar("OpacityFresnelPower")?,
        };
        if fur.soften_min == fur.soften_max || fur.fresnel < 0. {
            return Err("invalid fur opacity".into());
        }
        let (cloth, true) = mask.ok_or("missing fur mask")? else {
            return Err("expected MSKcloth".into());
        };
        return Ok(Garment {
            subsurface: false,
            layers: [map("Body_color_texture")?, cloth, map("IDMsk")?],
            fur: Some(fur),
            glow: None,
            cutout: false,
        });
    };
    if let Some((map, rgb)) = mask {
        tint(&mut layers[0], &map, rgb, &palette);
    }
    let glow = if let Some(map) = glowmap {
        let color = palette
            .get("GlowColor")
            .or_else(|| palette.get("GlowColour"))
            .ok_or("missing emission colour")?;
        Some((map, color.map(|v| (multiplier * v).sqrt())))
    } else {
        None
    };
    Ok(Garment {
        subsurface: get(&material.a, "SourceFile")
            .to_ascii_lowercase()
            .ends_with("/char_base_sss_extraocclusion_vt.lsf"),
        layers,
        fur: None,
        cutout,
        glow,
    })
}

// MSKColor selects palette IDs. The simpler MSKcloth binding carries
// three independent RGB weights, even if the DDS names look similar.
fn tint(img: &mut RgbaImage, mask: &RgbaImage, rgb: bool, palette: &BTreeMap<&str, Color>) {
    let keys = [
        ("Cloth_Primary", [1., 0.5, 0.]),
        ("Cloth_Secondary", [1., 0., 0.]),
        ("Cloth_Tertiary", [1., 0.5, 0.5]),
        ("Leather_Primary", [0.5, 0., 1.]),
        ("Leather_Secondary", [0., 0., 1.]),
        ("Leather_Tertiary", [0.5, 0.5, 1.]),
        ("Metal_Primary", [0., 1., 0.5]),
        ("Metal_Secondary", [0., 1., 0.]),
        ("Metal_Tertiary", [0.5, 1., 0.5]),
        ("Accent_Color", [1., 0., 0.5]),
        ("Custom_1", [0., 0.5, 1.]),
        ("Custom_2", [0.5, 1., 0.]),
    ];
    let lookup = |name| palette.get(name).copied().unwrap_or([1.; 3]);
    let gamma = |x: f32| x.powf(1. / 2.2);
    let lut = keys.map(|(name, col)| (col, lookup(name)));
    let channels = ["Color_01", "Color_02", "Color_03"].map(|name| lookup(name).map(gamma));
    // Repeated block colours share a conversion within this one material.
    let mut cache = [(u32::MAX, [0.; 3]); 256];
    let (width, height) = img.dimensions();
    for (x, y, c) in img.enumerate_pixels_mut() {
        let m = mask
            .get_pixel(
                (2 * x + 1) * mask.width() / (2 * width),
                (2 * y + 1) * mask.height() / (2 * height),
            )
            .0;
        let mut factor = [1.; 3];
        if rgb {
            for k in 0..3 {
                let t = m[k] as f32 / 255.;
                for (v, target) in factor.iter_mut().zip(channels[k]) {
                    *v += (target - *v) * t;
                }
            }
        } else {
            let key = u32::from_le_bytes([m[0], m[1], m[2], 0]);
            let entry = &mut cache[(key.wrapping_mul(0x9e3779b1) >> 24) as usize];
            if entry.0 != key {
                // CHAR_BASE dye weights have overlapping support. Accumulate
                // their linear values before encoding the sampled colour.
                let rgb = m.map(|v| v as f32 / 255.);
                let mut linear = [0.; 3];
                for (target, shade) in &lut {
                    let distance = (0..3)
                        .map(|i| (target[i] - rgb[i]).powi(2))
                        .sum::<f32>()
                        .sqrt();
                    let w = (1. - 4. / 3f32.sqrt() * distance).max(0.);
                    for j in 0..3 {
                        linear[j] += shade[j] * w;
                    }
                }
                *entry = (key, linear.map(gamma));
            }
            factor = entry.1;
        }
        for j in 0..3 {
            c[j] = (c[j] as f32 * factor[j]).round() as u8;
        }
    }
}

#[test]
fn independent_dye_masks_preserve_opacity() {
    use image::Rgba;
    let mut palette = BTreeMap::from([
        ("Metal_Primary", [0., 1., 0.]),
        ("Metal_Secondary", [0., 0., 1.]),
        ("Color_01", [1., 0., 0.]),
        ("Color_02", [0., 1., 0.]),
        ("Color_03", [0., 0., 1.]),
    ]);
    let source = RgbaImage::from_pixel(3, 1, Rgba([255, 255, 255, 72]));
    let mut image = source.clone();
    let mask = RgbaImage::from_fn(3, 1, |x, _| {
        Rgba([[0, 255, 128, 255], [0, 255, 0, 255], [0; 4]][x as usize])
    });
    tint(&mut image, &mask, false, &palette);
    assert_eq!(image.get_pixel(0, 0).0, [0, 254, 0, 72]);
    assert_eq!(image.get_pixel(1, 0).0, [0, 0, 255, 72]);
    assert_eq!(image.get_pixel(2, 0).0, [0, 0, 0, 72]);
    image = source.clone();
    tint(
        &mut image,
        &RgbaImage::from_pixel(1, 1, Rgba([0, 255, 64, 0])),
        false,
        &palette,
    );
    assert_eq!(image.get_pixel(0, 0).0, [0, 173, 172, 72]);
    palette.insert("Metal_Primary", [1.; 3]);
    let mask = RgbaImage::from_fn(3, 1, |x, _| {
        Rgba(std::array::from_fn(
            |i| if i == x as usize { 255 } else { 0 },
        ))
    });
    image = source;
    tint(&mut image, &mask, true, &palette);
    assert_eq!(
        image.as_raw(),
        &[255, 0, 0, 72, 0, 255, 0, 72, 0, 0, 255, 72]
    );
}
