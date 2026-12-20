//! Check the portrait call paths and embedded strings in both retail images.
mod common;
use common::RetailImage;
use gatekit_candlekeep::{Result, Store};
use std::path::PathBuf;

fn verify(mut image: RetailImage<'_>) -> Result<()> {
    let function = |name: &str| image.rva(name, "function", None);
    let update = function("ecl::character_creation::IconDefinition::Update")?;
    let builder = function("ecl::character_creation::IconDefinition::BuildIcon")?;
    let textures = function("ecl::IconSystem::UpdateTextures")?;
    let player = function("ecl::IconSystem::DecodeCustomPlayerIcon")?;
    let portrait = function("ecl::IconSystem::DecodeCustomPortrait")?;
    let decoder = function("ls::Image::DecodeIconBuffer")?;
    let submit = function("ecl::UI::SubmitCustomPlayerIcon")?;
    let upload = function("ecl::UI::UpdateIconTexture")?;
    let register = function("ecl::UI::RegisterIconTexture")?;
    for rva in [
        update, builder, textures, player, portrait, decoder, submit, upload, register,
    ] {
        if image.file.function_at(rva.into())?.begin_rva != rva {
            return Err(format!("No unwind entry starting at {rva:#x}").into());
        }
    }
    let mut literal = |name: &str, text: &str| -> Result<u32> {
        let rva = image.rva(name, "data", Some((text.len() + 1) as u32))?;
        let actual = image.file.read_rva(rva.into(), text.len() + 1)?;
        if !actual.starts_with(text.as_bytes()) || actual[text.len()] != 0 {
            return Err(format!("Unexpected {name} literal at {rva:#x}").into());
        }
        Ok(rva)
    };
    let format = literal(
        "ecl::character_creation::IconDefinition::NameFormat",
        "Icon_%s_%s",
    )?;
    let uri = literal(
        "ecl::IconSystem::CustomPlayerIconURI",
        "Assets/Uri/CustomPlayerIcon",
    )?;
    let uri_format = literal("ecl::IconSystem::URIFormat", "%s/%d")?;
    literal("ecl::IconSystem::GeneratePortraitLabel", "GeneratePortrait")?;
    for schema in [
        "game.icon.v0.CharacterCreationCustomIconComponent",
        "game.icon.v0.CustomIconsStorageComponent",
        "core.v0.EntityId",
        "game.party.v0.CompositionComponent",
        "game.party.v0.MemberComponent",
        "game.party.v0.UserSnapshotComponent",
        "game.avatar.v0.AvatarComponent",
        "game.character_creation.v1.CharacterCreationStatsComponent",
        "game.experience.v0.ExperienceComponent",
        "game.icons.v2.Component",
        "game.icons.v1.Icon",
        "game.v0.ClientControlComponent",
        "game.party.v0.FollowerComponent",
        "game.summons.v1.IsSummonComponent",
        "game.summons.v2.IsSummonComponent",
        "game.summons.v0.ContainerComponent",
        "game.summons.v0.SummonWithStackId",
        "game.summons.v0.IsSummonComponent",
        "game.escort.v0.FollowerComponent",
        "game.icon.v0.CustomIconComponent",
        "game.icon.v0.ShapeshiftCustomIconComponent",
        "game.character_creation.v0.OriginComponent",
        "game.icon.v0.CustomIconData",
    ] {
        literal(
            &format!("{}::SchemaName", schema.replace('.', "::")),
            schema,
        )?;
    }
    // Both builds use direct calls and RIP-relative LEAs at these offsets.
    for (from, offset, target, width) in [
        (update, 0x322, builder, 5),
        (builder, 0xaf7, format, 7),
        (textures, 0x6a, player, 5),
        (textures, 0x451, portrait, 5),
        (player, 0xaf2, uri, 7),
        (player, 0xaf9, uri_format, 7),
        (player, 0xad7, decoder, 5),
        (portrait, 0x4fa, decoder, 5),
        (submit, 0x173, upload, 5),
        (submit, 0x1e7, register, 5),
    ] {
        let ip = from + offset;
        let raw = image.file.read_rva(ip.into(), width)?;
        let delta = i32::from_le_bytes(raw[width - 4..].try_into()?);
        if (width == 5 && raw[0] != 0xe8)
            || (width == 7 && (raw[1] != 0x8d || raw[2] & 0xc7 != 5))
            || (ip + width as u32).checked_add_signed(delta) != Some(target)
        {
            return Err(format!("Unexpected reference at {ip:#x}").into());
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let [db, bin]: [PathBuf; 2] = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "usage: portraits <database> <bin directory>")?;
    let store = Store::open_read_only(&db)?;
    for (file, renderer) in [("bg3_dx11.exe", "dx11"), ("bg3.exe", "vulkan")] {
        verify(RetailImage::open(&store, &bin.join(file), renderer)?)?;
        println!("Verified portrait references for {renderer}");
    }
    Ok(())
}
