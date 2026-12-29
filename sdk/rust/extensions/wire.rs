//! Packed little-endian envelopes shared with Host. A schema's total length
//! includes its u16 prefix. No Rust layout or native address is serialized.
use super::{
    Call, Contribution, Decision, Field, MAX_DECISION, MAX_PROPOSALS, MAX_RECORD, MAX_SCHEMA,
    Proposal, Reason, Schema,
};

fn valid_text(value: &str) -> bool {
    // ASCII operation names, examples and owners dominate metered guest
    // calls. Keep full Unicode control checks for all other strings.
    !value.trim().is_empty()
        && if value.is_ascii() {
            !value.as_bytes().iter().any(u8::is_ascii_control)
        } else {
            !value.chars().any(char::is_control)
        }
}

fn text(out: &mut Vec<u8>, value: &str) -> Option<()> {
    if !valid_text(value) {
        return None;
    }
    out.extend(u16::try_from(value.len()).ok()?.to_le_bytes());
    out.extend(value.as_bytes());
    Some(())
}

fn bytes<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    input.split_off(..N)?.try_into().ok()
}

fn string(input: &mut &[u8]) -> Option<String> {
    let n = u16::from_le_bytes(bytes(input)?) as usize;
    let s = std::str::from_utf8(input.split_off(..n)?).ok()?;
    valid_text(s).then(|| s.to_owned())
}

fn boolean(input: &mut &[u8]) -> Option<bool> {
    match bytes(input)? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

impl Field {
    /// Width including all array elements. Zero denotes an unsupported layout.
    pub fn size(&self) -> usize {
        let width = match self.scalar.as_str() {
            "u8" => 1,
            "i32" | "u32" => 4,
            "i64" | "u64" => 8,
            _ => return 0,
        };
        self.count.checked_mul(width).unwrap_or(0)
    }
}

fn valid(fields: &[Field]) -> bool {
    let mut left = MAX_RECORD;
    !fields.is_empty()
        && fields.len() <= 64
        && fields.iter().enumerate().all(|(i, field)| {
            let size = field.size();
            if size == 0 || size > left {
                return false;
            }
            left -= size;
            (field.array || field.count == 1)
                && !field.name.is_empty()
                && field
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !fields[..i].iter().any(|prev| prev.name == field.name)
        })
}

fn fields(input: &mut &[u8]) -> Option<Vec<Field>> {
    let [len] = bytes(input)?;
    (0..len)
        .map(|_| {
            Some(Field {
                name: string(input)?,
                scalar: string(input)?,
                array: boolean(input)?,
                count: u16::from_le_bytes(bytes(input)?) as usize,
            })
        })
        .collect()
}

impl Schema {
    fn valid(&self) -> bool {
        if let Some(query) = &self.query
            && (self.phase != "event"
                || query.phase != "query"
                || query.query.is_some()
                || self.request != query.request
                || self.operation == query.operation
                || self.operation.rsplit_once('/').map(|(id, _)| id)
                    != query.operation.rsplit_once('/').map(|(id, _)| id))
        {
            return false;
        }
        self.generation != 0
            && self.operation.len() <= 256
            && self
                .operation
                .rsplit_once('/')
                .is_some_and(|(owner, name)| crate::valid_package_id(owner) && !name.is_empty())
            && valid(&self.request)
            && valid(&self.response)
            && match self.phase.as_str() {
                "query" | "action" | "event" => !self.cancel,
                "transform" => {
                    self.request
                        .iter()
                        .any(|f| f.name == "original" && f.scalar == "i32" && !f.array)
                        && matches!(self.response.as_slice(), [kind, value]
                        if !kind.array && kind.name == "kind" && kind.scalar == "u8"
                        && !value.array && value.name == "value" && value.scalar == "i32")
                }
                _ => false,
            }
    }

    /// Size of one validated request, without any envelope.
    pub fn request_size(&self) -> usize {
        self.request.iter().map(Field::size).sum()
    }

    /// Size of one validated handler response.
    pub fn response_size(&self) -> usize {
        self.response.iter().map(Field::size).sum()
    }

    /// Read the original value from a transform's immutable request.
    pub fn original(&self, input: &[u8]) -> Option<i32> {
        if self.phase != "transform" || input.len() != self.request_size() {
            return None;
        }
        let mut rest = input;
        for f in &self.request {
            let value = rest.split_off(..f.size())?;
            if f.name == "original" {
                return Some(i32::from_le_bytes(value.try_into().ok()?));
            }
        }
        None
    }

    /// Encode the full contract for publication or checked acquisition.
    pub fn encode(&self) -> Option<Vec<u8>> {
        if !self.valid() {
            return None;
        }
        let mut out = Vec::with_capacity(512);
        out.extend([0, 0]);
        text(&mut out, &self.operation)?;
        out.extend(self.generation.to_le_bytes());
        text(&mut out, &self.phase)?;
        out.extend([self.fair as u8, self.cancel as u8]);
        text(&mut out, &self.description)?;
        text(&mut out, &self.example)?;
        for fields in [&self.request, &self.response] {
            out.push(fields.len() as u8);
            for field in fields {
                text(&mut out, &field.name)?;
                text(&mut out, &field.scalar)?;
                out.push(field.array as u8);
                out.extend((field.count as u16).to_le_bytes());
            }
        }
        if let Some(query) = &self.query {
            out.extend(query.encode()?);
        }
        let len = out.len();
        if len > MAX_SCHEMA {
            return None;
        }
        out[..2].copy_from_slice(&(len as u16).to_le_bytes());
        Some(out)
    }

    /// Consume exactly one validated schema. The caller checks the remaining
    /// request bytes, if any. Host also validates the example against the fields.
    pub fn decode(input: &mut &[u8]) -> Option<Self> {
        Self::read(input, true)
    }

    fn read(input: &mut &[u8], allow_query: bool) -> Option<Self> {
        let len = u16::from_le_bytes(bytes(input)?) as usize;
        if len > MAX_SCHEMA {
            return None;
        }
        let mut data = input.split_off(..len.checked_sub(2)?)?;
        let schema = Self {
            operation: string(&mut data)?,
            generation: u32::from_le_bytes(bytes(&mut data)?),
            phase: string(&mut data)?,
            fair: boolean(&mut data)?,
            cancel: boolean(&mut data)?,
            description: string(&mut data)?,
            example: string(&mut data)?,
            request: fields(&mut data)?,
            response: fields(&mut data)?,
            query: if allow_query && !data.is_empty() {
                Some(Box::new(Self::read(&mut data, false)?))
            } else {
                None
            },
        };
        (data.is_empty() && schema.valid()).then_some(schema)
    }
}

pub(super) fn id(input: &mut &[u8]) -> Option<u64> {
    let id = u64::from_le_bytes(bytes(input)?);
    (id != 0).then_some(id)
}

impl Call {
    /// Prefix for one Host-to-handler call.
    pub fn encode(&self) -> Option<Vec<u8>> {
        if self.world == 0 || self.id == 0 || self.caller.len() > 128 {
            return None;
        }
        let mut out = self.world.to_le_bytes().to_vec();
        out.extend(self.id.to_le_bytes());
        text(&mut out, &self.caller)?;
        Some(out)
    }

    pub(super) fn decode(input: &mut &[u8]) -> Option<Self> {
        let call = Self {
            world: id(input)?,
            id: id(input)?,
            caller: string(input)?,
        };
        (call.caller.len() <= 128).then_some(call)
    }
}

impl Proposal {
    /// Handler replies are exactly five bytes. Reserved fields must be zero.
    pub fn decode(bytes: &[u8]) -> Self {
        match bytes {
            [0, 0, 0, 0, 0] => Self::Abstain,
            [1, a, b, c, d] => Self::Replace(i32::from_le_bytes([*a, *b, *c, *d])),
            [2, 0, 0, 0, 0] => Self::Cancel,
            _ => Self::Invalid,
        }
    }
}

impl Decision {
    /// Encode the resolution including every owner and registration token.
    pub fn encode(&self) -> Option<Vec<u8>> {
        if self.proposals.len() > MAX_PROPOSALS
            || (self.reason != Reason::Replaced && self.value != self.original)
        {
            return None;
        }
        let mut out = self.original.to_le_bytes().to_vec();
        out.extend(self.value.to_le_bytes());
        out.extend([self.reason as u8, self.proposals.len() as u8]);
        for p in &self.proposals {
            if !crate::valid_package_id(&p.owner) || p.token == 0 {
                return None;
            }
            text(&mut out, &p.owner)?;
            out.extend(p.token.to_le_bytes());
            let (kind, value) = match p.proposal {
                Proposal::Abstain => (0, 0),
                Proposal::Replace(value) => (1, value),
                Proposal::Cancel => (2, 0),
                Proposal::Invalid => (3, 0),
            };
            out.push(kind);
            out.extend(value.to_le_bytes());
        }
        Some(out)
    }

    /// Decode one complete decision. An invalid contribution is an explicit
    /// trace entry, distinct from a corrupt or incomplete decision.
    pub fn decode(mut input: &[u8]) -> Option<Self> {
        if input.len() > MAX_DECISION {
            return None;
        }
        let original = i32::from_le_bytes(bytes(&mut input)?);
        let value = i32::from_le_bytes(bytes(&mut input)?);
        let [reason, n] = bytes(&mut input)?;
        let reason = match reason {
            0 => Reason::Original,
            1 => Reason::Replaced,
            2 => Reason::Conflict,
            3 => Reason::Cancelled,
            4 => Reason::Invalid,
            _ => return None,
        };
        if n as usize > MAX_PROPOSALS || (reason != Reason::Replaced && value != original) {
            return None;
        }
        let mut proposals = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let owner = string(&mut input)?;
            if !crate::valid_package_id(&owner) {
                return None;
            }
            let token = id(&mut input)?;
            let data = input.split_off(..5)?;
            let proposal = Proposal::decode(data);
            if proposal == Proposal::Invalid && data != [3, 0, 0, 0, 0] {
                return None;
            }
            proposals.push(Contribution {
                owner,
                token,
                proposal,
            });
        }
        input.is_empty().then_some(Self {
            original,
            value,
            reason,
            proposals,
        })
    }
}
