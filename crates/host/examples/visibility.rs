use gatekit_host::{FixtureVisibility, Host, Visibility};

#[path = "../../../examples/parade-gear/lib.rs"]
mod parade_gear;
#[path = "../../../examples/quiet-helm/lib.rs"]
mod quiet_helm;

fn main() -> Result<(), String> {
    let mut host = Host::new(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "fixture.helmet.visibility".into()),
    );
    let mut fixture = FixtureVisibility::new(true);
    let q = host.load("quiet-helm", quiet_helm::visible())?;
    let p = host.load("parade-gear", parade_gear::visible(false))?;
    println!("Offline helmet visibility fixture.");
    println!("{}", host.reconcile(&mut fixture, None).explain());
    let next = host.load("parade-gear", parade_gear::visible(true))?;
    assert!(!host.unload("parade-gear", p));
    println!("{}", host.reconcile(&mut fixture, None).explain());
    println!(
        "{}",
        host.reconcile(&mut fixture, Some("quiet-helm")).explain()
    );
    fixture.compare_write(fixture.sample(), false).unwrap();
    assert!(host.unload("quiet-helm", q));
    assert!(host.unload("parade-gear", next));
    let release = host.reconcile(&mut fixture, None);
    assert!(
        release.release_superseded && release.submission.is_none() && !release.observed.visible
    );
    println!("{}", release.explain());
    Ok(())
}
