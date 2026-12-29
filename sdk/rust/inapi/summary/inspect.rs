use super::*;
use crate::INAPI_INSPECT;

/// One verified source and its record layout. A failed read leaves physical
/// presence unknown. A successful read establishes presence at sampling time.
#[derive(Clone, Copy, Debug)]
pub struct Component {
    pub name: &'static str,
    pub source: &'static str,
    pub fields: &'static [Field],
    pub description: &'static str,
    pub error: Option<Error>,
}

/// An addressed observation of the current controlled character.
/// Compare hero.target() across reads. Each page samples the hero again.
#[derive(Debug, PartialEq)]
pub struct Inspection {
    pub hero: Controlled,
    pub health: Result<Health, Error>,
    pub position: Result<Position, Error>,
    /// The cursor supplied to this request, absent on the first page.
    pub after: Option<SectionCursor>,
    pub page: SectionPage,
}

impl Inspection {
    /// Published client sources covered here. This is a subset of the ECS.
    pub fn components(&self) -> [Component; 3] {
        [
            Component {
                name: "hero",
                source: "Client selection",
                fields: Controlled::LAYOUT.fields,
                description: "The local player controls this character. World, UUID and instance identify it in this session.",
                error: None,
            },
            Component {
                name: "health",
                source: "Health",
                fields: Health::LAYOUT.fields,
                description: health_result!(),
                error: self.health.err(),
            },
            Component {
                name: "position",
                source: "Transform",
                fields: Position::LAYOUT.fields,
                description: position_result!(),
                error: self.position.err(),
            },
        ]
    }

    /// Character operations in the SDK catalog. Check platform, arguments
    /// and conditions separately. No action is attempted or authorized here.
    pub fn operations(&self) -> impl Iterator<Item = &'static Operation> {
        OPERATIONS.iter().filter(|op| op.character)
    }
}

impl fmt::Display for Inspection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Player {} controls {} in world {} (instance {})",
            self.hero.player,
            self.hero.uuid(),
            self.hero.world,
            self.hero.instance
        )?;
        match self.health {
            Ok(hp) => write!(f, " | HP {}/{}", hp.current, hp.maximum)?,
            Err(e) => write!(f, " | HP {e}")?,
        }
        match self.position {
            Ok(p) => write!(f, " | XYZ ({:.2}, {:.2}, {:.2}) m", p.x, p.y, p.z)?,
            Err(e) => write!(f, " | Position {e}")?,
        }
        for row in &self.page.sections {
            write!(f, " | {row}")?;
        }
        f.write_str(if self.page.next.is_some() {
            " | More sections"
        } else {
            " | End of sections"
        })
    }
}

query! {
    @emit INSPECT, Game::inspect(&self, target: Target, after: Option<SectionCursor>) -> Inspection {
        let input = inspection_request(target, after)?;
        let mut bytes = [0; INSPECTION_SIZE];
        decode_inspection(request(self.0, INAPI_INSPECT, &input, &mut bytes)?, target, after)
    }
    "inapi.inspect", "query", &["target", "after?"], Controlled as "Inspection",
    "Inspect the controlled character and page through mod sections.",
    "let target = game.summary()?.hero?.target();\nlet first = game.inspect(target, None)?;\nclient.log(&first.to_string());\nif let Some(next) = first.page.next {\n    let second = game.inspect(target, Some(next))?;\n    client.log(&second.to_string());\n}",
    steam_platform!(),
    "One offline local player in a running world. Pass the hero from inapi.summary. Omit the cursor on the first request. For each following page pass the same hero and the previous next object.",
    "The player controls the identified character at both samples. Health excludes temporary HP. Transform XYZ uses metres with Y vertical. Component errors leave presence unknown. Character operations describe type support only. Read section descriptions, response fields and publication ages independently. Up to two sections per request. A null next ends discovery. Pages are independent observations, including fresh values from existing registrations.",
    "NoWorld or Unavailable means the world or data cannot be read. Ambiguous means no unique selection. Stale means the target or world changed. Changed during discovery means discard the partial list and start again. Busy means a registry is in use. Invalid means a bad target or cursor. Capacity means discovery exceeded its scan limit. Internal means an inconsistent reply.",
    r#"inapi.inspect [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]"#,
    guest: Inspection {
        let input = inspection_request(target, after)?;
        decode_inspection(&self.0.request(INAPI_INSPECT, &input).await?, target, after)
    },
    script: "let target = game.summary().await?.hero?.target();\nlet mut after = None;\nloop {\n    let view = game.inspect(target, after).await?;\n    emit(view.to_string());\n    after = view.page.next;\n    if after.is_none() { break; }\n}"
}

fn inspection_request(
    target: Target,
    after: Option<SectionCursor>,
) -> Result<[u8; InspectRequest::SIZE], Error> {
    let input = InspectRequest::new(target, after);
    if !input.valid() || input.after() != after {
        return Err(Error::Invalid);
    }
    let mut bytes = [0; InspectRequest::SIZE];
    input.encode(&mut bytes).ok_or(Error::Invalid)?;
    Ok(bytes)
}

const HEADER: usize = 1 + Controlled::SIZE + 1 + Health::SIZE + 1 + Position::SIZE;

#[doc(hidden)]
pub const INSPECTION_SIZE: usize = HEADER + SectionCursor::SIZE + SectionPage::MAX_BYTES;

#[doc(hidden)]
pub fn encode_inspection(result: Result<Inspection, Error>) -> Vec<u8> {
    let view = match result {
        Ok(view) => view,
        Err(error) => return vec![error as u8],
    };
    let mut bytes = vec![0; HEADER + SectionCursor::SIZE];
    if view
        .hero
        .encode(&mut bytes[1..1 + Controlled::SIZE])
        .is_none()
    {
        return vec![Error::Internal as u8];
    }
    let (health, position) = bytes[1 + Controlled::SIZE..HEADER].split_at_mut(1 + Health::SIZE);
    encode_fixed(view.health, health);
    encode_fixed(view.position, position);
    if view
        .after
        .is_some_and(|c| !c.valid() || c.encode(&mut bytes[HEADER..]).is_none())
        || view.page.append(&mut bytes).is_none()
    {
        return vec![Error::Internal as u8];
    }
    bytes
}

#[doc(hidden)]
pub fn decode_inspection(
    bytes: &[u8],
    target: Target,
    after: Option<SectionCursor>,
) -> Result<Inspection, Error> {
    match bytes {
        [code] => Err(match Error::from_status(*code) {
            Some(
                e @ (Error::NoWorld
                | Error::Unavailable
                | Error::Ambiguous
                | Error::Stale
                | Error::Changed
                | Error::Busy
                | Error::Invalid
                | Error::Capacity),
            ) => e,
            _ => Error::Internal,
        }),
        [0, body @ ..] => parse_inspection(body, target, after).ok_or(Error::Internal),
        _ => Err(Error::Internal),
    }
}

fn parse_inspection(
    mut bytes: &[u8],
    target: Target,
    after: Option<SectionCursor>,
) -> Option<Inspection> {
    let hero = Controlled::decode(bytes.split_off(..Controlled::SIZE)?)?;
    if !hero.valid() || hero.target() != target {
        return None;
    }
    let health = section::<Health>(&mut bytes)?;
    let position = section::<Position>(&mut bytes)?;
    let stamp = (hero.revision, hero.age_micros);
    let echoed = SectionCursor::decode(bytes.split_off(..SectionCursor::SIZE)?)?;
    if echoed
        != after.unwrap_or(SectionCursor {
            selection: 0,
            offset: 0,
        })
        || health.is_ok_and(|hp| (hp.revision, hp.age_micros) != stamp)
        || position.is_ok_and(|p| (p.revision, p.age_micros) != stamp)
        || health.is_err_and(|e| !matches!(e, Error::Changed | Error::Unavailable))
        || position.is_err_and(|e| !matches!(e, Error::Changed | Error::Unavailable))
    {
        return None;
    }
    let page = SectionPage::parse(bytes, after)?;
    Some(Inspection {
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

    fn sample() -> Inspection {
        Inspection {
            hero: Controlled {
                world: u64::MAX,
                uuid: [4; 16],
                instance: (1 << 54) + 1,
                player: 2,
                revision: 13,
                age_micros: 17,
            },
            health: Err(Error::Unavailable),
            position: Ok(Position {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                revision: 13,
                age_micros: 17,
            }),
            after: None,
            page: SectionPage {
                sections: vec![],
                next: None,
            },
        }
    }

    #[test]
    fn inspection_distinguishes_type_support_from_observed_sources() {
        let view = sample();
        let components = view.components();
        assert_eq!(components[1].error, Some(Error::Unavailable));
        assert_eq!(components[1].fields, HEALTH.output_fields);
        assert_eq!(components[2].error, None);
        assert_eq!(components[2].fields, POSITION.output_fields);
        let ops: Vec<_> = view.operations().map(|op| op.name).collect();
        for op in [
            HEALTH,
            POSITION,
            HEALTH_SUBSCRIBE,
            SNAPSHOT,
            OPEN,
            OPEN_WITH,
            INSPECT,
        ] {
            assert!(ops.contains(&op.name), "{}", op.name);
        }
        assert!(!ops.contains(&OPEN_STATUS.name));
        assert!(!ops.contains(&REACTION_ACCEPT.name));
        assert!(view.to_string().contains("End of sections"));
    }

    #[test]
    fn inspection_rejects_misaddressed_mixed_and_truncated_replies() {
        let target = sample().hero.target();
        let bytes = encode_inspection(Ok(sample()));
        let read = |bytes: &[u8]| decode_inspection(bytes, target, None);
        assert_eq!(read(&bytes), Ok(sample()));
        for len in 0..bytes.len() {
            assert_eq!(read(&bytes[..len]), Err(Error::Internal));
        }
        assert_eq!(
            decode_inspection(&bytes, Target { world: 1, ..target }, None),
            Err(Error::Internal)
        );
        let after = SectionCursor {
            selection: 3,
            offset: 2,
        };
        assert_eq!(
            decode_inspection(&bytes, target, Some(after)),
            Err(Error::Internal)
        );
        assert_eq!(
            inspection_request(
                target,
                Some(SectionCursor {
                    selection: 0,
                    offset: 0
                })
            ),
            Err(Error::Invalid)
        );
        for index in [1, HEADER, HEADER - 1, 2 + Controlled::SIZE] {
            let mut bad = bytes.clone();
            bad[index] ^= 1;
            assert_eq!(read(&bad), Err(Error::Internal));
        }
        let mut invalid = sample();
        invalid.health = Err(Error::Busy);
        assert_eq!(read(&encode_inspection(Ok(invalid))), Err(Error::Internal));
        assert_eq!(read(&[Error::Busy as u8]), Err(Error::Busy));
        assert_eq!(read(&[Error::Locked as u8]), Err(Error::Internal));
    }
}
