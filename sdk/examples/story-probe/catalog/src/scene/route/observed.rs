//! Join an exported client sample to the same story boundary and a pinned
//! localized graph. This remains an offline observation, with no input path.
use super::*;
use std::io::Read;

fn document(path: &Path) -> io::Result<(String, String)> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take((1 << 20) + 1)
        .read_to_end(&mut data)?;
    require(data.len() <= 1 << 20, "Oversized conversation observation")?;
    Ok((
        std::str::from_utf8(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data))
            .map_err(io::Error::other)?
            .to_owned(),
        digest(&data),
    ))
}

fn scene(report: &Value, sample: &Value) -> io::Result<&'static str> {
    let cfg: Value = serde_json::from_str(include_str!("../../../../fixtures/basic-level.json"))?;
    let client = &sample["client"];
    let vm = &client["dialogue"];
    let interaction = &report["interaction"];
    let trial = interaction["trial"]
        .as_array()
        .and_then(|rows| rows.last())
        .ok_or_else(|| io::Error::other("No interaction witness"))?;
    let name = match interaction["stage"].as_str() {
        Some("OrdinaryActive") if trial["selector"] == 5 => "ordinary",
        Some("OperationActive") if trial["selector"] == 8 => "operation",
        _ => return Err(io::Error::other("Expected a confirmed active conversation")),
    };
    require(
        sample["armed"] == report["armed"]
            && sample["mapping"] == 1
            && sample["samples"] == 2
            && sample["atomic"] == false
            && client["world"] == 1
            && client["campaign"] == cfg["campaign"]
            && client["stage"] == interaction["stage"]
            && client["hero"] == cfg["host"]
            && client["speaker"] == crate::actors::VOLO
            && vm["selected_hero"] == true
            && vm["active_dialogue"] == true
            && vm["records"] == 1
            && vm["model"]["DialogInstanceID"] == client["instance"]
            && client["instance"].is_i64()
            && client["action_permission"] == false,
        "Unverified client, mapping or dialogue instance",
    )?;
    for participant in ["hero", "speaker"] {
        let query = &trial["dialogs"][participant]["SpeakerGetDialog"];
        require(
            query["dialog"] == client["resource"]
                && query["instance"] == client["instance"]
                && trial["pair"]["conditions"][participant]["actor"] == client[participant],
            "Wrong speaker, graph or instance",
        )?;
    }
    Ok(name)
}

fn labels(node: &Value) -> io::Result<impl Iterator<Item = (&str, &str)> + '_> {
    let tokens = node["handles"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing handles"))?;
    let lines = node["lines"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing localized lines"))?;
    require(
        tokens.len() == lines.len(),
        "Different localization cardinalities",
    )?;
    Ok(tokens
        .iter()
        .zip(lines)
        .filter_map(|(token, text)| Some((token.as_str()?, text.as_str()?))))
}

fn compare(graph: &Value, model: &Value, id: &str) -> io::Result<Value> {
    let nodes = graph["nodes"]
        .as_object()
        .ok_or_else(|| io::Error::other("Missing graph"))?;
    let node = nodes
        .get(id)
        .ok_or_else(|| io::Error::other("Target is not in this dialogue"))?;
    require(
        node["info"]["constructor"] == "TagQuestion"
            && node["info"]["speaker"] == "1"
            && node["info"]["UUID"] == id,
        "The target must be a choice for the observed hero",
    )?;
    let answers = model["Answers"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing Answers"))?;
    require(
        answers.len() <= 64 && model["ShowAnswers"].is_boolean(),
        "Incomplete answer list",
    )?;
    let next = &model["ContinueAnswer"];
    let shared = match next["binding"].as_str() {
        Some("absent" | "separate") if next["collection_index"].is_null() => None,
        Some("shared") => Some(
            next["collection_index"]
                .as_u64()
                .filter(|p| *p < answers.len() as u64)
                .ok_or_else(|| io::Error::other("Invalid shared index"))? as usize,
        ),
        _ => return Err(io::Error::other("Unknown ContinueAnswer relationship")),
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut matches = Vec::new();
    let wanted = labels(node)?.collect::<Vec<_>>();
    require(
        !wanted.is_empty() && wanted.len() == node["handles"].as_array().unwrap().len(),
        "Missing target translation",
    )?;
    for (i, row) in answers.iter().enumerate() {
        let body = &row["body"];
        require(
            row["collection_index"] == i
                && row["AnswerIdx"]
                    .as_u64()
                    .is_some_and(|index| index < 256 && seen.insert(index))
                && row["is_continue"] == (shared == Some(i))
                && row["Enabled"].is_boolean()
                && body["bytes"].as_u64().is_some_and(|n| n <= 16384)
                && body["sha256"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            "Incomplete or inconsistent answer object",
        )?;
        for &(token, text) in &wanted {
            if body["bytes"] != text.len() || body["sha256"] != digest(text.as_bytes()) {
                continue;
            }
            // Distinct nodes can reuse either a handle or a translation.
            let mut occurrences = 0;
            for other in nodes.values() {
                occurrences += labels(other)?.filter(|(_, t)| *t == text).count();
            }
            matches.push((row, token, occurrences));
        }
    }
    let state = match matches.as_slice() {
        _ if shared.is_some() => "shared",
        _ if model["ShowAnswers"] != true => "hidden",
        [] => "missing",
        [(row, _, 1)] if row["Enabled"] == true => "observed",
        [(_, _, 1)] => "disabled",
        _ => "ambiguous",
    };
    let choice = if let [(row, handle, 1)] = matches.as_slice()
        && state == "observed"
    {
        json!({"AnswerIdx":row["AnswerIdx"],"collection_index":row["collection_index"],"handle":handle,
            "bytes":row["body"]["bytes"],"sha256":row["body"]["sha256"]})
    } else {
        Value::Null
    };
    Ok(
        json!({"state":state,"choice":choice,"matching_labels":matches.len(),"ShowAnswers":model["ShowAnswers"],
        "ContinueAnswer":next,"node":id,"action_permission":false}),
    )
}

pub(crate) fn read(
    data: &Path,
    report: &Path,
    sample: &Path,
    log: &Path,
    id: &str,
) -> io::Result<()> {
    let (raw, hash) = document(report)?;
    let (record, source) = document(sample)?;
    let capture: Value = serde_json::from_str(&record)?;
    let client = &capture["client"];
    require(
        capture["replay_sha256"] == hash,
        "Mismatched story report bytes",
    )?;
    let journal = client["journal_sha256"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing journal digest"))?;
    let replay = crate::replay::confirm(&raw, log, journal)?;
    let stage = scene(&replay, &capture)?;
    let routes = labels::evidence(data)?;
    let graph = &routes[stage];
    require(
        graph["resource"] == client["resource"],
        "Different conversation graph",
    )?;
    let result = compare(graph, &client["dialogue"]["model"], id)?;
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"authority":"RecordedModel","armed":replay["armed"],"world":client["world"],
        "resource":client["resource"],"instance":client["instance"],"scope":routes["scope"],"loca":routes["loca"],
        "sample_sha256":source,"replay_sha256":hash,"journal_sha256":journal,"observation":result})
        )?
    );
    Ok(())
}

#[cfg(test)]
fn model(len: usize, hash: &str) -> Value {
    json!({"ShowAnswers":true,"ContinueAnswer":{"binding":"absent","collection_index":null},
        "Answers":[{"Enabled":true,"collection_index":0,"AnswerIdx":0,"is_continue":false,
        "body":{"bytes":len,"sha256":hash}}]})
}

#[test]
#[ignore = "Set GATEKIT_DIALOGUE_REPLAY, GATEKIT_DIALOGUE_SAMPLE and GATEKIT_DIALOGUE_JOURNAL to an active report, its paired_gear observation and a later export"]
fn captured_boundary() -> io::Result<()> {
    let path = |key: &str| {
        std::env::var_os(key)
            .map(std::path::PathBuf::from)
            .ok_or_else(|| io::Error::other(format!("Missing {key}")))
    };
    let (source, sha) = document(&path("GATEKIT_DIALOGUE_REPLAY")?)?;
    let (data, _) = document(&path("GATEKIT_DIALOGUE_SAMPLE")?)?;
    let sample: Value = serde_json::from_str(&data)?;
    let log = path("GATEKIT_DIALOGUE_JOURNAL")?;
    assert_eq!(sample["replay_sha256"], sha);
    let digest = sample["client"]["journal_sha256"].as_str().unwrap();
    let report = crate::replay::confirm(&source, &log, digest)?;
    scene(&report, &sample)?;
    let mut stale = report.clone();
    stale["generations"] = json!(2);
    assert!(crate::replay::confirm(&serde_json::to_string_pretty(&stale)?, &log, digest).is_err());
    assert!(crate::replay::confirm(&source, &log, &sha).is_err());
    for key in ["instance", "hero", "speaker", "world"] {
        let mut other = sample.clone();
        other["client"][key] = Value::Null;
        assert!(scene(&report, &other).is_err());
    }
    Ok(())
}

#[test]
fn only_an_unambiguous_graph_and_list_entry_identify_a_candidate() -> io::Result<()> {
    let mut graph = json!({"nodes":{"goal":{"info":{"UUID":"goal","speaker":"1","constructor":"TagQuestion"},
        "handles":["handle"],"lines":["Candidate"]}}});
    let mut record = model(9, &digest(b"Candidate"));
    let observed = compare(&graph, &record, "goal")?;
    assert_eq!(observed["state"], "observed");
    assert_eq!(observed["choice"]["handle"], "handle");
    assert_eq!(observed["action_permission"], false);
    record["Answers"][0]["Enabled"] = json!(false);
    assert_eq!(compare(&graph, &record, "goal")?["state"], "disabled");
    let mut second = record["Answers"][0].clone();
    second["collection_index"] = json!(1);
    second["AnswerIdx"] = json!(1);
    second["Enabled"] = json!(true);
    record["Answers"].as_array_mut().unwrap().push(second);
    assert_eq!(compare(&graph, &record, "goal")?["state"], "ambiguous");
    record["Answers"].as_array_mut().unwrap().pop();
    graph["nodes"]["duplicate"] = graph["nodes"]["goal"].clone();
    assert_eq!(compare(&graph, &record, "goal")?["state"], "ambiguous");
    record["Answers"][0]["body"]["bytes"] = json!(8);
    assert_eq!(compare(&graph, &record, "goal")?["state"], "missing");
    record["ShowAnswers"] = json!(false);
    assert_eq!(compare(&graph, &record, "goal")?["state"], "hidden");
    record["ContinueAnswer"] = json!({"binding":"shared","collection_index":0});
    assert!(compare(&graph, &record, "goal").is_err());
    record["Answers"][0]["is_continue"] = json!(true);
    let shared = compare(&graph, &record, "goal")?;
    assert_eq!(shared["state"], "shared");
    assert!(shared["choice"].is_null());
    assert!(compare(&graph, &record, "different").is_err());
    Ok(())
}

#[test]
#[ignore = "Set GATEKIT_BG3_DATA to the stock Data folder"]
fn operation_choices_match_exact_localized_bytes_and_exclude_continue() -> io::Result<()> {
    let root = std::env::var_os("GATEKIT_BG3_DATA")
        .ok_or_else(|| io::Error::other("Missing data directory"))?;
    let routes = labels::evidence(Path::new(&root))?;
    let graph = &routes["operation"];
    for (id, len, hash) in [
        (
            "b960876e-bf66-92fb-f55c-41c39152798b",
            97,
            "c05a148971bce778fd65203f4d86813fdec8d88038d40d0d7643806fcf74950e",
        ),
        (
            "bb90f8f8-d9df-4985-4c1b-3bd3c5604612",
            11,
            "b412415c4efd03a3f1d90409b876ac424c2b945918ab7fedde9de0c5fb44c7d1",
        ),
        (
            "a4ae11eb-299b-334d-f477-387476ed8445",
            79,
            "6820c33e2e261427bb60c5b11b42d023288817b0f810192db638acb4eef69bc0",
        ),
        (
            "5f820c3c-a7ab-6e5e-c5b7-af1127566d1c",
            64,
            "f11166707b00c22e135f6d8f2d762674d50535b3fdf8eae3fbc27a59c5d1e88a",
        ),
    ] {
        assert_eq!(compare(graph, &model(len, hash), id)?["state"], "observed");
        let mut transition = model(
            21,
            "51856e8f1df452ef3ad8eefc1769c1de3f53906e7fe74d5be1567419d057b3c5",
        );
        transition["ShowAnswers"] = json!(false);
        transition["Answers"][0]["is_continue"] = json!(true);
        transition["ContinueAnswer"] = json!({"binding":"shared","collection_index":0});
        let absent = compare(graph, &transition, id)?;
        assert_eq!(absent["state"], "shared");
        assert_eq!(absent["matching_labels"], 0);
        assert!(absent["choice"].is_null());
    }
    Ok(())
}
