//! BG3 contentList files carry the game's own markup as escaped text.
use crate::Entry;
use std::collections::BTreeMap;

pub fn read(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    read_bounded(bytes, 1 << 20)
}

fn parse(bytes: &[u8], max_entries: usize) -> Result<roxmltree::Document<'_>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    // Account for indentation, comments and text without accepting an
    // unbounded DOM of unrelated nodes before checking the content count.
    let options = roxmltree::ParsingOptions {
        nodes_limit: u32::try_from(max_entries.saturating_mul(4).saturating_add(1024))
            .unwrap_or(u32::MAX),
        ..Default::default()
    };
    let document =
        roxmltree::Document::parse_with_options(text, options).map_err(|e| e.to_string())?;
    let root = document.root_element();
    if !root.has_tag_name("contentList") {
        return Err("Expected contentList".into());
    }
    Ok(document)
}

pub fn read_bounded(bytes: &[u8], max_entries: usize) -> Result<Vec<Entry>, String> {
    let document = parse(bytes, max_entries)?;
    let root = document.root_element();
    let mut entries = Vec::new();
    for item in root.children() {
        if item.is_comment() || item.is_text() && item.text().is_none_or(|v| v.trim().is_empty()) {
            continue;
        }
        if !item.has_tag_name("content") {
            return Err("Unexpected node inside contentList".into());
        }
        if entries.len() == max_entries {
            return Err("XML entry limit exceeded".into());
        }
        let handle = item
            .attribute("contentuid")
            .ok_or("Missing contentuid")?
            .to_owned();
        let version = item
            .attribute("version")
            .unwrap_or("1")
            .parse()
            .map_err(|_| format!("{handle}: invalid version"))?;
        let mut text = String::new();
        for child in item.children() {
            if child.is_text() {
                text.push_str(child.text().unwrap_or_default())
            } else if !child.is_comment() {
                return Err(format!("{handle}: escape markup inside content"));
            }
        }
        let entry = Entry {
            handle,
            version,
            text,
        };
        entry.validate()?;
        entries.push(entry);
    }
    Ok(entries)
}

/// Rewrite an already inspected native content list. Retain the original XML
/// declaration, whitespace, comments, custom attributes and unrelated rows.
pub fn rewrite(
    bytes: &[u8],
    replacements: &BTreeMap<&str, &Entry>,
    entries: usize,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let doc = parse(bytes, entries)?;
    let text = doc.input_text();
    let mut out = String::with_capacity(bytes.len().min(limit));
    let mut cursor = 0;
    let mut count = 0;
    for row in doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("content"))
    {
        count += 1;
        let key = row.attribute("contentuid").ok_or("Missing contentuid")?;
        let Some(entry) = replacements.get(key) else {
            continue;
        };
        if key != entry.handle {
            return Err("Mismatched replacement handle".into());
        }
        entry.validate()?;
        let end = row.range().end;
        let attr_end = row
            .attributes()
            .next_back()
            .ok_or("Missing attributes")?
            .range()
            .end;
        let open_end = attr_end
            + text[attr_end..end]
                .find('>')
                .ok_or("Invalid content opening tag")?;
        let empty = text.as_bytes()[open_end - 1] == b'/';
        let mut put = |s: &str| -> Result<(), String> {
            if s.len() > limit - out.len() {
                return Err("Projected XML exceeds budget".into());
            }
            out.push_str(s);
            Ok(())
        };
        if let Some(version) = row.attribute_node("version") {
            let value = version.range_value();
            put(&text[cursor..value.start])?;
            put(&entry.version.to_string())?;
            cursor = value.end;
        } else if entry.version != 1 {
            put(&text[cursor..attr_end])?;
            put(&format!(" version=\"{}\"", entry.version))?;
            cursor = attr_end;
        }
        put(&text[cursor..open_end - usize::from(empty)])?;
        put(">")?;
        escaped(&entry.text, false, &mut put)?;
        for child in row.children().filter(|n| n.is_comment()) {
            put(&text[child.range()])?;
        }
        if empty {
            put("</content>")?;
            cursor = end;
        } else {
            cursor = open_end
                + text[open_end..end]
                    .rfind("</")
                    .ok_or("Missing content end tag")?;
        }
    }
    if count != entries || text.len() - cursor > limit - out.len() {
        return Err("Invalid projected XML size or count".into());
    }
    out.push_str(&text[cursor..]);
    Ok(out.into_bytes())
}

pub(crate) fn escaped(
    value: &str,
    attribute: bool,
    mut put: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut start = 0;
    for (i, c) in value.char_indices() {
        let replacement = match c {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' if attribute => "&apos;",
            '\r' => "&#13;",
            '\n' if attribute => "&#10;",
            '\t' if attribute => "&#9;",
            '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\u{fffe}' | '\u{ffff}' => {
                return Err("Invalid XML character".into());
            }
            _ => continue,
        };
        put(&value[start..i])?;
        put(replacement)?;
        start = i + c.len_utf8();
    }
    put(&value[start..])
}

pub fn write(entries: &[Entry]) -> Result<Vec<u8>, String> {
    use std::fmt::Write;
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<contentList>\n");
    for entry in entries {
        entry.validate()?;
        out.push_str("    <content contentuid=\"");
        escaped(&entry.handle, true, |part| {
            out.push_str(part);
            Ok(())
        })?;
        write!(out, "\" version=\"{}\">", entry.version).unwrap();
        escaped(&entry.text, false, |part| {
            out.push_str(part);
            Ok(())
        })?;
        out.push_str("</content>\n");
    }
    out.push_str("</contentList>\n");
    Ok(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_rewrite_keeps_other_bytes_and_metadata() {
        let input = br#"<contentList language='ru'>
   <content version='15' custom="x > y" contentuid='one'><![CDATA[old]]><!-- note --></content>
   <content contentuid="two" other="a" />
   <content contentuid="untouched" version="3">&#65;</content>
</contentList>"#;
        let one = Entry {
            handle: "one".into(),
            version: 12,
            text: "<one>\r\nсвет".into(),
        };
        let two = Entry {
            handle: "two".into(),
            version: 9,
            text: "二".into(),
        };
        let edits = BTreeMap::from([("one", &one), ("two", &two)]);
        let output = rewrite(input, &edits, 3, 2048).unwrap();
        let expected = std::str::from_utf8(input)
            .unwrap()
            .replace("version='15'", "version='12'")
            .replace("<![CDATA[old]]>", "&lt;one&gt;&#13;\nсвет")
            .replace("other=\"a\" />", "other=\"a\" version=\"9\" >二</content>");
        assert_eq!(output, expected.as_bytes());
        assert_eq!(read(&output).unwrap()[..2], [one.clone(), two.clone()]);
        assert!(rewrite(input, &edits, 3, output.len() - 1).is_err());
        assert_eq!(rewrite(input, &edits, 3, output.len()).unwrap(), output);
    }
}
