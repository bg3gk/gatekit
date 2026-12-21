//! Native-only output shares the same row builder and validation as GKM.
use super::*;

pub fn validate(path: &Path) -> io::Result<()> {
    let mut source = open_file(path)?;
    let size = source.metadata()?.len();
    native::decode(&mut source, 0, size, None, MAX_OUTPUT).map(drop)
}

/// Write a new, empty staging file. Each source is either a native path or
/// the preserved inner package. Never copy service members to the game.
pub fn write(output: &mut File, members: &[Member<'_>]) -> io::Result<()> {
    write_with_priority(output, members, 0)
}

/// A nonzero priority overrides the default for an assembled native volume.
/// An intact imported PAK must retain its own header.
pub fn write_with_priority(
    output: &mut File,
    members: &[Member<'_>],
    priority: u8,
) -> io::Result<()> {
    if output.metadata()?.len() != 0 || output.stream_position()? != 0 {
        return Err(invalid("Expected empty PAK destination"));
    }
    if let [member] = members
        && member.name == PAK
        && member.game_path.is_none()
    {
        if priority != 0 {
            return Err(invalid("Cannot override the priority of an intact PAK"));
        }
        let mut source = member.data.source()?;
        let size = source.seek(SeekFrom::End(0))?;
        native::decode(&mut *source, 0, size, None, MAX_OUTPUT)?;
        source.rewind()?;
        transfer(source, output, size)?;
        return Ok(());
    }
    let mut table = Table::default();
    let mut names = Names::default();
    let mut flags = 0;
    let mut default_priority = native::direct_priority(members);
    let mut remaining = MAX_OUTPUT;
    output.write_all(&[0; 40])?;
    for member in members {
        names.insert(member.name)?;
        let mut source = member.data.source()?;
        let size = source.seek(SeekFrom::End(0))?;
        let mut entry = Entry::stored(member.name, 0, size, 0)?;
        entry.start = output.stream_position()?;
        match member.game_path {
            Some(name) => {
                flags |= native::required_flags(name);
                table.direct(&entry, name)?;
            }
            None if member.name == PAK => {
                let (inner_flags, inner_priority) =
                    table.import(&mut *source, &entry, 0, remaining)?;
                flags |= inner_flags;
                default_priority = default_priority.max(inner_priority);
            }
            None => return Err(invalid("Missing game path for PAK member")),
        }
        remaining = remaining
            .checked_sub(size)
            .ok_or_else(|| invalid("PAK exceeds output budget"))?;
        source.rewind()?;
        transfer(source, &mut *output, size)?;
    }
    let compressed = table.encode()?;
    let mut index = Entry::stored(TABLE, 0, compressed.len() as u64, 0)?;
    index.start = output.stream_position()?;
    output.write_all(&compressed)?;
    output.rewind()?;
    let priority = if priority == 0 {
        default_priority
    } else {
        priority
    };
    output.write_all(&native::header(&index, flags, priority)?)?;
    output.seek(SeekFrom::End(0))?;
    Ok(())
}
