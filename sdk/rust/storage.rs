//! Storage access is bound to the calling package. Profile is local,
//! Campaign and Save require the current WORLD_ENTER generation.
use super::{Client, MAX_VALUE, STORAGE_READ, STORAGE_WRITE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Profile,
    Campaign(u64),
    Save(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schema<'a> {
    pub key: &'a str,
    pub id: &'a str,
    pub digest: &'a str,
    pub encoding: &'a str,
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub owner: String,
    pub key: String,
    pub schema_id: String,
    pub schema_digest: String,
    pub encoding: String,
    pub public: bool,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    UnknownSchema,
    Invalid,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    Pending,
    Published,
    Failed,
}

impl Scope {
    fn parts(self) -> (&'static str, u64) {
        match self {
            Self::Profile => ("profile", 0),
            Self::Campaign(g) => ("campaign", g),
            Self::Save(g) => ("save", g),
        }
    }
    #[doc(hidden)]
    pub fn parse(name: &str, generation: u64) -> Option<Self> {
        match (name, generation) {
            ("profile", 0) => Some(Self::Profile),
            ("campaign", 1..) => Some(Self::Campaign(generation)),
            ("save", 1..) => Some(Self::Save(generation)),
            _ => None,
        }
    }
}

fn field<'a>(input: &mut &'a [u8]) -> Option<&'a str> {
    let i = input.iter().position(|&b| b == 0)?;
    let (head, tail) = input.split_at(i);
    *input = &tail[1..];
    std::str::from_utf8(head).ok()
}

impl<'a> Schema<'a> {
    fn parse(input: &mut &'a [u8]) -> Option<Self> {
        Some(Self {
            key: field(input)?,
            id: field(input)?,
            digest: field(input)?,
            encoding: field(input)?,
            public: match field(input)? {
                "public" => true,
                "internal" => false,
                _ => return None,
            },
        })
    }

    #[doc(hidden)]
    pub fn append(self, data: &mut Vec<u8>) -> Result<(), Error> {
        for value in [
            self.key,
            self.id,
            self.digest,
            self.encoding,
            if self.public { "public" } else { "internal" },
        ] {
            if value.is_empty()
                || value.contains('\0')
                || value.len() >= MAX_VALUE.saturating_sub(data.len())
            {
                return Err(Error::Invalid);
            }
            data.extend(value.as_bytes());
            data.push(0);
        }
        Ok(())
    }
}

#[doc(hidden)]
pub struct Edit<'a> {
    pub scope: Scope,
    pub schema: Schema<'a>,
    pub bytes: Option<&'a [u8]>,
}

impl<'a> Edit<'a> {
    pub fn decode(generation: u64, mut input: &'a [u8]) -> Option<Self> {
        let scope = Scope::parse(field(&mut input)?, generation)?;
        let schema = Schema::parse(&mut input)?;
        let bytes = match input {
            [0] => None,
            [1, bytes @ ..] => Some(bytes),
            _ => return None,
        };
        Some(Self {
            scope,
            schema,
            bytes,
        })
    }
}

impl Client {
    fn query(
        self,
        scope: Scope,
        owner: &str,
        key: &str,
        index: u32,
    ) -> Result<Option<Entry>, Error> {
        if owner.contains('\0') || key.contains('\0') || owner.len() > 128 || key.len() > 8192 {
            return Err(Error::Invalid);
        }
        let (scope, generation) = scope.parts();
        let request = format!("{scope}\0{generation}\0{owner}\0{key}");
        let data = self
            .read(STORAGE_READ, &request, index)
            .ok_or(Error::Unavailable)?;
        if data.is_empty() {
            return Ok(None);
        }
        let mut input = data.as_slice();
        let owner = field(&mut input).ok_or(Error::Invalid)?;
        let schema = Schema::parse(&mut input).ok_or(Error::Invalid)?;
        Ok(Some(Entry {
            owner: owner.into(),
            key: schema.key.into(),
            schema_id: schema.id.into(),
            schema_digest: schema.digest.into(),
            encoding: schema.encoding.into(),
            public: schema.public,
            bytes: input.into(),
        }))
    }

    /// Read any owner's record, including an unknown schema.
    pub fn record(self, scope: Scope, owner: &str, key: &str) -> Result<Option<Entry>, Error> {
        if owner.is_empty() || key.is_empty() {
            return Err(Error::Invalid);
        }
        self.query(scope, owner, key, 0)
    }

    /// Enumerate records in the selected context. None marks the end.
    pub fn record_at(self, scope: Scope, index: u32) -> Result<Option<Entry>, Error> {
        self.query(scope, "", "", index)
    }

    /// Load the calling package's record. Only absence permits defaults.
    pub fn load(self, scope: Scope, schema: Schema<'_>) -> Result<Option<Vec<u8>>, Error> {
        if schema.key.is_empty() {
            return Err(Error::Invalid);
        }
        let Some(entry) = self.query(scope, "", schema.key, 0)? else {
            return Ok(None);
        };
        if entry.schema_id != schema.id
            || entry.schema_digest != schema.digest
            || entry.encoding != schema.encoding
            || entry.public != schema.public
        {
            return Err(Error::UnknownSchema);
        }
        Ok(Some(entry.bytes))
    }

    /// None deletes a record. Save edits require BEFORE_SAVE and return zero.
    /// Wait for AFTER_SAVE to recognize a committed revision. For personal
    /// writes check publication on demand using the returned ticket. Never wait
    /// for the worker on the game or presentation thread.
    pub fn store(
        self,
        scope: Scope,
        schema: Schema<'_>,
        value: Option<&[u8]>,
    ) -> Result<u32, Error> {
        let (scope, generation) = scope.parts();
        let mut data = scope.as_bytes().to_vec();
        data.push(0);
        schema.append(&mut data)?;
        data.push(u8::from(value.is_some()));
        if let Some(bytes) = value {
            if bytes.len() > MAX_VALUE.saturating_sub(data.len()) {
                return Err(Error::Invalid);
            }
            data.extend(bytes);
        }
        if data.len() > MAX_VALUE {
            return Err(Error::Invalid);
        }
        let result = unsafe {
            (self.0.write)(
                self.0.context,
                STORAGE_WRITE,
                generation,
                data.as_ptr(),
                data.len(),
            )
        };
        match result {
            -2 => Err(Error::UnknownSchema),
            n if n >= 0 => Ok(n as u32),
            _ => Err(Error::Unavailable),
        }
    }

    pub fn publication(self, ticket: u32) -> Result<Publication, Error> {
        match self.read(STORAGE_READ, "publication", ticket).as_deref() {
            Some([0]) => Ok(Publication::Pending),
            Some([1]) => Ok(Publication::Published),
            Some([2]) => Ok(Publication::Failed),
            _ => Err(Error::Unavailable),
        }
    }
}
