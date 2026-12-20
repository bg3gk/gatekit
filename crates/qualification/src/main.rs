//! Offline integration fixture. The provider owns a Rust value inside this process.
use gatekit_host::{FixtureVisibility, Host, Receipt, Visibility};
use std::error::Error;

#[path = "../../../examples/parade-gear/lib.rs"]
mod parade_gear;
#[path = "../../../examples/quiet-helm/lib.rs"]
mod quiet_helm;

const CARD: &str = "fixture.helmet.visibility";

fn helmet_receipts() -> Result<[(&'static str, Receipt); 4], Box<dyn Error>> {
    let mut host = Host::new(CARD.into());
    let mut provider = FixtureVisibility::new(true);
    let quiet = host.load("quiet-helm", quiet_helm::visible())?;
    host.load("parade-gear", parade_gear::visible(false))?;
    let agreement = host.reconcile(&mut provider, None);
    assert_eq!(agreement.decision, Some(false));

    let parade = host.load("parade-gear", parade_gear::visible(true))?;
    let conflict = host.reconcile(&mut provider, None);
    assert!(conflict.decision.is_none() && conflict.observed.visible);
    let preference = host.reconcile(&mut provider, Some("quiet-helm"));
    assert_eq!(preference.decision, Some(false));

    // A separate writer takes ownership of the same value.
    let external = provider.compare_write(provider.sample(), false)?;
    assert!(host.unload("quiet-helm", quiet));
    assert!(host.unload("parade-gear", parade));
    let release = host.reconcile(&mut provider, None);
    assert!(release.release_superseded && release.submission.is_none());
    assert_eq!(release.observed, external);
    Ok([
        ("agreement", agreement),
        ("conflict", conflict),
        ("preference", preference),
        ("release", release),
    ])
}

fn main() -> Result<(), Box<dyn Error>> {
    for (step, receipt) in helmet_receipts()? {
        println!("Offline helmet visibility / {step} / {}", receipt.explain());
    }
    Ok(())
}

#[test]
fn replay_keeps_both_claims_until_release() -> Result<(), Box<dyn Error>> {
    let [(_, agreed), (_, opposed), (_, preferred), (_, released)] = helmet_receipts()?;
    for receipt in [&agreed, &opposed, &preferred, &released] {
        assert_eq!(receipt.card, CARD);
        assert!(!receipt.explain().is_empty());
    }
    assert_eq!(agreed.participants.len(), 2);
    assert_eq!(
        agreed.participants["quiet-helm"],
        opposed.participants["quiet-helm"]
    );
    assert_ne!(
        agreed.participants["parade-gear"],
        opposed.participants["parade-gear"]
    );
    assert_eq!(opposed.participants, preferred.participants);
    assert!(released.participants.is_empty());
    Ok(())
}
