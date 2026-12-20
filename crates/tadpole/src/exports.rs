//! Resolve named/ordinal exports through loaded-module PE forwarders, without local ASLR assumptions.
use crate::{Result, error, file::PeFile, memory::Process};
use serde::Serialize;
#[derive(Serialize)]
pub struct ResolvedExport {
    pub address: u64,
    pub module: String,
    pub rva: u32,
    pub chain: Vec<String>,
}
pub fn resolve(process: &Process, module: &str, name: &str) -> Result<ResolvedExport> {
    let modules = process.modules()?;
    let mut module = module.to_string();
    let mut name = name.to_string();
    let mut chain = vec![];
    for _ in 0..16 {
        if !module.to_ascii_lowercase().ends_with(".dll")
            && !module.to_ascii_lowercase().ends_with(".exe")
        {
            module.push_str(".dll");
        }
        let loaded=modules.iter().find(|m|m.name.eq_ignore_ascii_case(&module)).ok_or_else(||error(format!("forwarded module {module} is not loaded; API-set contract resolution is not implicit")))?;
        let mut file = PeFile::open(std::path::Path::new(&loaded.path))?;
        let ordinal = name.strip_prefix('#').map(str::parse::<u32>).transpose()?;
        let export = file
            .exports()?
            .into_iter()
            .find(|e| ordinal.is_some_and(|o| o == e.ordinal) || e.names.contains(&name))
            .ok_or_else(|| error(format!("export {module}!{name} missing")))?;
        chain.push(format!("{}!{name}", loaded.name));
        if let Some(forward) = export.forwarded {
            let (next, symbol) = forward
                .rsplit_once('.')
                .ok_or_else(|| error("malformed PE export forwarder"))?;
            module = next.into();
            name = symbol.into();
        } else {
            if export.rva >= loaded.size {
                return Err(error("export RVA outside loaded image"));
            }
            return Ok(ResolvedExport {
                address: loaded.base + export.rva as u64,
                module: loaded.name.clone(),
                rva: export.rva,
                chain,
            });
        }
    }
    Err(error(
        "export forwarder chain exceeds 16 entries or is cyclic",
    ))
}
