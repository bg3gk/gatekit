//! Two copies of the selected row bracket one independent, on-demand spatial read.
use super::*;
use inapi::{CONTAINER, SUMMARY_LIMIT, SUMMARY_RADIUS, Summary, SummaryNearby};
use inapi::{Inspection, SectionCursor, SectionPage};

struct Sample {
    actor: Actor,
    local: u64,
    health: Result<[i32; 2], Error>,
    position: Result<[f32; 3], Error>,
}

fn selected(source: &Local, proof: world::Inspection, generation: u64) -> Result<Sample, Error> {
    in_world(source, proof, |world| {
        let (actor, local, entity) = selection(world, proof, generation)?;
        let row = Row {
            source,
            world,
            entity,
            fields: &Fields::new(proof.party),
        };
        Ok(Sample {
            actor,
            local,
            health: row.health().map_err(failure),
            position: row.position().map_err(failure),
        })
    })
    .map_err(failure)
}

fn compact(
    Nearby {
        mut rows,
        revision,
        age_micros,
        ..
    }: Nearby,
    hero: &Actor,
    center: [f32; 3],
) -> Result<SummaryNearby, Error> {
    if let Some(index) = rows.iter().position(|row| row.instance == hero.instance) {
        let own = rows.swap_remove(index);
        if own.kind != inapi::CHARACTER || own.uuid != hero.uuid {
            return Err(Error::Stale);
        }
        if [own.x, own.y, own.z] != center {
            return Err(Error::Changed);
        }
    }
    let total = rows.len() as u32;
    let distance = |row: &Found| {
        [row.x, row.y, row.z]
            .into_iter()
            .zip(center)
            .map(|(a, b)| (f64::from(a) - f64::from(b)).powi(2))
            .sum::<f64>()
    };
    rows.sort_unstable_by(|a, b| {
        distance(a)
            .total_cmp(&distance(b))
            .then_with(|| a.instance.cmp(&b.instance))
    });
    // Reserve the last slot for a usable identity, even in a crowd.
    if let Some(index) = rows
        .iter()
        .position(|row| row.kind == CONTAINER && row.uuid != [0; 16])
        && index >= SUMMARY_LIMIT
    {
        rows.swap(SUMMARY_LIMIT - 1, index);
    }
    rows.truncate(SUMMARY_LIMIT);
    Ok(SummaryNearby {
        total,
        rows,
        revision,
        age_micros,
    })
}

fn capture(
    world: u64,
    mut read: impl FnMut() -> Result<Sample, Error>,
    scan: impl FnOnce(Sphere) -> Result<Nearby, Error>,
) -> Result<(Sample, Result<SummaryNearby, Error>), Error> {
    let first = read()?;
    let nearby = first.position.and_then(|center @ [x, y, z]| {
        let found = scan(Sphere {
            x,
            y,
            z,
            radius: SUMMARY_RADIUS,
        })?;
        unchanged(world, found.world)?;
        compact(found, &first.actor, center)
    });
    let first = confirm(first, read())?;
    if matches!(nearby, Err(Error::NoWorld | Error::Stale)) {
        return Err(Error::Stale);
    }
    let nearby = first.position.and(nearby);
    Ok((first, nearby))
}

fn confirm(mut first: Sample, last: Result<Sample, Error>) -> Result<Sample, Error> {
    let last = last.map_err(|_| Error::Stale)?;
    unchanged(&first.actor, &last.actor)?;
    unchanged(first.local, last.local)?;
    first.health = compare(first.health, last.health);
    first.position = compare(first.position, last.position);
    if first.health == Err(Error::Stale) || first.position == Err(Error::Stale) {
        return Err(Error::Stale);
    }
    Ok(first)
}

pub(crate) fn summary() -> Result<Summary, Error> {
    let (world, (result, (sections, sections_error)), revision, age_micros) =
        observe(None, |source, proof, generation| {
            let result = capture(
                generation,
                || selected(source, proof, generation),
                |sphere| nearby_in(sphere, Some(generation)),
            );
            let hero = result
                .as_ref()
                .ok()
                .map(|(s, _)| (s.actor.uuid, s.actor.instance));
            let sections = crate::player::exchange::extensions::summary_sections(
                LIVE.get().ok_or(Error::Unavailable)?,
                generation,
                hero,
            );
            Ok((result, sections))
        })?;
    let (sample, nearby) = match result {
        Ok(values) => values,
        Err(e @ (Error::Unavailable | Error::Ambiguous)) => {
            return Ok(Summary {
                world,
                hero: Err(e),
                health: Err(e),
                position: Err(e),
                nearby: Err(e),
                sections,
                sections_error,
            });
        }
        Err(e) => return Err(e),
    };
    let (hero, health, position) = sample.stamp(world, revision, age_micros);
    Ok(Summary {
        world,
        hero: Ok(hero),
        health,
        position,
        nearby,
        sections,
        sections_error,
    })
}

impl Sample {
    fn stamp(
        self,
        world: u64,
        revision: u64,
        age_micros: u64,
    ) -> (Controlled, Result<Health, Error>, Result<Position, Error>) {
        (
            Controlled {
                world,
                player: self.actor.player,
                instance: self.actor.instance,
                uuid: self.actor.uuid,
                revision,
                age_micros,
            },
            self.health.map(|[current, maximum]| Health {
                current,
                maximum,
                revision,
                age_micros,
            }),
            self.position.map(|[x, y, z]| Position {
                x,
                y,
                z,
                revision,
                age_micros,
            }),
        )
    }
}

fn addressed(
    target: Target,
    mut read: impl FnMut() -> Result<Sample, Error>,
    page: impl FnOnce() -> Result<SectionPage, Error>,
) -> Result<(Sample, SectionPage), Error> {
    let first = read()?;
    if first.actor.uuid != target.uuid || first.actor.instance != target.instance {
        return Err(Error::Stale);
    }
    let page = page();
    Ok((confirm(first, read())?, page?))
}

pub(crate) fn inspect(target: Target, after: Option<SectionCursor>) -> Result<Inspection, Error> {
    let (world, (sample, page), revision, age_micros) =
        observe(Some(target.world), |source, proof, generation| {
            Ok(addressed(
                target,
                || selected(source, proof, generation),
                || {
                    crate::player::exchange::extensions::section_page(
                        LIVE.get().ok_or(Error::Unavailable)?,
                        target,
                        after,
                    )
                },
            )?)
        })?;
    let (hero, health, position) = sample.stamp(world, revision, age_micros);
    Ok(Inspection {
        hero,
        health,
        position,
        after,
        page,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORLD: u64 = (1 << 53) + 3;

    fn hero() -> Sample {
        Sample {
            actor: Actor {
                player: 2,
                instance: WORLD,
                uuid: [7; 16],
            },
            local: 23,
            health: Ok([4, 10]),
            position: Ok([0.0; 3]),
        }
    }

    fn character(instance: u64) -> Found {
        Found {
            instance,
            uuid: [7; 16],
            kind: inapi::CHARACTER,
            x: 0.0,
            y: 0.0,
            z: 0.0,
        }
    }

    #[test]
    fn inspection_never_follows_a_replacement_or_mixes_control_samples() {
        let target = Target {
            world: WORLD,
            uuid: [7; 16],
            instance: WORLD,
        };
        for mismatch in [
            Target {
                uuid: [8; 16],
                ..target
            },
            Target {
                instance: 1,
                ..target
            },
        ] {
            let result = addressed(
                mismatch,
                || Ok(hero()),
                || panic!("must not read publications"),
            );
            assert!(matches!(result, Err(Error::Stale)));
        }
        for change in 0..5 {
            let mut last = hero();
            match change {
                0 => last.actor.uuid = [3; 16],
                1 => last.actor.instance += 1,
                2 => last.actor.player += 1,
                3 => last.local += 1,
                _ => (),
            }
            let mut samples = [
                Ok(hero()),
                if change == 4 {
                    Err(Error::Unavailable)
                } else {
                    Ok(last)
                },
            ]
            .into_iter();
            let result = addressed(target, || samples.next().unwrap(), || Err(Error::Busy));
            assert!(matches!(result, Err(Error::Stale)));
        }
        let mut last = hero();
        last.health = Ok([3, 10]);
        let mut samples = [hero(), last].into_iter();
        let (result, _) = addressed(
            target,
            || Ok(samples.next().unwrap()),
            || {
                Ok(SectionPage {
                    sections: vec![],
                    next: None,
                })
            },
        )
        .unwrap();
        assert_eq!(result.health, Err(Error::Changed));
        assert_eq!(result.position, Ok([0.0; 3]));
    }

    fn found(rows: Vec<Found>) -> Nearby {
        Nearby {
            world: WORLD,
            revision: 11,
            age_micros: 37,
            rows,
        }
    }

    #[test]
    fn summary_dispatch_without_session_is_unavailable() {
        let query = Query::for_request(sdk::INAPI_SUMMARY, 0).unwrap();
        assert_eq!((query.input, query.output), (0, inapi::SUMMARY_SIZE));
        let reply = (query.invoke)("test", &[]).unwrap();
        assert_eq!(inapi::decode_summary(&reply), Err(Error::Unavailable));
    }

    #[test]
    fn rejects_changed_world_character_player_local_or_lost_selection() {
        for change in [
            |s: &mut Sample| s.actor.instance += 1,
            |s: &mut Sample| s.actor.uuid[0] += 1,
            |s: &mut Sample| s.actor.player += 1,
            |s: &mut Sample| s.local += 1,
        ] {
            let mut last = hero();
            change(&mut last);
            let mut copies = [hero(), last].into_iter();
            let result = capture(WORLD, || Ok(copies.next().unwrap()), |_| Ok(found(vec![])));
            assert!(matches!(result, Err(Error::Stale)));
        }
        let mut copies = [Ok(hero()), Err(Error::Ambiguous)].into_iter();
        assert!(matches!(
            capture(WORLD, || copies.next().unwrap(), |_| Ok(found(vec![]))),
            Err(Error::Stale)
        ));
        for rows in [
            Err(Error::NoWorld),
            Err(Error::Stale),
            Ok(Nearby {
                world: WORLD + 1,
                ..found(vec![])
            }),
            Ok(found(vec![Found {
                uuid: [8; 16],
                ..character(WORLD)
            }])),
        ] {
            assert!(matches!(
                capture(WORLD, || Ok(hero()), |_| rows),
                Err(Error::Stale)
            ));
        }
    }

    #[test]
    fn unavailable_context_or_center_does_not_scan() {
        assert!(matches!(
            capture(WORLD, || Err(Error::Ambiguous), |_| unreachable!()),
            Err(Error::Ambiguous)
        ));
        let (sample, rows) = capture(
            WORLD,
            || {
                Ok(Sample {
                    position: Err(Error::Unavailable),
                    ..hero()
                })
            },
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(sample.health, Ok([4, 10]));
        assert!(matches!(rows, Err(Error::Unavailable)));
    }

    #[test]
    fn only_dependent_sections_fail() {
        let mut moved = hero();
        moved.position = Ok([0.0, 1.0, 0.0]);
        let mut copies = [hero(), moved].into_iter();
        let (sample, rows) =
            capture(WORLD, || Ok(copies.next().unwrap()), |_| Ok(found(vec![]))).unwrap();
        assert_eq!(sample.health, Ok([4, 10]));
        assert_eq!(sample.position, Err(Error::Changed));
        assert!(matches!(rows, Err(Error::Changed)));

        let mut damaged = hero();
        damaged.health = Ok([1, 10]);
        let mut copies = [hero(), damaged].into_iter();
        let (sample, rows) = capture(
            WORLD,
            || Ok(copies.next().unwrap()),
            |_| Ok(found(vec![character(WORLD)])),
        )
        .unwrap();
        assert_eq!(sample.health, Err(Error::Changed));
        assert_eq!(sample.position, Ok([0.0; 3]));
        let empty = rows.unwrap();
        assert_eq!(empty.total, 0);
        assert!(empty.rows.is_empty());

        let (sample, rows) = capture(WORLD, || Ok(hero()), |_| Err(Error::Capacity)).unwrap();
        assert_eq!(sample.health, hero().health);
        assert_eq!(sample.position, hero().position);
        assert!(matches!(rows, Err(Error::Capacity)));
    }

    #[test]
    fn nearest_identified_container_survives_truncation_and_handle_ties() {
        let mut rows: Vec<_> = (0..=SUMMARY_LIMIT)
            .rev()
            .map(|i| character(WORLD + 1 + i as u64))
            .collect();
        rows.extend([
            character(WORLD),
            Found {
                kind: CONTAINER,
                uuid: [0; 16],
                x: 1.0,
                ..character(1)
            },
            Found {
                kind: CONTAINER,
                x: 4.0,
                ..character(2)
            },
            Found {
                kind: CONTAINER,
                x: 2.0,
                ..character(3)
            },
        ]);
        let (_, nearby) = capture(
            WORLD,
            || Ok(hero()),
            |sphere| {
                assert_eq!(sphere.radius, SUMMARY_RADIUS);
                Ok(found(rows))
            },
        )
        .unwrap();
        let result = nearby.unwrap();
        assert_eq!((result.revision, result.age_micros), (11, 37));
        assert_eq!(result.total as usize, SUMMARY_LIMIT + 4);
        assert_eq!(result.rows.len(), SUMMARY_LIMIT);
        assert_eq!(result.rows[0].instance, WORLD + 1);
        assert_eq!(result.rows.last().unwrap().instance, 3);
    }
}
