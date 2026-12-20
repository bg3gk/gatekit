use super::*;

#[test]
fn a_body_requires_an_identical_trace_and_receipt_on_a_direct_observation() -> Result<()> {
    let mut sample = Observation {
        key: "sample".into(),
        origin: Origin::Observation,
        source: "fixture".into(),
        source_key: "file".into(),
        source_sha256: "a".repeat(64),
        method: "read".into(),
        scope: "one capture".into(),
        summary: "unchanged".into(),
        target: None,
        trace: Some("sample".into()),
        receipt: Some(gatekit_candlekeep::research::Receipt {
            key: "sample".into(),
            body: Some("observation".into()),
            body_sha256: None,
        }),
    };
    assert_eq!(body(&sample)?, "observation");
    sample.trace = None;
    assert!(body(&sample).is_err());
    sample.trace = Some("another".into());
    assert!(body(&sample).is_err());
    sample.trace = Some(sample.key.clone());
    sample.receipt.as_mut().unwrap().key = "another".into();
    assert!(body(&sample).is_err());
    sample.receipt.as_mut().unwrap().key = sample.key.clone();
    sample.origin = Origin::Fixture;
    assert!(body(&sample).is_err());
    sample.receipt = None;
    assert!(body(&sample).is_err());
    Ok(())
}

#[test]
fn an_absent_catalog_leaves_the_profile_unchanged() -> Result<()> {
    let root =
        std::env::current_exe()?.with_file_name(format!("private-review-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    let folder = root.join("GateKit");
    std::fs::create_dir(&folder)?;
    assert!(Reviews::optional(&root)?.is_none());
    assert!(Reviews::open(&root).is_err());
    assert_eq!(std::fs::read_dir(&folder)?.count(), 0);
    std::fs::remove_dir(folder)?;
    std::fs::remove_dir(root)?;
    Ok(())
}
