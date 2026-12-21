use crate::{Result, error};
use serde_json::{Value, json};
pub fn help(request: &Value) -> Result<Value> {
    let mut reference: Value = serde_json::from_str(include_str!("../api.json"))?;
    reference["features"] = json!({"dbi":cfg!(feature="dbi")});
    if let Some(operation) = request.get("operation").filter(|v| !v.is_null()) {
        let name = operation
            .as_str()
            .ok_or_else(|| error("operation must be a string"))?;
        return reference["operations"]
            .get(name)
            .cloned()
            .ok_or_else(|| error("unknown operation in help"));
    }
    match request.get("full") {
        Some(Value::Bool(true)) => Ok(reference),
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(
            json!({"workflow":reference["workflow"],"features":reference["features"],"qualification":reference["qualification"],"wire_numbers":reference["wire_numbers"],"operations":reference["operations"].as_object().unwrap().keys().collect::<Vec<_>>(),"transport":reference["transport"],"numbers":reference["numbers"],"detail":"help full:true or help operation:name"}),
        ),
        _ => Err(error("full must be a boolean")),
    }
}

pub fn doctor(process: Option<&crate::memory::Process>, candlekeep: bool) -> Value {
    static PROBE: u8 = 0xa5;
    let read = crate::memory::Process::open(std::process::id(), false)
        .and_then(|process| process.read((&PROBE as *const u8) as u64, 1));
    let native_read = match read {
        Ok(bytes) if bytes == [PROBE] => json!({"ok":true}),
        Ok(_) => json!({"ok":false,"error":"unexpected self-read bytes"}),
        Err(e) => json!({"ok":false,"error":e.to_string()}),
    };
    let target = process.map(|process| {
        let modules = process
            .modules()
            .map(|modules| json!({"ok":true,"count":modules.len()}))
            .unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}));
        json!({"pid":process.pid,"creation_filetime":process.creation_filetime,"modules":modules})
    });
    let decompiler = match crate::decompiler::packaged_tools() {
        Ok((java, ghidra)) => {
            let ready = crate::decompiler::packaged_ready();
            json!({"packaged_tools_ready":ready,"java":java,"ghidra":ghidra,
                "override_fields":["java","installation"]})
        }
        Err(e) => json!({"packaged_tools_ready":false,"error":e.to_string()}),
    };
    let nasm = crate::assembler::packaged_nasm().ok();
    let bundled = nasm.as_ref().is_some_and(|path| path.is_file());
    json!({
        "version":env!("CARGO_PKG_VERSION"),
        "platform":{"os":std::env::consts::OS,"arch":std::env::consts::ARCH},
        "native_read":native_read,
        "target":target,
        "candlekeep":{"configured":candlekeep},
        "backends":{
            "disassembler":{"built_in":true,"engine":"iced-x86"},
            "decompiler":decompiler,
            "assembler":{"packaged_tools_ready":bundled, "nasm":nasm,
                "requires_explicit_paths": if bundled {vec![]} else {vec!["NASM"]}},
            "stalker":{"compiled":cfg!(feature="dbi"),"qualification":"experimental"}
        }
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_data_requires_a_bounded_file_span() {
        let mut session = crate::protocol::Session::default();
        let path = std::env::current_exe().unwrap();
        let mut read = |rva: u64, size: usize| {
            session.execute(json!({
                "op":"read_file_rva","path":path,"rva":rva,"size":size
            }))
        };
        let dos = read(0, 64).unwrap();
        assert_eq!(dos["bytes"][0], b'M');
        assert_eq!(dos["bytes"][1], b'Z');
        let offset = u32::from_le_bytes(std::array::from_fn(|i| {
            dos["bytes"][60 + i].as_u64().unwrap() as u8
        }));
        let pe = read(offset.into(), 4).unwrap();
        assert_eq!(pe["bytes"], json!([80, 69, 0, 0]));
        assert_eq!(pe["image_base"], dos["image_base"]);
        assert_eq!(pe["rva"], offset);
        assert!(read(0, 0).is_err());
        assert!(read(0, 65537).is_err());
        assert!(read(u64::MAX, 4).is_err());
    }
    #[test]
    fn lossless_requests_validate_before_mutation_and_explain_captured_string_registers() {
        let mut session = crate::protocol::Session::default();
        let mut name = json!({"op":"name","module":"fixture.exe","rva":"18446744073709551615","name":"Candidate","verified":false,"evidence":[]});
        name["lossless"] = json!("bad");
        assert!(session.execute(name.clone()).is_err());
        assert_eq!(
            session.execute(json!({"op":"symbols"})).unwrap()["symbols"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        name["lossless"] = json!(true);
        session.execute(name).unwrap();
        assert_eq!(
            session
                .execute(json!({"op":"symbols","lossless":true}))
                .unwrap()["symbols"][0]["rva"],
            "18446744073709551615"
        );
        assert_eq!(
            session.execute(json!({"op":"symbols"})).unwrap()["symbols"][0]["rva"].as_u64(),
            Some(u64::MAX)
        );
        let result=session.execute(json!({"op":"explain_hit","watched":4096,"watch_size":4,"hit":{"rip":8195,"code":{"address":8192,"bytes":[137,71,12]},"registers":{"rdi":"4084","rax":"18446744073709551615"}}})).unwrap();
        assert_eq!(
            result["candidates"][0]["memory"][0]["effective_address"],
            4096
        );
    }
    #[test]
    fn reference_names_are_implemented() {
        let reference = help(&json!({"full":true})).unwrap();
        let summary = help(&json!({})).unwrap();
        assert_eq!(summary["features"], reference["features"]);
        assert_eq!(
            summary["operations"],
            json!(
                reference["operations"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect::<Vec<_>>()
            )
        );
        let mut session = crate::protocol::Session::default();
        for name in reference["operations"].as_object().unwrap().keys() {
            if let Err(e) = session.execute(json!({"op":name})) {
                assert!(
                    !e.to_string().starts_with("unknown op;"),
                    "unimplemented documented operation {name}"
                );
            }
        }
    }
}
