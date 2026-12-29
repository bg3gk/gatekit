use super::super::bank::{A, Catalog};
use super::*;
use serde_json::json;

fn texture(rgba: [u8; 4]) -> Arc<RgbaImage> {
    Arc::new(RgbaImage::from_pixel(4, 4, Rgba(rgba)))
}

pub(super) fn fixture() -> Input {
    let mut head = Mesh::default();
    for (x, y, z, w, h, mat) in [
        (0., 0., 0.02, 0.09, 0.125, 1),
        (-0.04, 0., 0., 0.009, 0.007, 2),
        (0.04, 0., 0., 0.009, 0.007, 2),
    ] {
        let i = head.p.len();
        for (u, v) in [(0., 0.), (0., 1.), (1., 1.), (1., 0.)] {
            head.p
                .push([x + (u * 2. - 1.) * w, y + (v * 2. - 1.) * h, z]);
            head.n.push([0., 0., -1.]);
            head.uv.push([u, v]);
        }
        head.faces
            .extend([([i, i + 1, i + 2], mat), ([i, i + 2, i + 3], mat)]);
    }
    // A slanted silhouette crosses the subpixel sample grid independently
    // of how the camera rounds the face centre.
    head.p[1][0] += 0.02;
    let mut input = Input {
        objects: vec![head],
        camera: [0., 0., -1.2],
        fov: 20.,
        lights: vec![Light {
            position: [0., 0., -1.],
            rgb: [1.; 3],
            intensity: 12000.,
            key: true,
            rim: false,
        }],
        ..Input::default()
    };
    for i in [1, 2, 3, 5, 6, 11, 12] {
        input.maps[i] = Some(texture(if i == 6 {
            [0, 128, 0, 128]
        } else {
            [160, 50, 23, 255]
        }));
    }
    input
}

pub(super) fn parameters() -> A {
    A::from([
        ("Hair_Color".into(), "0.1 0.2 0.3".into()),
        ("Eyes_IrisColour".into(), "0 0 1".into()),
        ("Eyes_ScleraColour".into(), "1 1 1".into()),
        ("MelaninColor".into(), "0.5 0.1 0.1".into()),
        ("HemoglobinColor".into(), "0.3 0.1 0.1".into()),
    ])
}

#[test]
fn head_roughness_follows_shading_mask_and_clea() {
    let mut input = fixture();
    let mut params = parameters();
    params.insert("LipsMakeupRoughness".into(), "0.25".into());
    paint(
        &mut input,
        &Catalog::default().assets(),
        &json!({}),
        &params,
    )
    .unwrap();
    input.maps[27] = Some(texture([102, 0, 0, 0]));
    for (mask, expected) in [
        ([255, 0, 0, 0], 0.4),
        ([0, 0, 0, 0], 1.),
        ([255, 0, 255, 0], 0.25),
        ([255, 255, 255, 0], 0.8),
    ] {
        input.maps[5] = Some(texture(mask));
        let actual = input
            .paint
            .as_ref()
            .unwrap()
            .roughness(&input.maps, 0.5, 0.5);
        assert!((actual - expected).abs() < 1e-5);
    }
}

#[test]
fn stage_without_a_rim_produces_straight_coverage() -> Result<(), String> {
    let mut input = fixture();
    paint(
        &mut input,
        &Catalog::default().assets(),
        &json!({}),
        &parameters(),
    )?;
    let p = portrait(input)?;
    assert_eq!(p.image.dimensions(), (256, 256));
    assert_eq!(p.image.get_pixel(0, 0).0, [0; 4]);
    let rgb = p.image.get_pixel(p.center as u32, p.eye_y as u32).0;
    assert_eq!(rgb[3], 255);
    assert!(rgb[0] > rgb[1]);
    assert!(
        p.image
            .pixels()
            .any(|px| px[3] > 0 && px[3] < 255 && px[0] > rgb[0] / 2)
    );
    Ok(())
}

#[test]
fn missing_geometry_or_masks_fail_before_drawing() {
    let mut input = fixture();
    input.objects[0].faces[0].0[0] = usize::MAX;
    assert!(portrait(input).is_err());
    let mut input = fixture();
    input.maps[3] = None;
    assert!(
        paint(
            &mut input,
            &Catalog::default().assets(),
            &json!({}),
            &parameters()
        )
        .is_err()
    );
    let mut input = fixture();
    input.objects[0].faces.truncate(2);
    assert!(portrait(input).is_err());
}

#[test]
fn override_only_applies_to_the_current_record() -> Result<(), String> {
    let mut c = Catalog::default();
    c.choices
        .insert("script".into(), A::from([("_params".into(), "one".into())]));
    c.choices.insert(
        "one".into(),
        A::from([
            ("ParameterName".into(), "Hair_Color".into()),
            ("ParameterValue".into(), "1;1;1".into()),
        ]),
    );
    let mut input = fixture();
    paint(
        &mut input,
        &c.assets(),
        &json!({"script":["script"]}),
        &parameters(),
    )?;
    assert!(input.hair.iter().all(|x| *x > 254.));
    paint(&mut input, &c.assets(), &json!({}), &parameters())?;
    assert!(input.hair.iter().all(|x| *x < 200.));
    assert!(
        paint(
            &mut input,
            &c.assets(),
            &json!({"script":["missing"]}),
            &parameters()
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn origin_ink_can_be_disabled_by_an_explicit_choice() -> Result<(), String> {
    let mut input = fixture();
    let mut params = parameters();
    params.extend(A::from([
        (String::from("TattooIntensity"), String::from("1")),
        ("TattooColor".into(), "0 0 1".into()),
        ("TattooIndex".into(), "0".into()),
        ("TattooAtlas".into(), "atlas".into()),
    ]));
    input.maps[30] = Some(texture([255, 0, 0, 0]));
    input.maps[5] = Some(texture([255, 0, 0, 0]));
    let c = Catalog::default();
    paint(&mut input, &c.assets(), &json!({}), &params)?;
    let sample = |input: &Input| input.paint.as_ref().unwrap().skin(&input.maps, 0.5, 0.5);
    assert!(sample(&input)[2] > 254.);
    let off = json!({"materials":[{"slot":"Tattoo","preset":"none","values":[0.0]}]});
    paint(&mut input, &c.assets(), &off, &params)?;
    assert!(sample(&input)[2] < 254.);
    Ok(())
}

#[test]
fn cosmetics_select_the_mask_channel_and_tile() -> Result<(), String> {
    let mut input = fixture();
    let mut c = Catalog::default();
    c.items.insert(
        "pattern".into(),
        super::super::bank::Item {
            a: A::new(),
            rows: vec![
                (
                    "Vector4Parameters".into(),
                    A::from([
                        ("Parameter".into(), "TattooIntensity".into()),
                        ("Value".into(), "0 1 0 0".into()),
                    ]),
                ),
                (
                    "ScalarParameters".into(),
                    A::from([
                        ("Parameter".into(), "TattooIndex".into()),
                        ("Value".into(), "6".into()),
                    ]),
                ),
            ],
            pack: 0,
            bank: String::new(),
        },
    );
    c.choices.insert(
        "ink".into(),
        A::from([("Color".into(), "#FF1100FF".into())]),
    );
    let actor = json!({"materials":[{"slot":"Tattoo","preset":"pattern","secondary":"ink","values":[1.0]}]});
    let mut atlas = RgbaImage::new(4, 4);
    atlas.put_pixel(2, 1, Rgba([0, 255, 0, 255]));
    input.maps[30] = Some(Arc::new(atlas));
    input.maps[5] = Some(texture([255, 0, 0, 0]));
    paint(&mut input, &c.assets(), &actor, &parameters())?;
    let p = input.paint.as_ref().unwrap();
    let v = p.skin(&input.maps, 0.5, 0.5);
    assert!(v[0] < 18. && v[2] > 254.);
    input.maps[5] = Some(texture([0; 4]));
    assert!(p.skin(&input.maps, 0.5, 0.5)[0] > 18.);
    c.choices.clear();
    assert!(paint(&mut input, &c.assets(), &actor, &parameters()).is_err());
    Ok(())
}
