//! Portable integrity manifests for explicitly selected research artifacts.
use crate::{Result, error};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub entries: Vec<Entry>,
    pub total_bytes: u64,
    pub note: String,
}
/// Describe one existing artifact with a content identifier and its supplied display path.
pub fn describe(path: &Path) -> Result<Entry> {
    let file = std::fs::canonicalize(path)?;
    let before = std::fs::metadata(&file)?;
    if !before.is_file() {
        return Err(error("evidence artifact must be a regular file"));
    }
    checked_entry(&file, path.to_string_lossy().replace('\\', "/"), before)
}

fn checked_entry(file: &Path, path: String, before: std::fs::Metadata) -> Result<Entry> {
    let sha256 = crate::analysis::file_sha256(file)?;
    let after = std::fs::metadata(file)?;
    if before.len() != after.len() || before.modified()? != after.modified()? {
        return Err(error("evidence file changed during hashing"));
    }
    Ok(Entry {
        path,
        bytes: after.len(),
        sha256,
    })
}
fn resolve(root: &Path, path: &str) -> Result<PathBuf> {
    let relative = Path::new(path);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(error(
            "evidence paths must be relative normal components without traversal",
        ));
    }
    let file = std::fs::canonicalize(root.join(relative))?;
    if !file.starts_with(root) || !file.is_file() {
        return Err(error(
            "evidence resolves outside root or is not a regular file",
        ));
    }
    Ok(file)
}
pub fn manifest(root: &Path, files: &[String], budget: u64) -> Result<Manifest> {
    if files.is_empty() || files.len() > 100000 || budget == 0 {
        return Err(error(
            "evidence needs 1..100000 explicit files and positive byte budget",
        ));
    }
    let root = std::fs::canonicalize(root)?;
    let mut result=Manifest{entries:vec![],total_bytes:0,note:"SHA-256 proves file integrity relative to this manifest, not authenticity or semantic truth; manifests themselves need trusted provenance".into()};
    let mut seen = std::collections::BTreeSet::new();
    for path in files {
        let file = resolve(&root, path)?;
        if !seen.insert(file.clone()) {
            return Err(error("duplicate evidence file"));
        }
        let before = std::fs::metadata(&file)?;
        result.total_bytes = result
            .total_bytes
            .checked_add(before.len())
            .ok_or_else(|| error("evidence total overflow"))?;
        if result.total_bytes > budget {
            return Err(error("evidence byte budget exceeded"));
        }
        result.entries.push(checked_entry(
            &file,
            Path::new(path).to_string_lossy().replace('\\', "/"),
            before,
        )?);
    }
    Ok(result)
}
pub fn verify(root: &Path, manifest: &Manifest, budget: u64) -> Result<serde_json::Value> {
    let files: Vec<_> = manifest.entries.iter().map(|e| e.path.clone()).collect();
    let current = self::manifest(root, &files, budget)?;
    let mut mismatches = vec![];
    for (expected, actual) in manifest.entries.iter().zip(&current.entries) {
        if expected.bytes != actual.bytes || !expected.sha256.eq_ignore_ascii_case(&actual.sha256) {
            mismatches.push(actual.path.clone());
        }
    }
    let totals_match = manifest.total_bytes == current.total_bytes;
    Ok(
        serde_json::json!({"valid":mismatches.is_empty()&&totals_match,"mismatches":mismatches,"totals_match":totals_match,"files":files.len(),"total_bytes":current.total_bytes,"authenticity_proven":false}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_evidence_detects_tamper_and_rejects_escape_and_duplicates() {
        let root = crate::test_support::scratch().join(format!(
            "tadpole-evidence-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("action.json"), b"abcd").unwrap();
        let value = manifest(&root, &["action.json".into()], 4).unwrap();
        assert_eq!(verify(&root, &value, 4).unwrap()["valid"], true);
        let mut unexpected = serde_json::to_value(&value).unwrap();
        unexpected["ignored_files"] = serde_json::json!(["action.json"]);
        assert!(serde_json::from_value::<Manifest>(unexpected).is_err());
        std::fs::write(root.join("action.json"), b"abce").unwrap();
        assert_eq!(verify(&root, &value, 4).unwrap()["valid"], false);
        assert!(manifest(&root, &["../escape".into()], 100).is_err());
        assert!(manifest(&root, &["action.json".into(), "action.json".into()], 100).is_err());
        assert!(manifest(&root, &["action.json".into()], 3).is_err());
        crate::test_support::remove_owned_temp(&root);
    }
}
