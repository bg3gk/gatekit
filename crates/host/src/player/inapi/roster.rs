//! Local party membership, independent of distance, group links and camera.
use super::*;

thread_local! {
    static MEMBERS: std::cell::RefCell<client::Archetypes> = Default::default();
}

fn append(rows: &mut Vec<Target>, target: Target) -> Result<(), Error> {
    if target.uuid == [0; 16] || target.instance == 0 {
        return Err(Error::Unavailable);
    }
    if rows
        .iter()
        .any(|r| r.uuid == target.uuid || r.instance == target.instance)
    {
        return Err(Error::Ambiguous);
    }
    if rows.len() == 4 {
        return Err(Error::Capacity);
    }
    rows.push(target);
    Ok(())
}

// A Story control notification can arrive while the client selection
// singleton is between actors. Membership is independent of that singleton.
pub(super) fn roster(world: u64, player: u32) -> Result<Vec<Target>, Error> {
    let (_, rows, _, _) = observe(Some(world), |source, proof, generation| {
        in_world(source, proof, |w| {
            let fields = Fields::new(proof.party);
            let character = fields.character.resolve(w)?;
            let uuid = fields.uuid.resolve(w)?;
            let member = Field::new(proof.party.member, 998, 56).resolve(w)?;
            let mut rows = Vec::with_capacity(4);
            MEMBERS.with_borrow_mut(|cache| {
                w.visit_inline(
                    cache,
                    generation,
                    &[member],
                    member,
                    |has| has(character).then_some(()),
                    |data| Ok(data[..4] == player.to_le_bytes()),
                    |(), entity, _| {
                        let id = w.column(entity, uuid)?.ok_or(Error::Unavailable)?;
                        append(
                            &mut rows,
                            Target {
                                world: generation,
                                instance: entity.handle,
                                uuid: canonical(source.at(id, 0, 16)?.try_into().unwrap()),
                            },
                        )?;
                        Ok(())
                    },
                )
            })?;
            if rows.is_empty() {
                return Err(Error::Changed.into());
            }
            rows.sort_unstable_by_key(|row| row.instance);
            Ok(rows)
        })
    })?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_truncate_or_merge_unresolved_members() {
        let member = |id: u8| Target {
            world: 1,
            uuid: [id; 16],
            instance: u64::from(id),
        };
        let mut rows = vec![member(1)];
        assert_eq!(append(&mut rows, member(0)), Err(Error::Unavailable));
        assert_eq!(
            append(
                &mut rows,
                Target {
                    instance: 1,
                    ..member(2)
                }
            ),
            Err(Error::Ambiguous)
        );
        assert_eq!(
            append(
                &mut rows,
                Target {
                    instance: 2,
                    ..member(1)
                }
            ),
            Err(Error::Ambiguous)
        );
        for id in 2..=4 {
            append(&mut rows, member(id)).unwrap();
        }
        assert_eq!(append(&mut rows, member(5)), Err(Error::Capacity));
        assert_eq!(rows.len(), 4);
    }
}
