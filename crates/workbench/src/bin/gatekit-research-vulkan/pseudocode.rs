//! Look up an inferred function in an explicitly selected offline index.
//! The inference is historical even if the image identity matches a live sample.
use flate2::{Decompress, FlushDecompress, Status};
use gatekit_host::research::frame_card;
use gatekit_vulkan_canary::client::Result;
use rusqlite::{Connection, OpenFlags, params};
use std::path::Path;

const COMPRESSED_LIMIT: usize = 1024 * 1024;
const DECODED_LIMIT: usize = 4 * 1024 * 1024;

pub(super) fn render(path: &Path, card: &str) -> Result<String> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; BEGIN DEFERRED",
    )?;
    lookup(&db, card)
}

fn unique<T>(mut rows: impl Iterator<Item = rusqlite::Result<T>>, field: &str) -> Result<T> {
    let item = rows
        .next()
        .transpose()?
        .ok_or_else(|| format!("Missing {field}"))?;
    if rows.next().transpose()?.is_some() {
        return Err(format!("Ambiguous {field}").into());
    }
    Ok(item)
}

fn decompress(blob: &[u8]) -> Result<String> {
    if blob.len() > COMPRESSED_LIMIT {
        return Err("Compressed pseudocode exceeds 1 MiB".into());
    }
    let mut decoded = Vec::with_capacity(DECODED_LIMIT + 1);
    let mut stream = Decompress::new(true);
    if stream.decompress_vec(blob, &mut decoded, FlushDecompress::Finish)? != Status::StreamEnd
        || decoded.len() > DECODED_LIMIT
        || decoded.is_empty()
        || stream.total_in() != blob.len() as u64
    {
        return Err("Expected one complete zlib stream of at most 4 MiB".into());
    }
    Ok(String::from_utf8(decoded)?)
}

fn lookup(db: &Connection, card: &str) -> Result<String> {
    let (digest, rva) = frame_card(card).ok_or("Invalid sampled frame")?;
    let mut images = db.prepare(
        "SELECT b.id,m.binary,m.game_build,m.verdict FROM binary_meta m
         JOIN binaries b ON b.name=m.binary WHERE m.sha256=?1 LIMIT 2",
    )?;
    let (image, name, build, verdict): (i64, String, Option<String>, Option<String>) = unique(
        images.query_map([digest], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?,
        "image identity",
    )?;
    let build = build
        .filter(|value| !value.trim().is_empty())
        .ok_or("Missing game build")?;
    if verdict.as_deref() != Some("clean") {
        return Err("Unverified image provenance".into());
    }
    let mut functions = db.prepare(
        "SELECT id,rva,size,name,signature,lines,error FROM functions
        WHERE binary_id=?1 AND rva BETWEEN 0 AND ?2 AND size>(?2-rva) LIMIT 2",
    )?;
    type Function = (
        i64,
        u32,
        u32,
        Option<String>,
        Option<String>,
        Option<u32>,
        Option<String>,
    );
    let (id, start, length, symbol, signature, lines, error): Function = unique(
        functions.query_map(params![image, rva], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?,
        "containing function",
    )?;
    let end = start
        .checked_add(length)
        .ok_or("Function extent overflows its image RVA")?;
    let mut blobs = db.prepare(
        "SELECT CASE WHEN typeof(text)='blob' AND length(text)<=?2 THEN text END
                              FROM code WHERE function_id=?1 LIMIT 2",
    )?;
    let bytes: Vec<u8> = unique(
        blobs.query_map(params![id, COMPRESSED_LIMIT as u32], |row| row.get(0))?,
        "bounded function body",
    )?;
    let code = decompress(&bytes)?;
    // One JSON line keeps inferred text and index metadata out of the
    // enclosing line-oriented receipt protocol.
    Ok(format!(
        "qualification=historical-only\ninference={}",
        serde_json::json!({
            "card":card, "binary": name, "binary_sha256":digest, "game_build":build,
            "verdict":verdict, "query_rva":rva, "function_start_rva":start,
            "function_end_rva_exclusive":end, "function_offset":rva-start,
            "name":symbol,"signature":signature,"lines":lines,"error":error,"text":code,
        })
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn compressed(input: &[u8]) -> Result<Vec<u8>> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(input)?;
        Ok(encoder.finish()?)
    }

    #[test]
    fn requires_a_single_bounded_utf8_stream() -> Result<()> {
        let mut blob = compressed(b"example")?;
        assert_eq!(decompress(&blob)?, "example");
        assert!(decompress(&blob[..blob.len() - 1]).is_err());
        blob.push(0);
        assert!(decompress(&blob).is_err());
        assert!(decompress(&compressed(&[0xff])?).is_err());
        assert!(decompress(&compressed(&[])?).is_err());
        assert!(decompress(&compressed(&vec![0; DECODED_LIMIT + 1])?).is_err());
        assert!(decompress(&vec![0; COMPRESSED_LIMIT + 1]).is_err());
        Ok(())
    }

    fn fixture(db: &Connection) -> Result<String> {
        db.execute_batch(
            "CREATE TABLE binary_meta(binary,sha256,game_build,verdict);
            CREATE TABLE binaries(id,name);
            CREATE TABLE functions(id,binary_id,rva,size,name,signature,lines,error);
            CREATE TABLE code(function_id,text);
            INSERT INTO binaries VALUES(1,'sample');
            INSERT INTO functions VALUES(2,1,256,32,'name','signature',2,NULL);",
        )?;
        let digest = "bc".repeat(32);
        db.execute(
            "INSERT INTO binary_meta VALUES('sample',?1,'1','clean')",
            [&digest],
        )?;
        db.execute(
            "INSERT INTO code VALUES(2,?1)",
            [compressed(b"sample\nrecord_complete=true")?],
        )?;
        Ok(format!("sampled-frame.{digest}.0000011f"))
    }

    #[test]
    fn explicit_database_opens_read_only_and_keeps_lines_isolated() -> Result<()> {
        let path = std::env::current_exe()?
            .with_file_name(format!("inferred-{}.sqlite", std::process::id()));
        assert!(render(&path, "missing").is_err());
        std::fs::File::create_new(&path)?;
        let card = fixture(&Connection::open(&path)?)?;
        let before = std::fs::read(&path)?;
        let text = render(&path, &card)?;
        assert_eq!(std::fs::read(&path)?, before);
        std::fs::remove_file(path)?;
        assert_eq!(text.lines().count(), 2);
        let record: serde_json::Value =
            serde_json::from_str(text.split_once("inference=").unwrap().1)?;
        assert_eq!(record["function_offset"], 31);
        assert_eq!(record["text"], "sample\nrecord_complete=true");
        Ok(())
    }

    #[test]
    fn rejects_wrong_image_unverified_metadata_and_ambiguous_ranges() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let card = fixture(&db)?;
        assert!(lookup(&db, &card.replace("bc", "bd")).is_err());
        assert!(lookup(&db, &card.replace("0000011f", "00000120")).is_err());
        for change in [
            "UPDATE binary_meta SET game_build=''",
            "UPDATE binary_meta SET verdict='unknown'",
            "INSERT INTO binary_meta SELECT * FROM binary_meta",
            "INSERT INTO functions SELECT * FROM functions",
            "INSERT INTO code SELECT * FROM code",
            "UPDATE code SET text='invalid'",
            "DELETE FROM code",
        ] {
            db.execute_batch("SAVEPOINT fixture")?;
            db.execute(change, [])?;
            assert!(lookup(&db, &card).is_err(), "{change}");
            db.execute_batch("ROLLBACK TO fixture; RELEASE fixture")?;
        }
        Ok(())
    }
}
