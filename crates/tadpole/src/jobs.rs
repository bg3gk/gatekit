//! Managed cancellable debugger jobs. Drop joins the owning debugger thread before releasing it.
use crate::{
    Result,
    debugger::{CapturePlan, capture_plan},
    error,
    memory::Process,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};
pub struct Job {
    pub pid: u32,
    pub creation_filetime: u64,
    ready: Arc<AtomicBool>,
    hits: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<std::result::Result<Value, String>>>>,
    worker: Option<JoinHandle<()>>,
    started: Instant,
}
#[derive(serde::Serialize)]
struct Artifact<'a> {
    version: u32,
    pid: u32,
    creation_filetime: u64,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    request: &'a Value,
}
fn capture_failed(value: &Value) -> bool {
    value["stop_error"].is_string()
        || value["detached"] == false
        || value["registers_restored"] == false
        || value["cleanup_errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
}
impl Job {
    pub fn start(
        process: Process,
        plan: CapturePlan,
        ready_path: Option<PathBuf>,
        output: Option<PathBuf>,
    ) -> Result<Self> {
        let request = serde_json::to_value(&plan)?;
        let mut artifact = output
            .as_ref()
            .map(|path| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
            })
            .transpose()?;
        let pid = process.pid;
        let creation_filetime = process.creation_filetime;
        let ready = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicU64::new(0));
        let worker_hits = hits.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let worker_ready = ready.clone();
        let worker_cancel = cancel.clone();
        let worker_result = result.clone();
        let started = Instant::now();
        let worker = std::thread::Builder::new()
            .name("tadpole-debug-job".into())
            .spawn(move || {
                let capture = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Value> {
                    let response = capture_plan(process.pid, plan, || {
                        if let Some(path) = ready_path {
                            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
                            serde_json::to_writer(&mut file, &json!({"ready":true,"pid":pid,"creation_filetime":creation_filetime}))?;
                            file.sync_all()?;
                        }
                        worker_ready.store(true, Ordering::Release);
                        Ok(())
                    }, Some(&worker_cancel), Some(&worker_hits))?;
                    Ok(serde_json::to_value(response)?)
                }));
                let mut response = match capture {
                    Ok(Ok(value)) => Ok(value),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("debugger worker panicked; cleanup guard executed during unwind".into()),
                };
                if let Some(file) = artifact.as_mut() {
                    let evidence = Artifact { version:1,pid,creation_filetime,ok:response.is_ok(),result:response.as_ref().ok(),error:response.as_ref().err().map(String::as_str),request:&request };
                    let persisted=serde_json::to_writer(&mut *file,&evidence).map_err(|e|e.to_string()).and_then(|_|file.sync_all().map_err(|e|e.to_string()));
                    if let Err(e) = persisted {
                        match &mut response {
                            Ok(value) => value["artifact_error"] = json!(e),
                            Err(error) => error.push_str(&format!("; artifact: {e}")),
                        }
                    }
                }
                *worker_result.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(response);
                drop(process);
            })?;
        Ok(Self {
            pid,
            creation_filetime,
            ready,
            hits,
            cancel,
            result,
            worker: Some(worker),
            started,
        })
    }
    pub fn done(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub fn status(&self) -> Value {
        let result = self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        json!({"pid":self.pid,"creation_filetime":self.creation_filetime,"ready":self.ready.load(Ordering::Acquire),"hits":self.hits.load(Ordering::Acquire),"done":self.done(),"result_available":result.is_some(),"failed":result.as_ref().is_some_and(|r|r.is_err()||r.as_ref().is_ok_and(capture_failed)),"cancel_requested":self.cancel.load(Ordering::Acquire),"elapsed_ms":self.started.elapsed().as_millis()})
    }
    pub fn result(&self) -> Result<Value> {
        let result = self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match result.as_ref() {
            None => Err(error("job is still running; poll job_status")),
            Some(Ok(value)) => Ok(value.clone()),
            Some(Err(e)) => Err(error(e.clone())),
        }
    }
    pub fn cancel(&mut self, wait: bool) {
        self.cancel.store(true, Ordering::Release);
        if wait && let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel(true);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_hit_with_unqualified_cleanup_is_a_failed_job() {
        let failed_status = |value| {
            let job = Job {
                pid: 0,
                creation_filetime: 0,
                ready: Arc::new(AtomicBool::new(true)),
                hits: Arc::new(AtomicU64::new(1)),
                cancel: Arc::new(AtomicBool::new(false)),
                result: Arc::new(Mutex::new(Some(Ok(value)))),
                worker: None,
                started: Instant::now(),
            };
            let status = job.status();
            assert_eq!(status["done"], true);
            assert_eq!(status["result_available"], true);
            status["failed"].as_bool().unwrap()
        };
        let clean = json!({"stop_error":null,"stop_reason":"hit_limit","detached":true,"registers_restored":true,"cleanup_errors":[]});
        assert!(!failed_status(clean.clone()));
        for field in ["detached", "registers_restored"] {
            let mut failed = clean.clone();
            failed[field] = json!(false);
            assert!(failed_status(failed));
        }
        let mut failed = clean.clone();
        failed["cleanup_errors"] = json!(["suspend cleanup thread: access denied"]);
        assert!(failed_status(failed));
        failed = clean;
        failed["stop_error"] = json!("coverage lost");
        assert!(failed_status(failed));
    }
}
