use crate::Variant;
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralOperands, PluralRules};
use icu_provider as _; // The sync feature lets catalogs move between UI and worker threads.
use serde_json::Value;

/// The source owns the formatter, including when it overrides another package.
pub struct FormatRequest<'a> {
    pub source: &'a str,
    pub language: &'a str,
    pub id: &'a str,
    pub variant: Variant,
    pub args: &'a Value,
}

/// Dispatch only to a registered formatter for this source. A guest runner must
/// enforce its execution and memory limits before returning an owned result.
pub trait Formatter: Send + Sync {
    fn format(&self, request: FormatRequest<'_>) -> Result<String, String>;
}

pub(crate) struct Rules(PluralRules);

impl Rules {
    pub fn new(language: &str) -> Result<Self, String> {
        let locale = language.parse::<Locale>().map_err(|e| e.to_string())?;
        PluralRules::try_new_cardinal(locale.into())
            .map(Self)
            .map_err(|e| e.to_string())
    }

    pub fn category(&self, n: &Value) -> Option<&'static str> {
        let operands = if let Some(i) = n.as_u64() {
            PluralOperands::from(i)
        } else if let Some(i) = n.as_i64() {
            PluralOperands::from(i.unsigned_abs())
        } else {
            let decimal = n
                .as_number()?
                .to_string()
                .parse::<fixed_decimal::Decimal>()
                .ok()?;
            PluralOperands::from(&decimal)
        };
        Some(match self.0.category_for(operands) {
            PluralCategory::Zero => "zero",
            PluralCategory::One => "one",
            PluralCategory::Two => "two",
            PluralCategory::Few => "few",
            PluralCategory::Many => "many",
            PluralCategory::Other => "other",
        })
    }
}
