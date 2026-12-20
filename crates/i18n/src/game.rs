use std::path::PathBuf;

/// A version-8 UUID payload namespaced by package and key. Text, version and
/// the selected language never participate in the identifier.
pub fn stable_handle(owner: &str, key: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut digest = Sha256::new()
        .chain_update(b"GateKit localization\0")
        .chain_update(owner)
        .chain_update(b"\0")
        .chain_update(key)
        .finalize();
    digest[6] = digest[6] & 0x0f | 0x80;
    digest[8] = digest[8] & 0x3f | 0x80;
    let mut handle = String::from("h");
    for (i, byte) in digest[..16].iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            handle.push('g')
        }
        write!(handle, "{byte:02x}").unwrap();
    }
    handle
}

/// BG3's case-sensitive archive names and the corresponding catalog languages.
pub const BG3_LANGUAGES: [(&str, &str); 15] = [
    ("English", "en"),
    ("Russian", "ru"),
    ("French", "fr"),
    ("German", "de"),
    ("Polish", "pl"),
    ("Chinese", "zh-Hans"),
    ("ChineseTraditional", "zh-Hant"),
    ("Spanish", "es"),
    ("Italian", "it"),
    ("Turkish", "tr"),
    ("BrazilianPortuguese", "pt-BR"),
    ("Japanese", "ja"),
    ("Korean", "ko"),
    ("Ukrainian", "uk"),
    ("LatinSpanish", "es-419"),
];

pub fn locale_for_game(name: &str) -> Option<&'static str> {
    BG3_LANGUAGES
        .iter()
        .find(|(game, _)| name.eq_ignore_ascii_case(game))
        .map(|p| p.1)
}

pub fn bg3_language(locale: &str) -> Option<&'static str> {
    BG3_LANGUAGES
        .iter()
        .find(|(_, tag)| locale.eq_ignore_ascii_case(tag))
        .map(|p| p.0)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Gender {
    #[default]
    Male,
    Female,
    Neutral,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Variant {
    pub speaker: Gender,
    pub listener: Gender,
}

impl Variant {
    pub fn relative_path(&self, language: &str, stem: &str, extension: &str) -> PathBuf {
        let mut path = PathBuf::from(language);
        match self.speaker {
            Gender::Male => (),
            Gender::Female => path.push("Gender/Female"),
            Gender::Neutral => path.push("Gender/Neutral"),
        }
        let suffix = match self.listener {
            Gender::Male => "",
            Gender::Female => "_to_F",
            Gender::Neutral => "_to_X",
        };
        path.join(format!("{stem}{suffix}.{extension}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub handle: String,
    pub version: u16,
    pub text: String,
}

impl Entry {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.handle.is_empty() || self.handle.len() > 64 || self.handle.contains('\0') {
            return Err("Expected a non-empty LOCA handle of at most 64 UTF-8 bytes".into());
        }
        if self.text.contains('\0') {
            return Err(format!("{}: embedded NUL", self.handle));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub entry: Entry,
    pub variant: Variant,
    pub source: String,
    pub owner: String,
    pub key: String,
    pub language: String,
    pub language_rank: usize,
    pub(crate) layer: usize,
}
