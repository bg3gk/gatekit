use super::{CAN_LOCALIZE, Client, Gender, MAX_PARAMETERS, MAX_VALUE, c_void};

pub const LOCALE: u32 = 1;
pub const MESSAGE: u32 = 2;
pub const HANDLE: u32 = 3;
pub const GAME_TEXT: u32 = 4;
pub const TEXT: u32 = 1;
pub const INTEGER: u32 = 2;
pub const NUMBER: u32 = 3;
pub const BOOLEAN: u32 = 4;
pub const SPEAKER_SHIFT: u32 = 8;
pub const LISTENER_SHIFT: u32 = 10;
pub const VARIANT_MASK: u32 = (3 << SPEAKER_SHIFT) | (3 << LISTENER_SHIFT);

fn variant(operation: u32, speaker: Gender, listener: Gender) -> u32 {
    operation | ((speaker as u32) << SPEAKER_SHIFT) | ((listener as u32) << LISTENER_SHIFT)
}

#[repr(C)]
pub struct Parameter {
    pub size: u32,
    pub kind: u32,
    pub name: *const u8,
    pub name_len: usize,
    pub text: *const u8,
    pub text_len: usize,
    pub bits: u64,
}

pub type Localize = unsafe extern "C" fn(
    context: *mut c_void,
    operation: u32,
    key: *const u8,
    len: usize,
    args: *const Parameter,
    count: usize,
    out: *mut u8,
    capacity: usize,
) -> usize;

#[derive(Clone, Copy, Debug)]
pub enum Value<'a> {
    Text(&'a str),
    Integer(i64),
    Number(f64),
    Boolean(bool),
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(v: &'a str) -> Self {
        Self::Text(v)
    }
}

macro_rules! scalar {
    ($ty:ty, $kind:ident) => {
        impl From<$ty> for Value<'_> {
            fn from(v: $ty) -> Self {
                Self::$kind(v.into())
            }
        }
    };
}
scalar!(i32, Integer);
scalar!(u32, Integer);
scalar!(i64, Integer);
scalar!(f64, Number);
scalar!(bool, Boolean);

impl Value<'_> {
    fn parameter(self, name: &str) -> Parameter {
        let (kind, text, bits) = match self {
            Self::Text(value) => (TEXT, value, 0),
            Self::Integer(value) => (INTEGER, "", value as u64),
            Self::Number(value) => (NUMBER, "", value.to_bits()),
            Self::Boolean(value) => (BOOLEAN, "", u64::from(value)),
        };
        Parameter {
            size: size_of::<Parameter>() as u32,
            kind,
            name: name.as_ptr(),
            name_len: name.len(),
            text: text.as_ptr(),
            text_len: text.len(),
            bits,
        }
    }
}

impl Client {
    fn localized(self, kind: u32, key: &str, params: &[Parameter]) -> Option<String> {
        if !self.supports(CAN_LOCALIZE) {
            return None;
        }
        let read = |out: &mut [u8]| unsafe {
            (self.0.localize)(
                self.0.context,
                kind,
                key.as_ptr(),
                key.len(),
                params.as_ptr(),
                params.len(),
                out.as_mut_ptr(),
                out.len(),
            )
        };
        // Most labels and messages fit the first call, including multi-byte UTF-8.
        let mut buffer = [0; 512];
        let len = read(&mut buffer);
        if len <= buffer.len() {
            return String::from_utf8(buffer[..len].to_vec()).ok();
        }
        if len > MAX_VALUE {
            return None;
        }
        let mut bytes = vec![0; len];
        let actual = read(&mut bytes);
        if actual > len {
            return None;
        }
        bytes.truncate(actual);
        String::from_utf8(bytes).ok()
    }

    /// The active BG3 language as a BCP 47 tag.
    pub fn locale(self) -> Option<String> {
        self.localized(LOCALE, "", &[])
    }

    /// Resolve a local path or a fully qualified publisher/package/path.
    pub fn i18n(self, key: &str) -> Option<String> {
        self.localized(MESSAGE, key, &[])
    }

    pub fn format(self, key: &str, args: &[(&str, Value<'_>)]) -> Option<String> {
        self.format_variant(key, args, Gender::Male, Gender::Male)
    }

    pub fn format_variant(
        self,
        key: &str,
        args: &[(&str, Value<'_>)],
        speaker: Gender,
        listener: Gender,
    ) -> Option<String> {
        if args.len() > MAX_PARAMETERS {
            return None;
        }
        let params: Vec<_> = args.iter().map(|(name, v)| v.parameter(name)).collect();
        self.localized(variant(MESSAGE, speaker, listener), key, &params)
    }

    pub fn handle(self, key: &str) -> Option<String> {
        self.localized(HANDLE, key, &[])
    }

    pub fn game_text(self, handle: &str) -> Option<String> {
        self.localized(GAME_TEXT, handle, &[])
    }

    pub fn game_variant(self, handle: &str, speaker: Gender, listener: Gender) -> Option<String> {
        self.localized(variant(GAME_TEXT, speaker, listener), handle, &[])
    }
}
