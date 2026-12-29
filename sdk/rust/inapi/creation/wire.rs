use super::*;

pub const CREATION_MAX_BYTES: usize = 16 * 1024;
const MAX_STRING: usize = u8::MAX as usize;

crate::__gatekit_record! {
    Header { revision: u64, player: u32, page: u8, group: u8, count: u8 }
}
crate::__gatekit_record! {
    Command { revision: u64, player: u32, len: u8, option: [u8; MAX_STRING] }
}

fn valid(text: &str) -> bool {
    !text.is_empty() && !text.contains('\0')
}

impl CreationAction {
    pub const SIZE: usize = Command::SIZE;

    /// Decode a selection and check its revision, UTF-8 option and padding.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let command = Command::decode(bytes)?;
        let (name, padding) = command.option.split_at(command.len as usize);
        let option = std::str::from_utf8(name).ok()?;
        if command.revision == 0 || !valid(option) || padding.iter().any(|&b| b != 0) {
            return None;
        }
        Some(Self {
            revision: command.revision,
            player: command.player,
            option: option.to_owned(),
        })
    }

    pub(super) fn bytes(&self) -> Result<[u8; Self::SIZE], Error> {
        if self.revision == 0 || !valid(&self.option) || self.option.len() > MAX_STRING {
            return Err(Error::Invalid);
        }
        let mut option = [0; MAX_STRING];
        option[..self.option.len()].copy_from_slice(self.option.as_bytes());
        let mut out = [0; Self::SIZE];
        Command {
            revision: self.revision,
            player: self.player,
            len: self.option.len() as u8,
            option,
        }
        .encode(&mut out)
        .ok_or(Error::Invalid)?;
        Ok(out)
    }
}

impl Creation {
    fn fields(&self) -> impl Iterator<Item = Option<&str>> {
        [
            self.modal.as_deref(),
            self.selected.as_deref(),
            self.displayed.as_deref(),
        ]
        .into_iter()
        .chain(self.available.iter().map(|s| Some(s.as_str())))
    }

    #[doc(hidden)]
    pub fn validate(&self) -> Result<(), Error> {
        let menu = self.page == CreationPage::MainMenu;
        if self.revision == 0
            || menu != (self.group == CreationGroup::Menu)
            || menu && (self.selected.is_some() || self.displayed.is_some())
            || (menu || self.modal.is_some()) && !self.available.is_empty()
        {
            return Err(Error::Unavailable);
        }
        if self.available.len() > u8::MAX as usize {
            return Err(Error::Capacity);
        }
        let mut size = 2 + Header::SIZE + 3 + self.available.len();
        for value in self.fields().flatten() {
            if value.len() > MAX_STRING {
                return Err(Error::Capacity);
            }
            if !valid(value) {
                return Err(Error::Unavailable);
            }
            size += value.len();
        }
        if size > CREATION_MAX_BYTES {
            return Err(Error::Capacity);
        }
        for (index, option) in self.available.iter().enumerate() {
            if self.available[..index].contains(option) {
                return Err(Error::Ambiguous);
            }
        }
        Ok(())
    }
}

fn encode(state: Creation) -> Result<Vec<u8>, Error> {
    state.validate()?;
    let mut out = vec![0; 2 + Header::SIZE];
    out[1] = 1;
    Header {
        revision: state.revision,
        player: state.player,
        page: state.page as u8,
        group: state.group as u8,
        count: state.available.len() as u8,
    }
    .encode(&mut out[2..])
    .ok_or(Error::Internal)?;
    for field in state.fields() {
        let value = field.unwrap_or_default();
        out.push(value.len() as u8);
        out.extend_from_slice(value.as_bytes());
    }
    Ok(out)
}

#[doc(hidden)]
pub fn encode_creation(result: Result<Option<Creation>, Error>) -> Vec<u8> {
    match result.and_then(|state| state.map(encode).transpose()) {
        Err(error) => vec![error as u8],
        Ok(None) => vec![0, 0],
        Ok(Some(bytes)) => bytes,
    }
}

fn text(bytes: &mut &[u8]) -> Option<Option<String>> {
    let len = *bytes.split_off_first()? as usize;
    let s = std::str::from_utf8(bytes.split_off(..len)?).ok()?;
    Some((len != 0).then(|| s.to_owned()))
}

fn parse(mut bytes: &[u8]) -> Option<Creation> {
    let header = Header::decode(bytes.split_off(..Header::SIZE)?)?;
    let state = Creation {
        revision: header.revision,
        player: header.player,
        page: match header.page {
            1 => CreationPage::MainMenu,
            2 => CreationPage::CharacterCreation,
            _ => return None,
        },
        group: match header.group {
            1 => CreationGroup::Menu,
            2 => CreationGroup::Gameplay,
            3 => CreationGroup::Appearance,
            4 => CreationGroup::Other,
            _ => return None,
        },
        modal: text(&mut bytes)?,
        selected: text(&mut bytes)?,
        displayed: text(&mut bytes)?,
        available: (0..header.count)
            .map(|_| text(&mut bytes)?)
            .collect::<Option<_>>()?,
    };
    bytes.is_empty().then_some(state)
}

pub(super) fn decode(bytes: &[u8]) -> Result<Option<Creation>, Error> {
    match payload(bytes)? {
        [0] => Ok(None),
        [1, data @ ..] if bytes.len() <= CREATION_MAX_BYTES => {
            let state = parse(data).ok_or(Error::Unavailable)?;
            state.validate()?;
            Ok(Some(state))
        }
        _ => Err(Error::Unavailable),
    }
}
