use super::{Layout, Service};
use std::{fmt::Write, fs, io, path::Path};

impl Service {
    /// Write one service's author-facing artifacts into its own build output
    /// directory. A native DLL carries the used operations independently.
    pub fn generate(self, directory: &Path) -> io::Result<()> {
        let id = self.operation;
        let generation = self.generation;
        if id.is_empty()
            || id.len() > 256
            || ![self.side, self.phase].iter().all(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
            })
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"/-._".contains(&b))
        {
            return Err(io::Error::other("Invalid operation ID, side or phase"));
        }
        let prefix = format!(
            "GK_{}_V{generation}",
            id.replace(['/', '-', '.'], "_").to_ascii_uppercase()
        );
        let mut header = format!(
            "#ifndef {prefix}_H\n#define {prefix}_H\n#include <stdint.h>\n#define {prefix}_ID \"{id}\"\n#define {prefix}_GENERATION {generation}u\n"
        );
        let mut docs = format!(
            "# {id} v{generation}\n\n{}\n\nThe {} delivers this operation during `{}`. Records use little-endian values without padding.\n",
            self.description, self.side, self.phase
        );
        for layout in [self.request, self.response] {
            if !identifier(layout.name) || layout.fields.iter().any(|field| !identifier(field.name))
            {
                return Err(io::Error::other("Invalid wire record or field name"));
            }
            layout.describe(&prefix, &mut header, &mut docs);
        }
        header.push_str("#endif\n");
        let metadata =
            format!("[[contracts.exports]]\noperation = \"{id}\"\ngeneration = {generation}\n");
        fs::create_dir_all(directory)?;
        for (file, body) in [
            ("service.h", header),
            ("service.md", docs),
            ("exports.toml", metadata),
        ] {
            fs::write(directory.join(file), body)?;
        }
        Ok(())
    }
}

fn identifier(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Layout {
    fn describe(self, prefix: &str, header: &mut String, docs: &mut String) {
        let name = self.name;
        writeln!(docs, "\n## {name} ({} bytes)\n\n| Field | Offset | Type | Count |\n| --- | ---: | --- | ---: |", self.size).unwrap();
        writeln!(
            header,
            "#define {prefix}_{name}_SIZE {}u\ntypedef struct {{",
            self.size
        )
        .unwrap();
        let mut offset = 0;
        for field in self.fields {
            let kind = field.scalar;
            let count = field.count;
            let shape = if field.array {
                format!("[{kind}]")
            } else {
                kind.to_owned()
            };
            writeln!(
                docs,
                "| `{}` | {offset} | `{shape}` | {count} |",
                field.name
            )
            .unwrap();
            writeln!(
                header,
                "    uint8_t {}[{}]; /* {count} x {kind}, LE */",
                field.name, field.size
            )
            .unwrap();
            offset += field.size;
        }
        writeln!(header, "}} {prefix}_{name};").unwrap();
    }
}

#[cfg(test)]
mod tests {
    use crate::services::Record;

    crate::__gatekit_record! { Identifiers { entity: u64, observers: [u64; 1] } }

    #[test]
    fn scalar_and_single_element_array_keep_their_source_types() {
        let mut header = String::new();
        let mut docs = String::new();
        Identifiers::LAYOUT.describe("GK_TEST", &mut header, &mut docs);
        assert!(header.contains("uint8_t entity[8]"));
        assert!(header.contains("uint8_t observers[8]"));
        assert!(docs.contains("| `entity` | 0 | `u64` | 1 |"));
        assert!(docs.contains("| `observers` | 8 | `[u64]` | 1 |"));
        let ids = Identifiers {
            entity: 5,
            observers: [u64::MAX],
        };
        let mut bytes = [0u8; 16];
        ids.encode(&mut bytes).unwrap();
        assert_eq!(Identifiers::decode(&bytes), Some(ids));
    }
}
