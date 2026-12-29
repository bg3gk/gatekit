use super::*;

pub const DIALOGUE_MAX_BYTES: usize = 65536;
const MAX_ANSWERS: usize = 64;
const MAX_LABEL: usize = 1024;

crate::__gatekit_record! {
    Header {
        revision: u64, world: u64, uuid: [u8;16], actor: u64, player: u32,
        instance: i32, node: [u8;16], flags: u8, count: u8, len: u32
    }
}
crate::__gatekit_record! {
    Row { index: u32, node: [u8;16], enabled: u8, len: u32 }
}
crate::__gatekit_record! {
    Check {
        phase: u8, difficulty: u8, skill_len: u32, ability_len: u32,
        action: u8, skipped: u8, outcome: u8, total: i32
    }
}

impl From<&ActiveRoll> for Check {
    fn from(check: &ActiveRoll) -> Self {
        Self {
            phase: check.phase,
            difficulty: check.difficulty,
            skill_len: check.skill.len() as u32,
            ability_len: check.ability.len() as u32,
            action: check.action.map_or(0, |action| action as u8),
            skipped: check.skipped as u8,
            outcome: check.result.map_or(0, |result| 1 + result.success as u8),
            total: check.result.map_or(0, |result| result.total),
        }
    }
}

impl Check {
    fn parse(self, bytes: &mut &[u8]) -> Option<ActiveRoll> {
        if self.skill_len as usize > MAX_LABEL || self.ability_len as usize > MAX_LABEL {
            return None;
        }
        Some(ActiveRoll {
            phase: self.phase,
            difficulty: self.difficulty,
            skill: text(bytes, self.skill_len)?,
            ability: text(bytes, self.ability_len)?,
            action: match self.action {
                0 => None,
                value => Some(RollAction::decode(value)?),
            },
            skipped: match self.skipped {
                0 => false,
                1 => true,
                _ => return None,
            },
            result: match self.outcome {
                0 if self.total == 0 => None,
                1 | 2 => Some(RollResult {
                    total: self.total,
                    success: self.outcome == 2,
                }),
                _ => return None,
            },
        })
    }
}

impl Dialogue {
    #[doc(hidden)]
    pub fn validate(&self) -> Result<(), Error> {
        if self.revision == 0
            || self.actor.world == 0
            || self.actor.uuid == [0; 16]
            || self.actor.instance == 0
            || self.player == 0
            || self.can_skip
                && (self.node == [0; 16] || self.show_answers || self.modal || self.roll)
        {
            return Err(Error::Unavailable);
        }
        if self.answers.len() > MAX_ANSWERS {
            return Err(Error::Capacity);
        }
        let mut total = 2 + Header::SIZE + self.answers.len() * Row::SIZE;
        if let Some(check) = &self.check {
            if check.skill.len() > MAX_LABEL || check.ability.len() > MAX_LABEL {
                return Err(Error::Capacity);
            }
            if !self.roll
                || self.node == [0; 16]
                || check.phase > 5
                || (check.phase == 5) != check.result.is_some()
                || check.skill.is_empty()
                || check.skill.contains('\0')
                || check.ability.contains('\0')
                || check.action.is_some_and(|action| {
                    self.modal != (action == RollAction::Tutorial)
                        || (action == RollAction::Continue) != check.result.is_some()
                        || check.phase != action.phase()
                })
            {
                return Err(Error::Unavailable);
            }
            total += Check::SIZE + check.skill.len() + check.ability.len();
        }
        for text in std::iter::once(&self.text).chain(self.answers.iter().map(|a| &a.text)) {
            total = total.checked_add(text.len()).ok_or(Error::Capacity)?;
            if total > DIALOGUE_MAX_BYTES {
                return Err(Error::Capacity);
            }
            if text.contains('\0') {
                return Err(Error::Unavailable);
            }
        }
        Ok(())
    }
}

fn slot(bytes: &mut Vec<u8>, size: usize) -> &mut [u8] {
    let start = bytes.len();
    bytes.resize(start + size, 0);
    &mut bytes[start..]
}

fn encode(state: Dialogue) -> Result<Vec<u8>, Error> {
    state.validate()?;
    let mut out = vec![0, 1];
    Header {
        revision: state.revision,
        world: state.actor.world,
        uuid: state.actor.uuid,
        actor: state.actor.instance,
        player: state.player,
        instance: state.instance,
        node: state.node,
        flags: state.show_answers as u8
            | (state.can_skip as u8) << 1
            | (state.modal as u8) << 2
            | (state.roll as u8) << 3
            | (state.check.is_some() as u8) << 4,
        count: state.answers.len() as u8,
        len: state.text.len() as u32,
    }
    .encode(slot(&mut out, Header::SIZE))
    .ok_or(Error::Internal)?;
    out.extend(state.text.into_bytes());
    for answer in state.answers {
        Row {
            index: answer.index,
            node: answer.node,
            enabled: answer.enabled as u8,
            len: answer.text.len() as u32,
        }
        .encode(slot(&mut out, Row::SIZE))
        .ok_or(Error::Internal)?;
        out.extend(answer.text.into_bytes());
    }
    if let Some(check) = state.check {
        Check::from(&check)
            .encode(slot(&mut out, Check::SIZE))
            .ok_or(Error::Internal)?;
        out.extend(check.skill.into_bytes());
        out.extend(check.ability.into_bytes());
    }
    Ok(out)
}

pub fn encode_dialogue(result: Result<Option<Dialogue>, Error>) -> Vec<u8> {
    match result.and_then(|state| state.map(encode).transpose()) {
        Err(error) => vec![error as u8],
        Ok(None) => vec![0, 0],
        Ok(Some(bytes)) => bytes,
    }
}

fn text(bytes: &mut &[u8], len: u32) -> Option<String> {
    Some(
        std::str::from_utf8(bytes.split_off(..len as usize)?)
            .ok()?
            .to_owned(),
    )
}

fn parse(mut bytes: &[u8]) -> Option<Dialogue> {
    let header = Header::decode(bytes.split_off(..Header::SIZE)?)?;
    if header.flags > 31 || header.count as usize > MAX_ANSWERS {
        return None;
    }
    let body = text(&mut bytes, header.len)?;
    let mut answers = Vec::with_capacity(header.count as usize);
    for _ in 0..header.count {
        let row = Row::decode(bytes.split_off(..Row::SIZE)?)?;
        if row.enabled > 1 {
            return None;
        }
        answers.push(DialogueAnswer {
            index: row.index,
            node: row.node,
            enabled: row.enabled != 0,
            text: text(&mut bytes, row.len)?,
        });
    }
    let check = if header.flags & 16 != 0 {
        Some(Check::decode(bytes.split_off(..Check::SIZE)?)?.parse(&mut bytes)?)
    } else {
        None
    };
    if !bytes.is_empty() {
        return None;
    }
    Some(Dialogue {
        revision: header.revision,
        actor: Target {
            world: header.world,
            uuid: header.uuid,
            instance: header.actor,
        },
        player: header.player,
        instance: header.instance,
        node: header.node,
        show_answers: header.flags & 1 != 0,
        can_skip: header.flags & 2 != 0,
        modal: header.flags & 4 != 0,
        roll: header.flags & 8 != 0,
        check,
        text: body,
        answers,
    })
}

pub(super) fn decode(bytes: &[u8]) -> Result<Option<Dialogue>, Error> {
    match payload(bytes)? {
        [0] => Ok(None),
        [1, data @ ..] if bytes.len() <= DIALOGUE_MAX_BYTES => {
            let state = parse(data).ok_or(Error::Unavailable)?;
            state.validate()?;
            Ok(Some(state))
        }
        _ => Err(Error::Unavailable),
    }
}
