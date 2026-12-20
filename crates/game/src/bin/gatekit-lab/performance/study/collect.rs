//! Append the next launch only. The controller starts, warms and closes the
//! session. No game command or profile change is issued by the observer.
use super::*;
use gatekit_game::{player::hold_route, profiles::publish_private};

pub(in crate::performance) struct Job {
    group: Group,
    sha256: String,
    floor: f64,
    paths: Vec<PathBuf>,
    reports: Vec<Value>,
    // Pin plan, directories and previously verified inputs through publication.
    _pins: Vec<fs::File>,
}

fn arm(group: &Group, i: usize) -> (&str, &Arm) {
    if i.is_multiple_of(2) {
        ("control", &group.control)
    } else {
        ("trial", &group.trial)
    }
}

pub(super) fn position(plan: &str, group: &Group, i: usize) -> Value {
    json!({"plan_sha256":plan,"group":group.name,"arm":arm(group,i).0,"pair":i/2+1})
}

impl Job {
    pub(in crate::performance) fn prepare(
        path: &Path,
        name: &str,
        workspace: &Path,
    ) -> Result<Self> {
        let path = gatekit_game::profile::resolve(path)?;
        let base = path.parent().ok_or("Missing study directory")?;
        let owner = workspace.ancestors().nth(4);
        if owner.is_some_and(|owner| base.starts_with(owner)) {
            return Err("Keep measurement reports outside the observed profile".into());
        }
        let mut pins = hold_route(base)?;
        let mut file = replay::open(&path, 128 * 1024)?;
        let (plan, sha256) = read_plan(&mut file)?;
        pins.push(file);
        let group = plan
            .group
            .into_iter()
            .find(|g| g.name == name)
            .ok_or("Unknown study group")?;
        if group.effect.is_none() {
            return Err("Automatic collection requires a single launch effect".into());
        }
        let mut job = Self {
            group,
            sha256,
            floor: plan.coverage_floor,
            paths: Vec::new(),
            reports: Vec::new(),
            _pins: pins,
        };
        let mut names = BTreeSet::new();
        let mut parents = BTreeSet::new();
        for i in 0..job.group.pairs * 2 {
            let path = expand(base, &arm(&job.group, i).1.reports, i / 2 + 1)?;
            if owner.is_some_and(|owner| path.starts_with(owner)) {
                return Err("A study output points inside the observed profile".into());
            }
            if !names.insert(path.to_string_lossy().to_uppercase()) {
                return Err("A study output is claimed more than once".into());
            }
            let parent = path.parent().ok_or("Missing output directory")?;
            if parents.insert(parent.to_owned()) {
                job._pins.extend(hold_route(parent)?);
            }
            if path.try_exists()? {
                if i != job.reports.len() {
                    return Err(
                        "Non-contiguous study. Preserve and review the earlier observations".into(),
                    );
                }
                let mut input = replay::open(&path, 32 * 1024 * 1024)?;
                let mut bytes = vec![];
                input.read_to_end(&mut bytes)?;
                job.accept(&bytes)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                job._pins.push(input);
            }
            job.paths.push(path);
        }
        if job.reports.len() == job.paths.len() {
            return Err("Study group already complete".into());
        }
        Ok(job)
    }

    pub(in crate::performance) fn configure(&self, opts: &mut Options) -> Result<()> {
        let markers = self.group.mode == Mode::Markers;
        let pause = self.group.control.preview_paused == Some(true);
        if opts.frames && !markers || opts.pause_preview && !pause {
            return Err("Marker options disagree with the study".into());
        }
        opts.frames = markers;
        opts.pause_preview = pause;
        opts.launch_evidence = true;
        if self.reports.first().is_some_and(|r| {
            r["duration_ms"] != opts.duration_ms || r["period_ms"] != opts.period_ms
        }) {
            return Err("Match the duration and sampling period of this group".into());
        }
        Ok(())
    }

    /// Reject another observation in the same process and a wrong selection
    /// before starting the sampling clock or acquiring a marker lease.
    pub(in crate::performance) fn verify(&self, run: &Value) -> Result<()> {
        let index = self.reports.len();
        let id = &run["identity"];
        self.group.verify_save(run)?;
        let setup = &run["configuration"];
        if id["image"]["variant"] != self.group.renderer
            || setup["startup"]["developer"] != false
            || (self.group.mode == Mode::Markers && setup["startup"]["frame_timing"] != true)
            || self.reports.iter().any(|other| {
                let old = &other["identity"];
                old["workspace"] != id["workspace"]
                    || old["session"] == id["session"]
                    || old["pid"] == id["pid"] && old["created_filetime"] == id["created_filetime"]
                    || other["launch"]["receipt"]["session"] == run["launch"]["receipt"]["session"]
            })
        {
            return Err(
                "Use one fresh non-developer launch in the selected workspace and timing mode"
                    .into(),
            );
        }
        let change = self.group.effect.as_ref().unwrap();
        if index == 0 {
            let packages = setup["packages"]
                .as_array()
                .ok_or("Missing launch packages")?;
            if (change == "host"
                && (setup["runtime"] != "GateKitMedia.dll" || !packages.is_empty()))
                || (change != "host"
                    && (setup["runtime"] != "GateKit.dll"
                        || packages.iter().any(|p| p["id"] == *change)))
            {
                return Err("Start with the control configuration".into());
            }
        } else if index == 1 {
            launch::effect(change, &self.reports, std::slice::from_ref(run))?;
        } else if setup != &self.reports[index % 2]["configuration"] {
            return Err(format!(
                "Expected {} for pair {}",
                arm(&self.group, index).0,
                index / 2 + 1
            )
            .into());
        }
        Ok(())
    }

    fn accept(&mut self, bytes: &[u8]) -> Result<()> {
        let run = audit::decode(bytes, false)?;
        let i = self.reports.len();
        let (label, configured) = arm(&self.group, i);
        if run["study"] != position(&self.sha256, &self.group, i) {
            return Err("Study plan, group or observation order changed".into());
        }
        self.group.verify(configured, &run)?;
        self.verify(&run)?;
        if self.reports.last().is_some_and(|r| {
            number(r, "window_end").unwrap() >= number(&run, "window_start").unwrap()
        }) || self.reports.first().is_some_and(|r| {
            ["duration_ms", "period_ms", "adapters"]
                .iter()
                .any(|k| r[*k] != run[*k])
        }) {
            return Err("Mismatched observation clocks, adapter or sampling setup".into());
        }
        let mut gaps = vec![];
        self.group
            .coverage(&run, i / 2 + 1, label, self.floor, &mut gaps);
        if let Some(control) = self.reports.last().filter(|_| i % 2 == 1) {
            let pair =
                audit::compare_prefix(std::slice::from_ref(control), std::slice::from_ref(&run))?;
            self.group
                .overlap(&pair["windows"][0], i / 2 + 1, self.floor, &mut gaps);
        }
        if !gaps.is_empty() {
            return Err(format!("Insufficient coverage: {}", json!(gaps)).into());
        }
        self.reports.push(run);
        Ok(())
    }

    pub(in crate::performance) fn publish(mut self, mut raw: Value) -> Result<Value> {
        let i = self.reports.len();
        let at = position(&self.sha256, &self.group, i);
        raw["study"] = at.clone();
        let bytes = serde_json::to_vec_pretty(&raw)?;
        if let Err(error) = self.accept(&bytes) {
            return Ok(json!({"complete":false,"reason":error.to_string(),"unpublished":raw}));
        }
        let output = &self.paths[i];
        publish_private(output, None, &bytes, false, || Ok(()))?;
        let next = (i + 1 < self.paths.len()).then(|| position(&self.sha256, &self.group, i + 1));
        Ok(
            json!({"complete":true,"recorded":at,"path":output,"sha256":self.reports[i]["sha256"],
            "next":next,"group_complete":next.is_none()}),
        )
    }
}
