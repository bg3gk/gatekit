//! Exercise a dedicated fixture profile using the public Manager interface.
//! The two imports come from the localization_matrix fixture, the packages
//! from the SDK. No saves, live sessions or unrelated mods are required.
use clap::Parser;
use gatekit_tadpole::{Result, error};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, process::Command, time::Instant};

const IDS: [&str; 4] = [
    "import:PA.pak",
    "import:PB.pak",
    "gatekit:gatekit/arcana",
    "gatekit:gatekit/frost",
];
const KEY: &str = "ru/bg3/hf1780090g5d03g4f06ga676gbff6e9017b14";

#[derive(Parser)]
struct Fixture {
    cli: PathBuf,
    #[arg(long,value_parser=["dx11","vulkan"])]
    renderer: Option<String>,
}
impl Fixture {
    fn cli(&self, arguments: &[&str]) -> Result<Value> {
        let output = Command::new(&self.cli)
            .args(arguments)
            .args(["-p", "A", "--json"])
            .output()?;
        if !output.status.success() {
            return Err(error(format!(
                "{}: {} {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    }
    fn list(&self) -> Result<Value> {
        let view = self.cli(&["content", "list", "--locale", "ru"])?;
        let ids: Vec<String> = serde_json::from_value(view["priorities"].clone())?;
        if ids.len() != IDS.len()
            || ids.iter().map(String::as_str).collect::<BTreeSet<_>>() != IDS.into_iter().collect()
            || view["mods"].as_array().map(Vec::len) != Some(2)
            || view["packages"].as_array().map(Vec::len) != Some(2)
        {
            return Err("Expected only the four localization fixtures in profile A".into());
        }
        Ok(view)
    }
    fn run(&self, renderer: &str, case: &[usize]) -> Result<()> {
        let before = self.list()?;
        let expected = before["priorities"].to_string();
        let mut next = case.to_vec();
        next.extend((0..4).filter(|i| !case.contains(i)));
        let mut order = vec!["content", "order", "--expected", &expected];
        order.extend(next.iter().map(|&i| IDS[i]));
        self.cli(&order)?;
        for (i, id) in IDS.iter().enumerate() {
            let (origin, name) = id.split_once(':').unwrap();
            self.cli(&[
                if origin == "import" {
                    "mods"
                } else {
                    "packages"
                },
                if case.contains(&i) {
                    "enable"
                } else {
                    "disable"
                },
                name,
            ])?;
        }
        let start = Instant::now();
        let view = self.list()?;
        let preview_time = start.elapsed();
        if view["priorities"] != json!(next.iter().map(|&i| IDS[i]).collect::<Vec<_>>()) {
            return Err("Enablement changed the content order".into());
        }
        let conflict = view["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == KEY);
        let start = Instant::now();
        let session = self.cli(&[
            "run",
            "--inactive",
            "--menu",
            "--mute",
            "--renderer",
            renderer,
            "--timeout",
            "210",
        ])?;
        let launch = start.elapsed();
        let probe = std::env::current_exe()?.with_file_name("translated_strings.exe");
        let read = Command::new(probe).arg(session["pid"].to_string()).output();
        let status = self.cli(&["status"])?;
        if status["pid"] != session["pid"] || status["session"] != session["session"] {
            return Err("Renderer identity changed during the experiment".into());
        }
        self.cli(&["stop"])?;
        let read = read?;
        if !read.status.success() {
            return Err(error(String::from_utf8_lossy(&read.stderr)));
        }
        let report: Value = serde_json::from_slice(&read.stdout)?;
        let labels = report["pools"][0]["labels"]
            .as_array()
            .ok_or("No primary translation pool")?;
        let actual = labels
            .iter()
            .filter_map(|row| row["text"].as_str())
            .filter(|text| text.ends_with("-14"))
            .collect::<Vec<_>>();
        let prediction = conflict.and_then(|row| row["result"].as_str());
        println!(
            "{}",
            json!({"renderer":renderer,"active":case.iter().map(|&i|IDS[i]).collect::<Vec<_>>(),
            "inspection_ms":preview_time.as_millis(),"launch_ms":launch.as_millis(),"preview":prediction,
            "registered":actual,"session":session,"pools":report["pools"]})
        );
        if actual.len() != 1 || (case.contains(&2) && Some(actual[0]) != prediction) {
            return Err("Registered translation did not match the resolved value".into());
        }
        Ok(())
    }
}
fn main() -> Result<()> {
    let fixture = Fixture::parse();
    if fixture.cli(&["status"])?["state"] != "stopped" {
        return Err("Fixture already running".into());
    }
    for renderer in ["dx11", "vulkan"] {
        if fixture.renderer.as_deref().is_some_and(|r| r != renderer) {
            continue;
        }
        for sequence in [
            &[0, 1][..],
            &[0, 2],
            &[2, 1],
            &[2, 3],
            &[1, 2, 0],
            &[2, 0, 3],
        ] {
            fixture.run(renderer, sequence)?;
        }
    }
    Ok(())
}
