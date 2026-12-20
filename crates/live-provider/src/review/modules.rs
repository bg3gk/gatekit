//! Save-time declarations are valid only for the decoded archive.
use super::{MODULES, Result, Reviews};

pub(super) const HEADER: &str = "UUID\tVersion64\tFolder\tName\n";
pub(super) const LOCATION: &str = "meta.lsf/MetaData/MetaData/ModuleSettings/Mods/ModuleShortDesc";

impl Reviews {
    pub fn verified_save_modules(
        &self,
        renderer: &str,
        build: &str,
        archive: &str,
    ) -> Result<Option<&str>> {
        let key = format!("save-modules-v1-{renderer}-{build}-{archive}");
        let Some((obs, body)) = self.sample(MODULES, &key, renderer, build)? else {
            return Ok(None);
        };
        let (fields, table) = body.split_once(HEADER).ok_or("Missing module table")?;
        if obs.source_sha256 != archive || obs.source_key != LOCATION || table != obs.summary {
            return Err("Inconsistent module observation".into());
        }
        for (label, value) in [
            ("Trace ", key.as_str()),
            ("LSV SHA-256 ", archive),
            ("Image SHA-256 ", build),
        ] {
            let mut matches = fields.lines().filter_map(|s| s.strip_prefix(label));
            if matches.next() != Some(value) || matches.next().is_some() {
                return Err("Inconsistent module receipt".into());
            }
        }
        Ok(Some(body))
    }
}
