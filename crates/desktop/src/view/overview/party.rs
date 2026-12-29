use super::*;

const GAP: f32 = 5.;
const MAX_SIDE: f32 = 130.;
const CROP: f32 = 0.20;

/// Fit square layers into the measured area below the title. Prefer a single
/// row on ties and right-align the last partial row.
fn tiles(width: f32, height: f32, count: usize) -> Vec<(f32, f32, f32)> {
    let fit = |space: f32, n: usize| (space + GAP) / n as f32 - GAP;
    let mut best = 0.;
    let mut columns = 1;
    for rows in 1..=count {
        let across = count.div_ceil(rows);
        // Only the bottom row extends past the screenshot's clipping edge.
        let vertical = (height - GAP * (rows - 1) as f32) / (rows as f32 - CROP);
        let side = fit(width, across).min(vertical).min(MAX_SIDE);
        if side > best {
            best = side;
            columns = across;
        }
    }
    (0..count)
        .map(|index| {
            let row = index / columns;
            let end = ((row + 1) * columns).min(count);
            let right = (end - index - 1) as f32 * (best + GAP);
            let bottom = ((count - 1) / columns - row) as f32 * (best + GAP);
            (right, bottom - best * CROP, best)
        })
        .collect()
}

fn description(save: &Value, host: Option<usize>, order: usize) -> String {
    // Save metadata can move an avatar to the front. party_index is its
    // original position in this revision, including any omitted summons.
    let member = save
        .items("party")
        .iter()
        .find(|m| m["party_index"].as_u64() == Some(order as u64))
        .unwrap_or(&Value::Null);
    let title = if host == Some(order) && !save.s("character").is_empty() {
        save.s("character").to_owned()
    } else {
        match member.s("origin") {
            "Laezel" => tr("game.lae_zel"),
            "DarkUrge" | "Dark Urge" => tr("game.dark_urge"),
            "" | "Generic" => member.s("race").to_owned(),
            name => name.to_owned(),
        }
    };
    [title, i18n::field(member.s("class"))]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ")
}

pub(super) fn portraits(
    save: &Value,
    host: Option<usize>,
    layers: Vec<Option<crate::artwork::Portrait>>,
) -> ContainerQuery {
    let members = layers
        .into_iter()
        .enumerate()
        .filter_map(|(order, image)| {
            let image = image?;
            let id = SharedString::from(format!("portrait-{}-{order}", save.s("version_key")));
            Some((id, image, description(save, host, order)))
        })
        .collect::<Vec<_>>();
    container_query(move |available, _, _| {
        let scale = f32::from(unit(1.));
        let positions = tiles(
            f32::from(available.width) / scale,
            f32::from(available.height) / scale,
            members.len(),
        );
        // Paint every shadow first so neighbours never shade each other's faces.
        let shadows =
            members
                .iter()
                .zip(&positions)
                .map(|((_, portrait, _), &(right, bottom, side))| {
                    let pad = side * crate::artwork::Portrait::SHADOW_MARGIN;
                    img(portrait.shadow.clone())
                        .absolute()
                        .right(unit(right - pad))
                        .bottom(unit(bottom - pad))
                        .size(unit(side + pad * 2.))
                });
        div().size_full().relative().children(shadows).children(
            members
                .into_iter()
                .zip(positions)
                .map(|((id, image, text), (right, bottom, side))| {
                    div()
                        .id(id)
                        .absolute()
                        .right(unit(right))
                        .bottom(unit(bottom))
                        .size(unit(side))
                        .when(!text.is_empty(), |v| {
                            v.tooltip(move |_, cx| cx.new(|_| Tip(text.clone())).into())
                        })
                        .child(
                            img(image.image)
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        )
                }),
        )
    })
    .flex_1()
    .min_h_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn party_fits_without_overlap() {
        assert!(tiles(300., 110., 0).is_empty());
        assert_eq!(
            tiles(540., 110., 4),
            [
                (405., -26., 130.),
                (270., -26., 130.),
                (135., -26., 130.),
                (0., -26., 130.)
            ]
        );
        for (width, height, count) in [
            (138., 106., 1),
            (180., 106., 2),
            (265., 102., 4),
            (310., 145., 9),
            (220., 106., 64),
        ] {
            let layout = tiles(width, height, count);
            assert_eq!(layout.len(), count);
            for (i, &(x, y, side)) in layout.iter().enumerate() {
                assert!(side > 0. && x >= 0. && y >= -side * CROP);
                assert!(x + side <= width + 0.01 && y + side <= height + 0.01);
                for &(other_x, other_y, _) in &layout[..i] {
                    assert!((x - other_x).abs().max((y - other_y).abs()) >= side + GAP - 0.01);
                }
            }
        }
    }

    #[core::prelude::v1::test]
    fn tooltips_follow_original_party_members_even_with_holes() {
        let save = json!({"character":"Tav","party":[
            {"party_index":3,"origin":"Generic","race":"Elf","class":"Wizard"},
            {"party_index":0,"origin":"Gale","class":"Bard"},
            {"party_index":1,"origin":"Astarion"},
            {"party_index":2,"origin":"Wyll"}
        ]});
        assert_eq!(description(&save, Some(3), 0), "Gale  ·  Bard");
        assert_eq!(description(&save, Some(3), 2), "Wyll");
        assert_eq!(description(&save, Some(3), 3), "Tav  ·  Wizard");
        assert_eq!(description(&save, None, 3), "Elf  ·  Wizard");
    }
}
