//! Research queries share one result window per developer connection.
use super::*;
use gatekit_candlekeep::research::{Operation, Target};
use std::path::PathBuf;

const PAGE: usize = 4096;
const MAX_RESULT: usize = 8 * 1024 * 1024;

/// Resolve a selection against one image and one database snapshot.
/// Preserve missing and repeated offsets in the caller's order.
pub(super) fn locations(db: Option<&Store>, image: &str, offsets: &[u32]) -> Result<Value> {
    if !(1..=64).contains(&offsets.len()) {
        return Err("Expected 1 to 64 offsets".into());
    }
    let locations: Vec<_> = offsets
        .iter()
        .map(|&rva| Location {
            image_sha256: image.to_ascii_lowercase(),
            rva,
        })
        .collect();
    let mut rows: Vec<_> = locations
        .iter()
        .map(|location| json!({"location":location}))
        .collect();
    if let Some(db) = db {
        let (revision, matches) = db.at_many_with_revision(&locations)?;
        for ((row, location), mut symbols) in rows.iter_mut().zip(&locations).zip(matches) {
            for symbol in &mut symbols {
                symbol.bindings.retain(|b| b.location == *location);
            }
            row["catalog_revision"] = json!(revision);
            row["symbols"] = json!(symbols);
        }
    }
    if rows.len() == 1 {
        Ok(rows.remove(0))
    } else {
        Ok(Value::Array(rows))
    }
}

/// A worker opens its own reader. SQLite follows committed updates, while
/// a packaged catalog stays at the exact version selected on connection.
#[derive(Clone)]
pub(super) enum Catalog {
    Missing,
    Database(PathBuf),
    Portable { path: PathBuf, digest: String },
}

impl Catalog {
    pub fn bundled(executable: &Path) -> Result<Self> {
        let path = executable.with_file_name("data").join("catalog.jsonl");
        if !path.try_exists()? {
            return Ok(Self::Missing);
        }
        let _directory = gatekit_session::hold_route(path.parent().unwrap())?;
        let _file = gatekit_session::pin(&path, false)?;
        let digest = gatekit_session::digest(&path)?;
        Ok(Self::Portable { path, digest })
    }

    pub fn open(&self) -> Result<Option<Store>> {
        match self {
            Self::Missing => Ok(None),
            Self::Database(path) => Ok(Some(Store::open_read_only(path)?)),
            Self::Portable { path, digest } => {
                let _directory = gatekit_session::hold_route(path.parent().unwrap())?;
                let file = gatekit_session::pin(path, false)?;
                if gatekit_session::digest(path)? != *digest {
                    return Err("Tools catalog changed. Reconnect before inspection.".into());
                }
                Ok(Some(Store::from_portable(io::BufReader::new(file))?))
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Queries {
    snapshot: Option<Snapshot>,
}

struct Snapshot {
    scope: Scope,
    digest: String,
    text: String,
}

impl Snapshot {
    fn page(&self, offset: usize) -> Result<Value> {
        if offset >= self.text.len() || !self.text.is_char_boundary(offset) {
            return Err("Invalid result offset".into());
        }
        let available = &self.text[offset..];
        let prefix = &available[..available.floor_char_boundary(PAGE.min(available.len()))];
        // Keep short source lines together. Split long lines and compact JSON
        // at a character boundary so concatenation recovers the original text.
        let length = prefix.match_indices('\n').nth(17).map_or_else(
            || {
                if prefix.len() == available.len() {
                    prefix.len()
                } else {
                    prefix.rfind('\n').map_or(prefix.len(), |i| i + 1)
                }
            },
            |(i, _)| i + 1,
        );
        let end = offset + length;
        let next = (end < self.text.len()).then(|| format!("tools page {} {end}", self.digest));
        Ok(
            json!({"offset":offset, "bytes":self.text.len(), "text":&self.text[offset..end], "next":next}),
        )
    }
}

impl Queries {
    fn display(&mut self, scope: &Scope, result: Value) -> Result<Value> {
        let text = serde_json::to_string(&result)?;
        if text.len() <= PAGE {
            self.snapshot = None;
            return Ok(result);
        }
        self.publish(scope, text)
    }

    pub(super) fn publish(&mut self, scope: &Scope, text: String) -> Result<Value> {
        if text.len() > MAX_RESULT {
            return Err("Result exceeds 8 MiB. Narrow the query.".into());
        }
        let snapshot = Snapshot {
            scope: scope.clone(),
            digest: format!("{:x}", Sha256::digest(text.as_bytes())),
            text,
        };
        let first = snapshot.page(0)?;
        self.snapshot = Some(snapshot);
        Ok(first)
    }

    pub(super) fn query(&mut self, scope: &Scope, db: Option<&Store>, line: &str) -> Result<Value> {
        let identity = &scope.identity;
        let image = identity.image.as_str();
        let line = line.trim();
        let (verb, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let args = args.trim();
        // An explicit digest selects catalog data only. Live review and inspection
        // always use the executable attached to this connection.
        let selection = || -> Result<(&str, &str)> {
            let Some(("--image", rest)) = args.split_once(char::is_whitespace) else {
                if args == "--image" {
                    return Err("Expected --image SHA256 and a query".into());
                }
                return Ok((image, args));
            };
            let (digest, query) = rest
                .trim_start()
                .split_once(char::is_whitespace)
                .ok_or("Expected --image SHA256 and a query")?;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Expected a full image SHA-256".into());
            }
            Ok((digest, query.trim_start()))
        };
        let knowledge = || db.ok_or("Supply --candlekeep");
        let value = match verb {
            "" | "help" if args.is_empty() => json!({
                "candlekeep": db.is_some(),
                "commands":["lookup [--image SHA256] RVA [RVA ...]","changes REVISION","search TEXT","resolve [--image SHA256|--all] NAME_OR_ID","show ID","images","subjects NAME","history SUBJECT","receipt SUBJECT KEY","review SUBJECT location|read|action","tadpole [--full|OPERATION]",inspection::USAGE,"page SHA256 OFFSET"]
            }),
            "lookup" => {
                let (image, args) = selection()?;
                let offsets = args
                    .split_whitespace()
                    .take(65)
                    .map(|arg| match arg.strip_prefix("0x") {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => arg.parse(),
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                locations(db, image, &offsets)?
            }
            "changes" => json!(knowledge()?.changes_since(args.parse()?, 64)?),
            "search" => json!(knowledge()?.search(args, 64)?),
            "resolve" => {
                let (image, query) = match args.split_once(char::is_whitespace) {
                    Some(("--all", query)) => (None, query.trim_start()),
                    _ if args == "--all" => return Err("Expected a name or ID".into()),
                    _ => {
                        let (image, query) = selection()?;
                        (Some(image), query)
                    }
                };
                json!(knowledge()?.resolve(query, image)?)
            }
            "show" => json!(knowledge()?.show(args)?),
            "subjects" => json!(knowledge()?.subjects(args)?),
            "history" => json!(knowledge()?.findings(args)?),
            "receipt" => {
                let (subject, key) = args
                    .split_once(' ')
                    .ok_or("Expected subject and receipt key")?;
                json!(knowledge()?.receipt(subject, key.trim())?)
            }
            "review" => {
                let (subject, op) = args
                    .split_once(' ')
                    .ok_or("Expected subject and operation")?;
                let operation: Operation = serde_json::from_value(json!(op.trim()))?;
                let target = Target {
                    renderer: identity.renderer.clone(),
                    executable: image.to_ascii_lowercase(),
                    module: image.to_ascii_lowercase(),
                    package: false,
                };
                let review = knowledge()?.qualification(subject, &target, operation)?;
                json!({"subject":subject,"target":target,"operation":operation,"review":review})
            }
            "images" if args.is_empty() => json!(knowledge()?.images()?),
            "tadpole" if matches!(args, "" | "--full") => {
                let mut catalog = gatekit_tadpole::api::help(&json!({"full":args == "--full"}))?;
                if args.is_empty() {
                    catalog = json!({
                        "protocol": catalog["protocol"],
                        "features": catalog["features"],
                        "operations": catalog["operations"],
                    });
                }
                catalog["runtime"] = json!("gatekit-dev");
                catalog["detail"] = json!(
                    "Reference only. Use tools tadpole OPERATION for a descriptor or tools tadpole --full for all descriptors."
                );
                catalog
            }
            "tadpole" => gatekit_tadpole::api::help(&json!({"operation":args}))?,
            "page" => {
                let (digest, offset) = args
                    .split_once(' ')
                    .ok_or("Expected result digest and byte offset")?;
                return self
                    .snapshot
                    .as_ref()
                    .filter(|s| s.digest == digest && &s.scope == scope)
                    .ok_or("Expired result")?
                    .page(offset.parse()?);
            }
            _ => return Err("Unknown query. Enter tools help.".into()),
        };
        self.display(scope, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_knowledge_is_relative_to_tools_and_rejects_truncation() -> Result<()> {
        let root =
            std::env::current_exe()?.with_file_name(format!("bundled-{}", std::process::id()));
        let exe = root.join("gatekit-dev.exe");
        std::fs::create_dir(&root)?;
        assert!(Catalog::bundled(&exe)?.open()?.is_none());
        let data = root.join("data");
        std::fs::create_dir(&data)?;
        let path = data.join("catalog.jsonl");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../candlekeep/data/catalog.jsonl");
        std::fs::copy(source, &path)?;
        let selected = Catalog::bundled(&exe)?;
        let catalog = selected.open()?.unwrap();
        assert!(!catalog.images()?.is_empty());
        std::fs::write(&path, b"{}\n")?;
        assert!(selected.open().is_err());
        assert!(Catalog::bundled(&exe)?.open().is_err());
        assert!(!catalog.images()?.is_empty());
        std::fs::remove_file(path)?;
        std::fs::remove_dir(data)?;
        std::fs::remove_dir(root)?;
        Ok(())
    }

    #[test]
    fn pages_preserve_utf8_and_large_integers_and_expire_with_the_world() -> Result<()> {
        let mut queries = Queries::default();
        let value = json!({"id":u64::MAX,"text":"界🙂".repeat(2800)});
        let scope = test_scope();
        let mut page = queries.display(&scope, value.clone())?;
        let mut joined = String::new();
        loop {
            assert_eq!(page["offset"], joined.len());
            joined.push_str(page["text"].as_str().unwrap());
            let Some(next) = page["next"].as_str() else {
                break;
            };
            let line = next.strip_prefix("tools ").unwrap();
            assert!(
                queries
                    .query(
                        &Scope {
                            epoch: 5,
                            ..scope.clone()
                        },
                        None,
                        line
                    )
                    .is_err()
            );
            page = queries.query(&scope, None, line)?;
        }
        assert_eq!(serde_json::from_str::<Value>(&joined)?, value);
        let digest = &queries.snapshot.as_ref().unwrap().digest;
        let old = format!("page {digest} 0");
        queries.query(&scope, None, "help")?;
        assert!(queries.query(&scope, None, &old).is_err());
        Ok(())
    }

    #[test]
    fn listing_pages_preserve_multiline_text_and_expire_with_the_connection() -> Result<()> {
        let mut queries = Queries::default();
        let scope = test_scope();
        let text = format!("{}{}\nlast\n", "function\n".repeat(50), "🙂я".repeat(3000));
        let mut page = queries.publish(&scope, text.clone())?;
        let mut joined = String::new();
        loop {
            let part = page["text"].as_str().unwrap();
            assert!(part.len() <= PAGE && part.lines().count() <= 18);
            assert_eq!(page["offset"], joined.len());
            assert_eq!(page["bytes"], text.len());
            joined.push_str(part);
            let Some(next) = page["next"].as_str() else {
                break;
            };
            let command = next.strip_prefix("tools ").unwrap();
            let mut changed = scope.clone();
            changed.identity.session = "e".repeat(32);
            assert!(queries.query(&changed, None, command).is_err());
            assert!(
                queries
                    .query(
                        &Scope {
                            world: 1,
                            ..scope.clone()
                        },
                        None,
                        command
                    )
                    .is_err()
            );
            page = queries.query(&scope, None, command)?;
        }
        assert_eq!(joined, text);
        assert!(queries.publish(&scope, "x".repeat(MAX_RESULT + 1)).is_err());
        Ok(())
    }

    #[test]
    fn tadpole_reference_identifies_the_runtime_and_preserves_descriptors() -> Result<()> {
        let mut queries = Queries::default();
        let scope = test_scope();
        let index = queries.query(&scope, None, "tadpole")?;
        assert_eq!(index["runtime"], "gatekit-dev");
        assert!(index["features"]["dbi"].is_boolean());
        queries.query(&scope, None, "tadpole --full")?;
        let catalog: Value = serde_json::from_str(&queries.snapshot.as_ref().unwrap().text)?;
        assert_eq!(catalog["runtime"], index["runtime"]);
        assert_eq!(catalog["features"], index["features"]);
        let expected: Value = serde_json::from_str(include_str!("../../../../tadpole/api.json"))?;
        assert_eq!(catalog["operations"], expected["operations"]);
        let names = index["operations"].as_array().unwrap();
        assert_eq!(
            names.len(),
            catalog["operations"].as_object().unwrap().len()
        );
        for (name, entry) in catalog["operations"].as_object().unwrap() {
            assert!(names.contains(&json!(name)));
            let result = queries.query(&test_scope(), None, &format!("tadpole {name}"))?;
            if let Some(snapshot) = &queries.snapshot {
                assert_eq!(&serde_json::from_str::<Value>(&snapshot.text)?, entry);
            } else {
                assert_eq!(&result, entry);
            }
        }
        assert!(queries.query(&test_scope(), None, "show ck:1").is_err());
        assert!(
            queries
                .query(&test_scope(), None, "tadpole unknown-operation")
                .is_err()
        );
        Ok(())
    }
}
