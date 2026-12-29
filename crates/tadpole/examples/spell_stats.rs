//! Read-only checks of the retail RPGStats and GUID resource registries.
use clap::Parser;
use gatekit_binary::pe::PeFile;
use gatekit_tadpole::{Result, error, memory::Process};
use iced_x86::{Decoder, DecoderOptions, Mnemonic};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[path = "spell_stats/banks.rs"]
mod banks;
#[path = "support/fixed_strings.rs"]
mod fixed_strings;
#[path = "spell_stats/reader.rs"]
mod reader;

const SPELL: &str = "Projectile_MagicMissile";

#[derive(Clone, Copy)]
struct Roots {
    strings: fixed_strings::Roots,
    stats: u64,
    banks: u64,
    table_load: u64,
    gender_load: u64,
    stats_load: u64,
}

impl Roots {
    fn for_image(name: &str) -> Result<Self> {
        let strings = fixed_strings::Roots::for_image(name)?;
        Ok(match name {
            "bg3_dx11.exe" => Self {
                strings,
                stats: 0x5fff858,
                banks: 0x6048930,
                table_load: 0x40f7ed1,
                gender_load: 0xf6812f,
                stats_load: 0x5e48a8,
            },
            "bg3.exe" => Self {
                strings,
                stats: 0x6289178,
                banks: 0x62d2088,
                table_load: 0x412e4b1,
                gender_load: 0xf6919f,
                stats_load: 0x5e5818,
            },
            _ => return Err(error("Expected a retail BG3 renderer")),
        })
    }
    fn describe(self) -> Value {
        json!({
            "global_string_table":format!("0x{:x}",self.strings.table),
            "rpg_stats":format!("0x{:x}",self.stats),
            "guid_manager":format!("0x{:x}",self.banks),
            "male":format!("0x{:x}",self.strings.male)
        })
    }
}

#[derive(Parser)]
struct Options {
    #[arg(required_unless_present = "image", conflicts_with = "image")]
    pid: Option<u32>,
    /// Identify the GUID registry from the matching retail image without starting the game.
    #[arg(long)]
    image: Option<PathBuf>,
    #[arg(long, default_value = "0e33c4d4-d784-4cfb-852e-e510dd100ef2")]
    list: String,
    #[arg(long, default_value = "92744093-a9b4-4df1-9e84-9d0b1dfea91d")]
    progression: String,
    /// Look up an additional UUID across named resource bank keys.
    #[arg(long)]
    lookup: Option<String>,
    /// Include spell prototypes whose direct RPGStats parent is Magic Missile.
    #[arg(long)]
    children: bool,
}

fn roots(image: &Path) -> Result<Value> {
    gatekit_game::player::verify_renderer(image)?;
    let mut pe = PeFile::open(image)?;
    let name = image
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Expected a renderer filename")?;
    let r = Roots::for_image(name)?;
    let mut checks = Vec::new();
    // Decode each actual instruction in the verified file. The context setup
    // loads RPGStats, a GUID bank and the prototype manager in one basic block.
    for (at, expected, kind) in [
        (r.stats_load, r.stats, Mnemonic::Mov),
        (r.stats_load + 0xe, r.banks, Mnemonic::Mov),
        (r.stats_load + 0x33, r.stats + 8, Mnemonic::Mov),
        (r.gender_load, r.banks, Mnemonic::Mov),
        (r.gender_load + 0x28, r.strings.male, Mnemonic::Mov),
        (r.table_load, r.strings.table, Mnemonic::Add),
    ] {
        let bytes = pe.read_rva(at, 15)?;
        let op = Decoder::with_ip(64, &bytes, at, DecoderOptions::NONE).decode();
        if op.mnemonic() != kind
            || !op.is_ip_rel_memory_operand()
            || op.ip_rel_memory_address() != expected
        {
            return Err(error(format!("Unexpected registry access at RVA {at:#x}")));
        }
        checks.push(json!({"site":format!("0x{at:x}"),"target":format!("0x{expected:x}"),"op":format!("{kind:?}")}));
    }
    Ok(
        json!({"renderer":name,"sha256":pe.sha256()?,"guid_accessor":format!("0x{:x}",r.gender_load),"rvas":r.describe(),"references":checks}),
    )
}
fn main() -> Result<()> {
    let args = Options::parse();
    if let Some(image) = &args.image {
        println!("{}", roots(image)?);
        return Ok(());
    }
    let pid = args.pid.ok_or("Expected PID")?;
    let process = Process::open(pid, false)?;
    let image = process
        .modules()?
        .into_iter()
        .find(|m| matches!(m.name.as_str(), "bg3.exe" | "bg3_dx11.exe"))
        .ok_or("No BG3 renderer")?;
    gatekit_game::player::verify_renderer(Path::new(&image.path))?;
    let roots = Roots::for_image(&image.name)?;
    let sample = || -> Result<Value> {
        let live = reader::Reader::new(&process, image.base, roots)?;
        let stats = live.stats(args.children)?;
        let resources = live.resources(&args)?;
        Ok(json!({"stats":stats,"resources":resources}))
    };
    let data = sample()?;
    if data != sample()? {
        return Err(error("Registry contents changed between reads"));
    }
    println!(
        "{}",
        json!({"renderer":image.name,"build":gatekit_session::BUILD,"pid":pid,"creation_filetime":process.creation_filetime,"rvas":roots.describe(),"samples":2,"registry":data})
    );
    Ok(())
}
