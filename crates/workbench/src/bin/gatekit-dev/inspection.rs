//! Offline inspection of the PE selected by the Developer connection.
use super::{Coordinator, Input, Result, Scope, Session, Value, json, reply, tools::Catalog};
use gatekit_session::{hold_route, packages::directory, pin};
use gatekit_tadpole::{decompiler, inspect};
use std::{
    fs::File,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::SyncSender,
    thread::{self, JoinHandle},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

pub(super) const USAGE: &str = "inspect RVA [report|code|asm|fields|rust] [xrefs]";

pub(super) struct Request {
    rva: u32,
    view: String,
    xrefs: bool,
}

impl Request {
    pub fn parse(line: &str) -> Result<Option<Self>> {
        let mut words = line.split_whitespace();
        if words.next() != Some("inspect") {
            return Ok(None);
        }
        let number = words.next().ok_or(USAGE)?;
        let rva = match number.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        }?;
        let view = words.next().unwrap_or("report");
        let (view, xrefs) = match (view, words.next(), words.next()) {
            ("xrefs", None, None) | ("report", Some("xrefs"), None) => ("report", true),
            (view, None, None) if view != "json" => (view, false),
            _ => return Err(USAGE.into()),
        };
        if rva == 0 || inspect::supports_code(view).is_err() {
            return Err(USAGE.into());
        }
        Ok(Some(Self {
            rva,
            view: view.into(),
            xrefs,
        }))
    }

    fn analyze(&self, exe: &Path, scope: &Scope, root: &Path, catalog: &Catalog) -> Result<String> {
        let _bin = hold_route(exe.parent().ok_or("Missing image directory")?)?;
        let _image = pin(exe, false)?;
        if gatekit_session::digest(exe)? != scope.identity.image {
            return Err("The file no longer matches the selected renderer image".into());
        }
        let code = inspect::supports_code(&self.view)?;
        let project = (code && decompiler::packaged_ready())
            .then(|| Project::open(root, scope))
            .transpose()?;
        let mut session = if project.is_some() {
            catalog
                .open()?
                .map(Session::with_candlekeep)
                .unwrap_or_default()
        } else {
            Session::default()
        };
        // Keep the structured result in Tools until identity, annotation
        // provenance and diagnostic visibility have all been checked.
        let data = session.execute(json!({
            "op":"inspect_file","path":exe,"rva":self.rva,"xrefs":self.xrefs,
            "code":project.is_some(),"project_dir":project.as_ref().map(|p| &p.root)
        }))?;
        self.render(scope, data, project.is_some())
    }

    fn render(&self, scope: &Scope, mut data: Value, attempted: bool) -> Result<String> {
        let sha = &scope.identity.image;
        if data["source"] != "disk" || data["sha256"] != *sha || data["rva"] != self.rva {
            return Err("Inspection identified a different file or function".into());
        }
        let annotations = &data["candlekeep"];
        if !annotations.is_null()
            && (annotations["image_sha256"] != *sha
                || annotations["entry_rva"] != self.rva
                || !annotations["catalog_revision"].is_i64())
        {
            return Err("Candlekeep annotation identity mismatch".into());
        }
        let status = if !inspect::supports_code(&self.view)? {
            "skipped"
        } else if !attempted {
            "unavailable"
        } else if data["code"].is_string() {
            "complete"
        } else {
            "failed"
        };
        let gap = status == "complete"
            && !annotations["symbols"]
                .as_array()
                .is_some_and(|symbols| symbols.iter().any(|s| s["entry"] == true));
        let warnings = data["warnings"]
            .as_array_mut()
            .ok_or("Missing inspection diagnostics")?;
        for warning in &mut *warnings {
            let text = warning.as_str().unwrap_or_default();
            if text.starts_with("Decompilation unavailable.") {
                *warning = "Decompilation unavailable. Check the Tadpole worker in Tools.".into();
            } else if text.starts_with("Candlekeep annotation incomplete.") {
                *warning =
                    "Candlekeep annotation incomplete. Review exact locations in Tools.".into();
            } else if text.contains(['/', '\\', '\r', '\n']) {
                *warning = "Additional diagnostics available in Tools.".into();
            }
        }
        if status == "unavailable" {
            warnings.push(
                "Decompilation unavailable. Check the packaged Tadpole worker, JDK and Ghidra."
                    .into(),
            );
        }
        if gap || matches!(status, "unavailable" | "failed") {
            warnings
                .push(format!("No entry annotation. Check tools lookup {:#x}.", self.rva).into());
        }
        let listing = inspect::render(&data, &self.view)?;
        Ok(format!(
            "Offline PE   {}   Ghidra {status}\n{listing}",
            self.view
        ))
    }
}

/// Keep a private project locked across disconnect and reconnection until
/// the external worker closes it. Every new inspection rechecks the route.
struct Project {
    root: PathBuf,
    _route: Vec<File>,
    _lease: File,
}

impl Project {
    fn open(profile: &Path, scope: &Scope) -> Result<Self> {
        let profile = gatekit_session::drive_path(profile)?;
        let mut route = hold_route(&profile)?;
        if gatekit_session::inspector_profile_id(&profile)? != scope.identity.profile {
            return Err("The inspection profile changed".into());
        }
        let root = directory(&directory(&profile, "Developer")?, "Ghidra")?;
        let project = directory(&root, &scope.identity.image)?;
        route.extend(hold_route(&project)?);
        let lock = project.join("inspection.lock");
        let lease = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&lock)?;
        gatekit_session::validate_private_handle(&lease, &lock)?;
        gatekit_session::validate_tree(&project, true)?;
        Ok(Self {
            root,
            _route: route,
            _lease: lease,
        })
    }
}

pub(super) struct Queue {
    root: PathBuf,
    catalog: Catalog,
    notify: SyncSender<Input>,
    active: Option<Pending>,
}

struct Pending {
    scope: Scope,
    ticket: Option<Value>,
    worker: JoinHandle<()>,
}

impl Queue {
    pub fn new(root: PathBuf, catalog: Catalog, notify: SyncSender<Input>) -> Self {
        Self {
            root,
            catalog,
            notify,
            active: None,
        }
    }

    pub fn external_pending(&self) -> bool {
        self.active.as_ref().is_some_and(|job| job.ticket.is_none())
    }

    pub fn start(
        &mut self,
        query: Request,
        scope: Scope,
        exe: &Path,
        ticket: Option<Value>,
    ) -> Result<Value> {
        if self.active.is_some() {
            return Err("A file inspection is already active".into());
        }
        let started = json!({"started":true,"query":"inspect","rva":query.rva});
        let (exe, target, root, catalog, notify) = (
            exe.to_owned(),
            scope.clone(),
            self.root.clone(),
            self.catalog.clone(),
            self.notify.clone(),
        );
        let worker = thread::Builder::new()
            .name("Tadpole file inspection".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(|| query.analyze(&exe, &target, &root, &catalog))
                        .unwrap_or_else(|_| Err("File inspection worker failed".into()));
                let _ = notify.send(Input::Inspection(result));
            })?;
        self.active = Some(Pending {
            scope,
            ticket,
            worker,
        });
        Ok(started)
    }

    fn finish(&mut self) -> Result<(Scope, Option<Value>)> {
        let job = self.active.take().ok_or("No active file inspection")?;
        job.worker
            .join()
            .map_err(|_| "File inspection thread failed")?;
        Ok((job.scope, job.ticket))
    }

    // The event receiver and Developer lease must be released before
    // joining a worker whose result the caller no longer wants.
    pub fn close(mut self) -> Result<()> {
        if self.active.is_some() {
            self.finish()?;
        }
        Ok(())
    }
}

impl Coordinator {
    pub(super) fn inspection_ready(&mut self, result: Result<String>) -> Result<()> {
        let (scope, ticket) = self.inspections.finish()?;
        let outcome = (|| -> Result<Value> {
            scope.verify(&Scope::read(&mut self.client, None)?)?;
            self.queries.publish(&scope, result?)
        })();
        if let Some(ticket) = ticket {
            self.answer(
                &ticket,
                outcome.map(|value| json!({"value":value})).map_err(|e| {
                    if e.to_string().contains(['/', '\\']) {
                        "Inspection failed. Check file and catalog access in Tools.".into()
                    } else {
                        e
                    }
                }),
            )
        } else {
            reply(outcome.map(|value| json!({"event":"inspect","value":value})))
        }
    }
}

impl Scope {
    fn verify(&self, current: &Self) -> Result<()> {
        if self != current {
            return Err("Session or world changed during file inspection".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_scope;
    use std::{env, fs, sync::mpsc, time::Duration};

    #[test]
    fn console_selects_only_an_rva_and_a_supported_text_view() -> Result<()> {
        assert!(Request::parse("tadpole inspect_file")?.is_none());
        let report = Request::parse("inspect 0x1c xrefs")?.unwrap();
        assert_eq!(
            (report.rva, report.view.as_str(), report.xrefs),
            (28, "report", true)
        );
        for view in ["report", "code", "asm", "rust", "fields"] {
            let query = Request::parse(&format!("inspect 28 {view}"))?.unwrap();
            assert_eq!(query.rva, 28);
            assert_eq!(query.view, view);
            assert!(!query.xrefs);
        }
        for invalid in [
            "",
            "0",
            "-1",
            "0x100000000",
            "0x",
            "1 json",
            "1 asm xrefs",
            "1 report xrefs fresh",
            "1 pid",
            "1 report path",
            "1 code --java",
            "1 write",
            "1 attach",
        ] {
            assert!(
                Request::parse(&format!("inspect {invalid}")).is_err(),
                "{invalid}"
            );
        }
        Ok(())
    }

    #[test]
    fn annotation_and_pseudocode_identify_the_same_disk_function() -> Result<()> {
        let scope = test_scope();
        let query = Request::parse("inspect 17 code")?.unwrap();
        let notes = "/* function note */\n";
        let input = json!({
            "source":"disk","sha256":scope.identity.image,"rva":17,"size":16,
            "warnings":[r"Candlekeep annotation incomplete. C:\private\notes"],
            "candlekeep":{"catalog_revision":17,"image_sha256":scope.identity.image,"entry_rva":17,
                "symbols":[{"entry":true}],"header_bytes":notes.len()},
            "code":format!("{notes}void ck_Example(void) {{}}")
        });
        let output = query.render(&scope, input.clone(), true)?;
        assert!(output.contains("Candlekeep catalog revision 17"));
        assert!(output.contains("ck_Example"));
        assert!(output.contains(notes.trim()));
        assert!(output.contains("annotation incomplete"));
        assert!(!output.contains("private"));
        for key in ["image_sha256", "entry_rva", "catalog_revision"] {
            let mut invalid = input.clone();
            invalid["candlekeep"][key] = Value::Null;
            assert!(query.render(&scope, invalid, true).is_err());
        }
        let mut absent = input;
        absent["candlekeep"] = Value::Null;
        assert!(
            query
                .render(&scope, absent.clone(), true)?
                .contains("tools lookup 0x11")
        );
        absent["code"] = Value::Null;
        absent["warnings"] = json!([r"Decompilation unavailable. C:\private\log"]);
        let error = query
            .render(&scope, absent.clone(), false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unavailable") && !error.contains("private"));
        let report = Request::parse("inspect 17")?
            .unwrap()
            .render(&scope, absent, false)?;
        assert!(report.contains("Ghidra unavailable") && report.contains("Instructions by RVA"));
        Ok(())
    }

    #[test]
    fn file_worker_uses_the_pinned_image_and_expires_when_the_session_changes() -> Result<()> {
        let exe = env::current_exe()?;
        let mut pe = gatekit_tadpole::file::PeFile::open(&exe)?;
        let list = pe.functions(0, pe.info.image_size.into(), 20, false)?;
        let f = list
            .functions
            .iter()
            .find(|f| f.end_rva - f.begin_rva > 1)
            .unwrap();
        let request = || {
            Request::parse(&format!("inspect {} asm", f.begin_rva))
                .unwrap()
                .unwrap()
        };
        let mut scope = test_scope();
        let root = exe.with_file_name("unused-project");
        assert!(
            request()
                .analyze(&exe, &scope, &root, &Catalog::Missing)
                .is_err()
        );
        scope.identity.image = gatekit_session::digest(&exe)?;
        let (tx, rx) = mpsc::sync_channel(1);
        let mut queue = Queue::new(root, Catalog::Missing, tx);
        assert_eq!(
            queue.start(request(), scope.clone(), &exe, None)?["started"],
            true
        );
        assert!(queue.external_pending());
        assert!(queue.start(request(), scope.clone(), &exe, None).is_err());
        let Input::Inspection(result) = rx.recv_timeout(Duration::from_secs(30))? else {
            panic!("Expected a completed inspection")
        };
        let (original, ticket) = queue.finish()?;
        assert!(ticket.is_none() && !queue.external_pending());
        let text = result?;
        assert!(text.contains("Ghidra skipped") && text.contains("Instructions by RVA"));
        assert!(text.contains(&scope.identity.image));
        original.verify(&scope)?;
        let mut changed = scope.clone();
        changed.identity.created -= 1;
        assert!(original.verify(&changed).is_err());
        assert!(
            original
                .verify(&Scope {
                    epoch: 5,
                    ..scope.clone()
                })
                .is_err()
        );
        assert!(
            original
                .verify(&Scope {
                    world: 0,
                    ..scope.clone()
                })
                .is_err()
        );
        // A disconnected receiver must never strand a worker in send().
        queue.start(request(), scope, &exe, Some(json!({"ticket":1})))?;
        assert!(!queue.external_pending());
        drop(rx);
        queue.close()
    }

    #[test]
    fn project_is_private_to_one_profile_image_and_worker() -> Result<()> {
        let root = env::current_exe()?.with_file_name(gatekit_session::publication::unique()?);
        fs::create_dir(&root)?;
        fs::write(root.join("workspace.id"), "ab-12")?;
        let mut scope = test_scope();
        assert!(Project::open(&root, &scope).is_err());
        assert!(!root.join("Developer").try_exists()?);
        scope.identity.profile = "ab-12".into();
        let first = Project::open(&root, &scope)?;
        assert!(Project::open(&root, &scope).is_err());
        drop(first);
        drop(Project::open(&root, &scope)?);
        gatekit_session::validate_tree(&root, true)?;
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
