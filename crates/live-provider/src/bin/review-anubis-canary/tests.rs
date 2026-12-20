use super::*;

const ENTITY: &str = "3b238fdb-55df-4b3e-b766-da294c0f2f96";
const BASELINE: &str = r#"<save>
    <region id="ModuleSettings"><node id="ModuleSettings"/></region>
    <region id="Characters"><node id="Characters"/></region>
</save>"#;

// LSX positions are process-local. An unrelated variable with the same name
// and an unused false scalar ensure the reader follows the selected state.
fn level(names: &[&str], offset: usize) -> String {
    let mut variables = String::new();
    let mut scalars = String::new();
    let mut entries = String::new();
    for n in 0..offset + names.len() {
        let flag = u8::from(n >= offset);
        scalars.push_str(&format!(
            r#"<node id="Scalar"><children><node id="DataIndex">
            <attribute id="DataIndex" type="int32" value="0"/>
            <attribute id="EntryIndex" type="int32" value="{n}"/>
        </node></children></node>"#
        ));
        entries.push_str(&format!(
            r#"<node id="Entry"><attribute id="Value" type="int8" value="{flag}"/></node>"#
        ));
    }
    for (i, name) in names.iter().enumerate() {
        let n = offset + i;
        variables.push_str(&format!(
            r#"<node id="Variable"><attribute id="Name" type="LSString" value="{name}"/>
            <children><node id="Value"><attribute id="Kind" type="int16" value="0"/>
                <attribute id="Index" type="uint32" value="{n}"/>
            </node></children></node>"#
        ));
    }
    let count = names.len();
    format!(
        r#"<save>
        <region id="ModuleSettings"><node id="ModuleSettings"><children>
          <node id="ModuleSettings"><children><node id="Mods"><children><node id="ModuleShortDesc">
            <attribute id="UUID" type="guid" value="{CARRIER}"/>
            <attribute id="Folder" type="LSString" value="GateKitEffect"/>
          </node></children></node></children></node>
        </children></node></region>
        <region id="Characters"><node id="Characters"><children>
          <node id="CharacterFactory"><children><node id="Creators"><children><node id="Creator">
            <attribute id="TemplateID" type="FixedString" value="{TEMPLATE}"/>
            <attribute id="Entity" type="guid" value="{ENTITY}"/>
          </node></children></node></children></node>
        </children></node></region>
        <region id="AnubisFramework"><node id="AnubisFramework"><children>
          <node id="Component">
            <attribute id="Handle" type="guid" value="{ENTITY}"/>
            <attribute id="ConfigName" type="LSString" value="{CONFIG}"/>
            <attribute id="TreeIndex" type="int32" value="0"/>
          </node>
          <node id="Tree"><attribute id="SelectedNode" type="LSString" value="{ACTION}"/>
            <children><node id="State"><attribute id="Path" type="LSString" value="{STATE}"/>
              <attribute id="Initialized" type="bool" value="True"/>
              <children><node id="ValueIndices">
                <attribute id="Begin" type="int32" value="1"/>
                <attribute id="Count" type="int32" value="{count}"/>
              </node></children>
            </node></children>
          </node>
          <node id="Variable"><attribute id="Name" type="LSString" value="played"/></node>
          {variables}{scalars}
          <node id="Data"><attribute id="TypeName" type="LSString" value="Boolean"/>
            <children>{entries}</children>
          </node>
        </children></node></region>
    </save>"#
    )
}

#[test]
fn follows_the_selected_entity_and_variable_at_distinct_scalar_indices() {
    for offset in [1, 4] {
        let sample = level(&["played"], offset);
        compare(BASELINE, &sample, false).unwrap();
        assert!(compare(&sample, BASELINE, false).is_err());
        assert!(compare(&sample, &sample, false).is_err());
        assert!(compare(BASELINE, &sample, true).is_err());
    }
}

#[test]
fn rejects_mismatched_identity_and_unrelated_or_ambiguous_flags() {
    let sample = level(&["played"], 1);
    for invalid in [
        sample.replace(CARRIER, ENTITY),
        sample.replacen(ENTITY, CARRIER, 1),
        sample.replace(ENTITY, "00000000-0000-0000-0000-000000000000"),
        sample.replace(ACTION, STATE),
        sample.replace("True", "False"),
        sample.replace("Boolean", "Integer"),
        sample.replace(r#"type="uint32" value="1""#, r#"type="uint32" value="0""#),
        sample.replace(r#"id="Begin" type="int32" value="1""#, r#"id="Begin" type="int32" value="2""#),
        sample.replace(r#"id="TreeIndex" type="int32" value="0""#, r#"id="TreeIndex" type="int32" value="2147483648""#),
        sample.replace(r#"<node id="Tree">"#, r#"<node id="Component"><attribute id="TreeIndex" type="int32" value="0"/></node><node id="Tree">"#),
        level(&["played", "played"], 1),
    ] {
        assert!(compare(BASELINE, &invalid, false).is_err());
    }
}

#[test]
fn event_flags_must_share_the_same_state() {
    let flags = level(&["eventSent", "eventReceived"], 1);
    compare(BASELINE, &flags, true).unwrap();
    for names in [&["eventSent"], &["eventReceived"]] {
        assert!(compare(BASELINE, &level(names, 1), true).is_err());
    }
    assert!(compare(BASELINE, &flags, false).is_err());
}
