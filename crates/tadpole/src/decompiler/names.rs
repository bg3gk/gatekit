//! A fresh read-only catalog snapshot for the actual Ghidra entry and typed
//! token spans. Neither plain text nor a nearby symbol supplies an address.
use crate::{Result, error};
use gatekit_candlekeep::{Location, Store, Symbol};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    ops::Range,
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Function,
    Global,
}

impl Role {
    fn accepts(self, kind: &str) -> bool {
        match self {
            Self::Function => kind == "function",
            Self::Global => matches!(kind, "global" | "data" | "vtable"),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Reference {
    pub rva: u32,
    pub role: Role,
    pub span: Range<usize>,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Markup {
    pub entry: u32,
    pub references: Vec<Reference>,
    pub warning: Option<String>,
}

// A fixed prefix avoids C keywords and reserved leading underscores. Bound
// expansion per use even if a catalog contains a very long descriptive name.
fn identifier(name: &str, rva: u32, used: &mut BTreeSet<String>) -> String {
    let mut id = String::from("ck_");
    for c in name.chars().take(96) {
        if c.is_ascii_alphanumeric() {
            id.push(c);
        } else if !id.ends_with('_') {
            id.push('_');
        }
    }
    if id.ends_with('_') {
        write!(id, "{rva:x}").unwrap();
    }
    if !used.insert(id.clone()) {
        write!(id, "_{rva:x}").unwrap();
        let prefix = id.len();
        for suffix in 2.. {
            if used.insert(id.clone()) {
                break;
            }
            id.truncate(prefix);
            write!(id, "_{suffix}").unwrap();
        }
    }
    id
}

// Keep every line in its comment, including overlapping delimiters and
// escaped line endings. The report preserves the unmodified catalog text.
fn comment(value: &str) -> String {
    let mut out = String::new();
    for c in value.replace("\r\n", "\n").chars() {
        match c {
            '\n' | '\r' => out.push_str("\n *   "),
            '/' if out.ends_with('*') => out.push_str(" /"),
            '*' if out.ends_with('/') => out.push_str(" *"),
            c if c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                out.extend(c.escape_default());
            }
            _ => out.push(c),
        }
    }
    out
}

fn describe(out: &mut String, symbol: &Symbol) {
    writeln!(
        out,
        " * {} rev {}   {}   {}",
        comment(&symbol.id),
        symbol.revision,
        comment(&symbol.kind),
        comment(symbol.name.as_deref().unwrap_or("(unnamed)"))
    )
    .unwrap();
    for binding in &symbol.bindings {
        if !binding.evidence.is_empty() {
            writeln!(out, " * Binding   {}", comment(&binding.evidence)).unwrap();
        }
        for record in &binding.observations {
            if !record.text.is_empty() && record.text != binding.evidence {
                writeln!(
                    out,
                    " * Binding rev {}   {}",
                    record.revision,
                    comment(&record.text)
                )
                .unwrap();
            }
        }
    }
    for note in &symbol.notes {
        writeln!(
            out,
            " * Note rev {}   {}",
            note.revision,
            comment(&note.text)
        )
        .unwrap();
    }
}

fn c_word(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn whole_word(code: &str, span: &Range<usize>) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    c_word(&code[span.clone()])
        && !code[..span.start].ends_with(part)
        && !code[span.end..].starts_with(part)
}

pub(super) fn annotate(
    code: &str,
    markup: &Markup,
    image_sha256: &str,
    store: &Store,
) -> Result<(String, Value)> {
    let entry = (markup.entry, Role::Function);
    let mut groups = BTreeMap::new();
    groups.insert(entry, Vec::new());
    let mut end = 0;
    for reference in &markup.references {
        let span = reference.span.clone();
        if span.start < end || code.get(span.clone()).is_none_or(str::is_empty) {
            return Err(error("Invalid Ghidra token spans"));
        }
        end = span.end;
        groups
            .entry((reference.rva, reference.role))
            .or_default()
            .push(span);
    }
    // Report the function itself first even when its declaration had no
    // replaceable token. Include candidate identities at folded addresses.
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(key, _)| *key != entry);
    let locations: Vec<_> = groups
        .iter()
        .map(|((rva, _), _)| Location {
            image_sha256: image_sha256.into(),
            rva: *rva,
        })
        .collect();
    let (catalog_revision, matches) = store.at_many_with_revision(&locations)?;
    let mut used: BTreeSet<_> = code
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| s.starts_with("ck_"))
        .map(str::to_owned)
        .collect();
    let mut symbols = Vec::new();
    let mut unresolved = Vec::new();
    let mut header = String::new();
    let mut edits = Vec::new();
    for (((key @ (rva, role), spans), location), mut found) in
        groups.into_iter().zip(locations).zip(matches)
    {
        let originals: Vec<_> = spans
            .iter()
            .map(|s| json!({"offset":s.start, "text":&code[s.clone()]}))
            .collect();
        if found.is_empty() {
            unresolved
                .push(json!({"rva":rva,"role":role,"entry":key == entry,"originals":originals}));
            continue;
        }
        for symbol in &mut found {
            symbol.bindings.retain(|b| b.location == location);
        }
        let mut spelling = None;
        let status = match found.as_slice() {
            [s] if !s
                .bindings
                .iter()
                .any(|b| matches!(b.method.as_str(), "observed" | "reviewed")) =>
            {
                "unverified"
            }
            [s] if !role.accepts(&s.kind) => "kind mismatch",
            [s] if s.name.is_none() => "unnamed",
            [_] if spans.is_empty() || spans.iter().any(|s| !whole_word(code, s)) => {
                "no simple token"
            }
            [s] => {
                let id = identifier(s.name.as_deref().unwrap(), rva, &mut used);
                edits.extend(spans.iter().map(|span| (span.clone(), id.clone())));
                spelling = Some(id);
                "named"
            }
            _ => "ambiguous",
        };
        if header.is_empty() {
            writeln!(header, "/* Candlekeep   SHA-256 {image_sha256}").unwrap();
            writeln!(header, " * Catalog revision {catalog_revision}").unwrap();
            header.push_str(" * Exact locations only. Binding evidence and author notes may include hypotheses.\n * Ghidra reconstructs the types and control flow.\n */\n");
        }
        let subject = if key == entry {
            "Entry"
        } else if role == Role::Function {
            "Function"
        } else {
            "Global"
        };
        writeln!(
            header,
            "/* {subject} RVA 0x{rva:X}   {}",
            spelling.as_deref().unwrap_or(status)
        )
        .unwrap();
        // Preserve Ghidra's spelling in C, including the leading underscore
        // used by its warning about overlapping global storage.
        if spelling.is_some() {
            let names: BTreeSet<_> = spans.iter().map(|s| &code[s.clone()]).collect();
            for original in names {
                writeln!(header, " * Ghidra   {original}").unwrap();
            }
        }
        for symbol in &found {
            describe(&mut header, symbol);
        }
        header.push_str(" */\n");
        symbols.push(
            json!({"rva":rva,"role":role,"entry":key == entry,"status":status,
            "identifier":spelling,"originals":originals,"matches":found}),
        );
    }
    let header_bytes = header.len();
    edits.sort_unstable_by_key(|(span, _)| span.start);
    let mut offset = 0;
    for (span, id) in edits {
        header.push_str(&code[offset..span.start]);
        header.push_str(&id);
        offset = span.end;
    }
    header.push_str(&code[offset..]);
    Ok((
        header,
        json!({"image_sha256":image_sha256,"entry_rva":markup.entry,"catalog_revision":catalog_revision,
        "header_bytes":header_bytes,"symbols":symbols,"unresolved":unresolved,"markup_warning":markup.warning}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_proven_typed_spans_use_current_unambiguous_names() -> Result<()> {
        let root =
            crate::test_support::scratch().join(format!("tadpole-listing-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let path = root.join("symbols.sqlite");
        let mut writer = Store::open(&path)?;
        let hash = "ab".repeat(32);
        writer.put_image(&gatekit_candlekeep::Image {
            sha256: hash.clone(),
            name: "fixture.dll".into(),
            product: "Tadpole".into(),
            build: "fixture".into(),
            variant: "x64".into(),
            image_size: 4096,
        })?;
        let reader = Store::open_read_only(&path)?;
        let loc = |rva| Location {
            image_sha256: hash.clone(),
            rva,
        };
        let entry = writer.symbolize(&loc(10), "function", Some("Load::Now"), "fixture")?;
        let note = "Hypothesis. First */\r\nsecond /*/ and \u{202e}end.";
        let entry = writer.note(&entry.id, note, "fixture")?;
        writer.symbolize(&loc(20), "global", Some("Load.Now"), "fixture")?;
        writer.symbolize(&loc(30), "function", Some("FoldA"), "fixture")?;
        writer.symbolize(&loc(30), "function", Some("FoldB"), "fixture")?;
        writer.symbolize(&loc(40), "function", Some("WrongKind"), "fixture")?;
        writer.symbolize(&loc(49), "function", Some("Nearby"), "fixture")?;
        let code =
            "void Entry() { ck_Load_Now = G + G; Fold(); Data = Next(); /* Entry */ puts(\"G\"); }";
        let token = |name: &str, index, rva, role| {
            let start = code.match_indices(name).nth(index).unwrap().0;
            Reference {
                rva,
                role,
                span: start..start + name.len(),
            }
        };
        let markup = Markup {
            entry: 10,
            warning: None,
            references: vec![
                token("Entry", 0, 10, Role::Function),
                token("G", 0, 20, Role::Global),
                token("G", 1, 20, Role::Global),
                token("Fold", 0, 30, Role::Function),
                token("Data", 0, 40, Role::Global),
                token("Next", 0, 50, Role::Function),
            ],
        };
        let (text, report) = annotate(code, &markup, &hash, &reader)?;
        assert!(text.ends_with("void ck_Load_Now_a() { ck_Load_Now = ck_Load_Now_14 + ck_Load_Now_14; Fold(); Data = Next(); /* Entry */ puts(\"G\"); }"));
        assert!(text.contains("Hypothesis. First * /\n *   second / * /"));
        assert!(!text.contains("Nearby"));
        assert_eq!(text.matches(" * Ghidra   G\n").count(), 1);
        assert_eq!(report["symbols"][0]["matches"][0]["notes"][0]["text"], note);
        assert_eq!(
            report["symbols"][1]["originals"].as_array().unwrap().len(),
            2
        );
        assert_eq!(report["symbols"][2]["status"], "ambiguous");
        assert_eq!(report["symbols"][2]["matches"].as_array().unwrap().len(), 2);
        assert_eq!(report["symbols"][3]["status"], "kind mismatch");
        assert_eq!(report["unresolved"][0]["rva"], 50);
        assert_eq!(report["unresolved"][0]["originals"][0]["text"], "Next");
        assert_eq!(annotate(code, &markup, &"cd".repeat(32), &reader)?.0, code);
        writer.rename(&entry.id, "return", "fixture", entry.revision)?;
        let (changed, updated) = annotate(code, &markup, &hash, &reader)?;
        assert!(
            updated["catalog_revision"].as_i64().unwrap()
                > report["catalog_revision"].as_i64().unwrap()
        );
        assert!(changed.contains("void ck_return()"));
        // Preserve a reference with no original binding. A later refresh must
        // use its typed span even though the old symbol report omitted it.
        let saved = serde_json::to_vec(&super::super::Listing {
            image_sha256: hash.clone(),
            size: 80,
            code: code.into(),
            markup,
        })?;
        let mut listing: super::super::Listing = serde_json::from_slice(&saved)?;
        assert_eq!(listing.refresh(&hash, 10, 80, &reader)?["code"], changed);
        writer.symbolize(&loc(50), "function", Some("NextStep"), "fixture")?;
        let fresh = listing.refresh(&hash, 10, 80, &reader)?;
        assert!(
            fresh["code"]
                .as_str()
                .unwrap()
                .contains("Data = ck_NextStep()")
        );
        assert_eq!(fresh["candlekeep"]["unresolved"], json!([]));
        assert!(listing.refresh(&"cd".repeat(32), 10, 80, &reader).is_err());
        assert!(listing.refresh(&hash, 11, 80, &reader).is_err());
        assert!(listing.refresh(&hash, 10, 79, &reader).is_err());
        listing.markup.references.last_mut().unwrap().span.start += 1;
        let partial = listing.refresh(&hash, 10, 80, &reader)?;
        assert!(partial["code"].as_str().unwrap().contains("Data = Next()"));
        assert_eq!(
            partial["candlekeep"]["symbols"][4]["status"],
            "no simple token"
        );
        listing.markup.references[0].span = 0..code.len() + 1;
        assert!(listing.refresh(&hash, 10, 80, &reader).is_err());
        let unknown = Markup {
            entry: 10,
            ..Default::default()
        };
        let (plain, report) = annotate(code, &unknown, &hash, &reader)?;
        assert!(plain.ends_with(code) && plain.contains("Hypothesis."));
        assert_eq!(report["symbols"][0]["status"], "no simple token");

        // Ghidra sees the address of a static vtable as global storage.
        // Seeing that same RVA as a call target must not name a function.
        writer.symbolize(&loc(60), "vtable", Some("Panel::Table"), "fixture")?;
        let tables = Markup {
            entry: 10,
            references: vec![
                token("G", 0, 60, Role::Global),
                token("Fold", 0, 60, Role::Function),
            ],
            ..Default::default()
        };
        let (text, report) = annotate(code, &tables, &hash, &reader)?;
        assert!(text.contains("ck_Panel_Table + G; Fold();"));
        assert_eq!(report["symbols"][2]["status"], "named");
        assert_eq!(report["symbols"][1]["status"], "kind mismatch");
        writer.symbolize(&loc(60), "data", Some("Other"), "fixture")?;
        let (text, report) = annotate(code, &tables, &hash, &reader)?;
        assert!(text.ends_with(code));
        assert_eq!(report["symbols"][2]["status"], "ambiguous");
        assert_eq!(report["symbols"][2]["matches"].as_array().unwrap().len(), 2);
        drop(reader);
        drop(writer);
        crate::test_support::remove_owned_temp(&root);
        Ok(())
    }
}
