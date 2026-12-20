use gatekit_binary::pe::PeFile;
use gatekit_candlekeep::{Result, Store};
use std::path::Path;

pub struct RetailImage<'a> {
    store: &'a Store,
    sha256: String,
    pub file: PeFile,
}

impl<'a> RetailImage<'a> {
    pub fn open(store: &'a Store, path: &Path, variant: &str) -> Result<Self> {
        let mut file = PeFile::open(path)?;
        let sha256 = file.sha256()?;
        if !store.images()?.iter().any(|i| {
            i.sha256 == sha256
                && i.product == "bg3"
                && i.build == "27290467"
                && i.variant == variant
                && i.image_size == file.info.image_size
        }) {
            return Err(format!("Expected retail BG3 27290467 {variant}, got {sha256}").into());
        }
        Ok(Self {
            store,
            sha256,
            file,
        })
    }

    pub fn rva(&self, name: &str, kind: &str, length: Option<u32>) -> Result<u32> {
        let symbols = self.store.resolve(name, Some(&self.sha256))?;
        if let [symbol] = symbols.as_slice()
            && symbol.kind == kind
            && let [binding] = symbol.bindings.as_slice()
            && binding.method == "reviewed"
            && (length.is_none() || binding.length == length)
            && !binding.observations.is_empty()
        {
            return Ok(binding.location.rva);
        }
        Err(format!(
            "Expected a unique reviewed {kind} binding for {name} in {}",
            self.sha256
        )
        .into())
    }
}
