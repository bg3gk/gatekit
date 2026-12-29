//! Developer-only workbench. Input is trusted local Rust, compiled outside
//! the game. A cell receives a copy of its observations and no host imports.
mod compiler;
mod source;
#[cfg(test)]
mod tests;

use super::tasks::Task;
use compiler::Compiler;
use gatekit_packages::contracts::Requirements;
use gatekit_session::inspector::tasks::Script;
use serde_json::{Value, json};
use source::Scope;
use std::{
    collections::{BTreeMap, VecDeque},
    env,
    path::{Path, PathBuf},
};
use wasmi::Module;

struct Handler {
    expression: String,
    module: Module,
    variables: usize,
}

pub struct Compiled {
    pub wasm: Vec<u8>,
    pub declarations: Requirements,
}

pub struct Session {
    compiler: Compiler,
    scope: Scope,
    state: Value,
    generation: u64,
    subscriptions: BTreeMap<String, Handler>,
    last_delivery: Option<u64>,
    history: VecDeque<Value>,
}

fn event_name(name: &str) -> Result<&str, String> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./".contains(&b))
    {
        return Err(
            "Expected an event name of 1 to 128 ASCII letters, digits, -, _, . or /".into(),
        );
    }
    Ok(name)
}

impl Session {
    pub fn watching(&self) -> bool {
        !self.subscriptions.is_empty()
    }

    /// The owner provides a physical, private scratch directory for this
    /// development session. Only the compiler's own child is removed.
    pub fn new(workspace: &Path) -> Result<Self, String> {
        let library = match env::var_os("GATEKIT_CELL_LIB") {
            Some(path) => PathBuf::from(path),
            None => env::current_exe()
                .map_err(|e| e.to_string())?
                .with_file_name("cells"),
        };
        Self::with_library(workspace, &library)
    }

    pub fn with_library(workspace: &Path, library: &Path) -> Result<Self, String> {
        Ok(Self {
            compiler: Compiler::new(workspace, library)?,
            scope: Scope::default(),
            state: json!({}),
            generation: 0,
            subscriptions: BTreeMap::new(),
            last_delivery: None,
            history: VecDeque::new(),
        })
    }

    /// Only the coordinator can advance this stamp. Copied data and Rust
    /// functions survive. Active handlers belong to the world that installed them.
    pub fn advance(&mut self, generation: u64) -> Result<(), String> {
        if generation < self.generation {
            return Err("Stale world generation".into());
        }
        if generation > self.generation {
            self.generation = generation;
            self.subscriptions.clear();
            self.last_delivery = None;
        }
        Ok(())
    }

    pub fn eval(&mut self, source: &str, obs: &Value) -> Result<Value, String> {
        if source.len() > 16384 || source.trim().is_empty() {
            return Err("Expected nonempty Rust input of at most 16 KiB".into());
        }
        let text = source.trim();
        if text == ":history" {
            return Ok(json!(self.history));
        }
        let result = self.evaluate(text, obs, true);
        self.record(text, result.is_ok());
        result
    }

    fn record(&mut self, text: &str, ok: bool) {
        if self.history.len() == 64 {
            self.history.pop_front();
        }
        self.history
            .push_back(json!({"generation":self.generation, "source":text, "ok":ok}));
    }

    /// Compile an independent future or registration without running any guest code.
    /// Host owns activation. A preview can warm the cache but never registers.
    pub fn compile_task(&mut self, task: &Task<'_>, preview: bool) -> Result<Compiled, String> {
        let result = self.compiler.task(&source::task(task)).and_then(|wasm| {
            let mut declarations = Requirements::default();
            if let Some(script) = &task.script {
                // Static metadata only. Never instantiate a script in Tools.
                declarations =
                    gatekit_packages::private_wasm(&wasm).map_err(|err| err.to_string())?;
                declarations
                    .validate(script.owner())
                    .map_err(|err| err.to_string())?;
                match script {
                    Script::Provider(_) => {
                        if declarations.exports.is_empty() || !declarations.imports.is_empty() {
                            return Err(
                                "Expected a Console provider with exports and no imports".into()
                            );
                        }
                    }
                    Script::Transform(_) => {
                        let [point] = declarations.imports.as_slice() else {
                            return Err("Expected exactly one wasm_transform! callback".into());
                        };
                        if !declarations.exports.is_empty()
                            || gatekit_packages::wasm_transform(
                                point.source.as_deref().unwrap_or_default(),
                            )
                            .map_err(|err| err.to_string())?
                            .is_none()
                        {
                            return Err("Expected only a wasm_transform! callback".into());
                        }
                    }
                }
            }
            Ok(Compiled { wasm, declarations })
        });
        if !preview {
            self.record(task.source, result.is_ok());
        }
        result
    }

    pub fn preview(&mut self, source: &str, obs: &Value) -> Result<Value, String> {
        let text = source.trim();
        if source.len() > 16384
            || text.is_empty()
            || (text.starts_with(':') && !text.starts_with("::"))
        {
            return Err("Preview expects Rust source of at most 16 KiB".into());
        }
        self.evaluate(text, obs, false)
    }

    fn evaluate(&mut self, text: &str, obs: &Value, commit: bool) -> Result<Value, String> {
        match text {
            "obs" => {
                observation(obs)?;
                return Ok(obs.clone());
            }
            "generation" => return Ok(self.generation.into()),
            ":vars" => {
                return Ok(self
                    .state
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v["value"].clone()))
                    .collect());
            }
            ":handlers" => return Ok(json!(self.subscriptions.keys().collect::<Vec<_>>())),
            ":stats" => {
                return Ok(json!({
                    "generation":self.generation, "variables":self.scope.variables.len(),
                    "functions":self.scope.functions.len(), "handlers":self.subscriptions.len(),
                    "compilations":self.compiler.compilations, "cache_hits":self.compiler.hits,
                    "compile_us":self.compiler.compile_us
                }));
            }
            ":reset" => {
                self.state = json!({});
                self.scope = Scope::default();
                self.subscriptions.clear();
                return Ok(Value::Null);
            }
            _ => {}
        }
        if let Some(saved) = self.state.get(text) {
            return Ok(saved["value"].clone());
        }
        if let Some(name) = text.strip_prefix(":off ") {
            return Ok(self
                .subscriptions
                .remove(event_name(name.trim())?)
                .is_some()
                .into());
        }
        if let Some(handler) = text.strip_prefix(":on ") {
            let (name, expression) = handler
                .trim_start()
                .split_once(char::is_whitespace)
                .ok_or("Expected :on NAME EXPRESSION")?;
            let name = event_name(name)?;
            if self.subscriptions.len() >= 16 && !self.subscriptions.contains_key(name) {
                return Err("The session already has 16 active handlers".into());
            }
            let candidate = self.handler(&self.scope.clone(), expression.trim())?;
            self.subscriptions.insert(name.to_owned(), candidate);
            return Ok(json!({"subscribed":name}));
        }
        if text.starts_with(':') && !text.starts_with("::") {
            return Err("Expected :on, :off, :vars, :handlers, :history, :stats or :reset".into());
        }
        observation(obs)?;
        let mut next = self.scope.clone();
        let source = next.generate(text, false)?;
        let module = self.compiler.compile(&source)?;
        let mut replacements = BTreeMap::new();
        if next.functions != self.scope.functions {
            // Compile all dependent handlers before publishing any function.
            let expressions: Vec<_> = self
                .subscriptions
                .iter()
                .map(|(name, h)| (name.clone(), h.expression.clone()))
                .collect();
            for (name, expression) in expressions {
                let handler = self
                    .handler(&next, &expression)
                    .map_err(|e| format!("Cannot update handler {name}: {e}"))?;
                replacements.insert(name, handler);
            }
        }
        let answer = self.execute(&module, &next.variables, 0, obs, commit)?;
        if commit {
            self.scope = next;
            self.subscriptions.extend(replacements);
        }
        Ok(answer)
    }

    fn handler(&mut self, scope: &Scope, expression: &str) -> Result<Handler, String> {
        let source = scope.clone().generate(expression, true)?;
        Ok(Handler {
            expression: expression.to_owned(),
            module: self.compiler.compile(&source)?,
            variables: scope.variables.len(),
        })
    }

    /// The inspector uses one sequence across event names. A trapping handler retires
    /// without publishing its changes. Duplicate or stale events cannot run.
    pub fn event(
        &mut self,
        name: &str,
        generation: u64,
        sequence: u64,
        obs: &Value,
    ) -> Result<Option<Value>, String> {
        if generation != self.generation {
            return Err("Stale event generation".into());
        }
        let Some(handler) = self.subscriptions.get(event_name(name)?) else {
            return Ok(None);
        };
        if self
            .last_delivery
            .is_some_and(|previous| previous >= sequence)
        {
            return Err("Repeated or stale event sequence".into());
        }
        observation(obs)?;
        self.last_delivery = Some(sequence);
        let count = handler.variables;
        let module = handler.module.clone();
        let variables = self.scope.variables[..count].to_vec();
        let result = self.execute(&module, &variables, sequence, obs, true);
        if result.is_err() {
            self.subscriptions.remove(name);
        }
        result.map(Some)
    }

    fn execute(
        &mut self,
        module: &Module,
        variables: &[(String, String)],
        sequence: u64,
        obs: &Value,
        commit: bool,
    ) -> Result<Value, String> {
        let mut response = compiler::call(
            module,
            &json!({
                "generation":self.generation, "sequence":sequence, "obs":obs, "state":self.state,
            }),
        )?;
        let patch = response["state"].as_object().ok_or("Missing cell state")?;
        if response.get("answer").is_none()
            || patch.len() != variables.len()
            || !variables.iter().all(|(key, _)| {
                patch.get(key).is_some_and(|entry| {
                    entry["type"].is_string()
                        && entry.get("value").is_some()
                        && self
                            .state
                            .get(key)
                            .is_none_or(|old| old["type"] == entry["type"])
                })
            })
        {
            return Err("Invalid cell result or changed variable schema".into());
        }
        let mut staged = self.state.clone();
        staged.as_object_mut().unwrap().extend(patch.clone());
        if staged.to_string().len() > (512 << 10) {
            return Err("Cell state exceeds 512 KiB".into());
        }
        if commit {
            self.state = staged;
        }
        Ok(response["answer"].take())
    }
}

fn observation(value: &Value) -> Result<(), String> {
    if value.to_string().len() > 256 << 10 {
        return Err("Observation exceeds 256 KiB".into());
    }
    Ok(())
}
