//! Offline policies only supply their completed proposal to Host. Runtime
//! isolation of compiled guests is covered by
//! `player::wasm::tests::wasm_trap_preserves_the_independent_counter`.
use gatekit_host::Host;

#[path = "../../../examples/parade-gear/lib.rs"]
mod parade_gear;
#[path = "../../../examples/quiet-helm/lib.rs"]
mod quiet_helm;

#[test]
fn parade_setting_does_not_change_the_quiet_claim() -> Result<(), String> {
    for parade_first in [false, true] {
        let mut host = Host::new("fixture.helmet.visibility".into());
        if parade_first {
            host.load("parade", parade_gear::visible(false))?;
        }
        let quiet = host.load("quiet", quiet_helm::visible())?;
        if !parade_first {
            host.load("parade", parade_gear::visible(false))?;
        }
        assert_eq!(host.decision(None), Some(false));
        host.load("parade", parade_gear::visible(true))?;
        assert_eq!(host.decision(None), None);
        assert_eq!(host.decision(Some("parade")), Some(true));
        assert_eq!(host.decision(Some("quiet")), Some(false));
        assert_eq!(host.participants()["quiet"].generation, quiet);
        assert!(host.unload("quiet", quiet));
        assert_eq!(host.decision(None), Some(true));
    }
    Ok(())
}

#[test]
fn failed_setting_update_preserves_the_working_generation() -> Result<(), String> {
    let mut host = Host::new("fixture.helmet.visibility".into());
    let update = |host: &mut Host, input: &str| {
        let setting = serde_json::from_str(input).map_err(|e| e.to_string())?;
        host.load("parade", parade_gear::visible(setting))
    };
    let first = update(&mut host, "false")?;
    for invalid in ["null", "0", r#""true""#] {
        assert!(update(&mut host, invalid).is_err());
        assert_eq!(host.participants()["parade"].generation, first);
        assert_eq!(host.decision(None), Some(false));
    }
    assert_eq!(update(&mut host, "true")?, first + 1);
    assert_eq!(host.decision(None), Some(true));
    assert!(!host.unload("parade", first));
    Ok(())
}
