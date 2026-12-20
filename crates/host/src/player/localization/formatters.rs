//! Private callbacks belong to the package contributing a translation.
//! A catalog replacement publishes its text and callback instances together.
use super::{Catalog, Gender, LocaleInput, packages};
use crate::player::wasm::Guest;
use gatekit_i18n::{FormatRequest, Formatter};
use gatekit_packages::{LOCALE_FORMATTERS, Manifest};
use gatekit_sdk::formatter::{Value, encode};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

pub(super) type Module = Arc<Mutex<Guest>>;

pub(super) fn load(pinned: &mut packages::Pinned, manifest: &Manifest) -> io::Result<Module> {
    let bytes = pinned
        .resource(manifest, LOCALE_FORMATTERS, packages::validate::WASM_LIMIT)?
        .ok_or_else(|| io::Error::other("Unbound locale formatter"))?;
    let requirements = gatekit_packages::wasm(&bytes)?;
    let guest = Guest::load(&bytes, &requirements)?;
    Ok(Arc::new(Mutex::new(guest)))
}

struct Modules(HashMap<String, Module>);

pub(super) fn attach(catalog: Catalog, inputs: &[LocaleInput]) -> io::Result<Catalog> {
    let mut modules = HashMap::new();
    for input in inputs {
        if let Some(module) = &input.formatters
            && modules
                .insert(input.owner.clone(), module.clone())
                .is_some()
        {
            return Err(io::Error::other("Ambiguous locale formatter owner"));
        }
    }
    if modules.is_empty() {
        return Ok(catalog);
    }
    Ok(catalog.with_formatter(Arc::new(Modules(modules))))
}

fn gender(gender: Gender) -> gatekit_sdk::Gender {
    match gender {
        Gender::Male => gatekit_sdk::Gender::Male,
        Gender::Female => gatekit_sdk::Gender::Female,
        Gender::Neutral => gatekit_sdk::Gender::Neutral,
    }
}

fn argument(value: &serde_json::Value) -> Option<Value<'_>> {
    use serde_json::Value as Json;
    Some(match value {
        Json::String(s) => Value::Text(s),
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) if n.is_i64() => Value::Integer(n.as_i64()?),
        Json::Number(n) if n.is_u64() => Value::Unsigned(n.as_u64()?),
        Json::Number(n) => Value::Number(n.as_f64()?),
        _ => return None,
    })
}

impl Formatter for Modules {
    fn format(&self, request: FormatRequest<'_>) -> Result<String, String> {
        let module = self
            .0
            .get(request.source)
            .ok_or("Missing formatter owner")?;
        let args = request
            .args
            .as_object()
            .ok_or("Expected named arguments")?
            .iter()
            .map(|(key, value)| Some((key.as_str(), argument(value)?)))
            .collect::<Option<Vec<_>>>()
            .ok_or("Invalid formatter argument")?;
        let input = encode(
            request.language,
            gender(request.variant.speaker),
            gender(request.variant.listener),
            &args,
        )
        .ok_or("Formatter input exceeds guest scratch space")?;
        module
            .try_lock()
            .map_err(|_| "Formatter busy")?
            .format(request.id, &input)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Formatter declined".into())
    }
}
