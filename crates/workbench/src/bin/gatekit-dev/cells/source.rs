use quote::ToTokens;
use std::collections::BTreeMap;
use syn::{ItemFn, Pat, Stmt};

pub(super) fn task(task: &super::Task<'_>) -> String {
    let body = task.body;
    // Keep leading blank lines too. Registration code is a complete crate and
    // uses exactly the SDK shipped with the pinned cell dependencies.
    let padding = "\n".repeat(
        task.source
            .lines()
            .take_while(|line| line.trim().is_empty())
            .count(),
    );
    if task.script.is_some() {
        return format!("{padding}extern crate gatekit_sdk;\n{body}");
    }
    // Occupy exactly the editor's :task or :replace line. Keep all body
    // lines and columns intact for rustc diagnostics, including comments.
    format!(
        r#"{padding}#[allow(unused_imports)] use gatekit_cell::{{Value, json, task::*}}; async fn run(start: Value) -> Result<(), String> {{ let game = gatekit_cell::task::game(); let () = {{
{body}
}};
Ok(())
}}
#[unsafe(no_mangle)]
pub extern "C" fn gatekit_task(len: i32) -> i32 {{ gatekit_cell::task::poll(len, run) }}
"#
    )
}

#[derive(Clone, Default)]
pub(super) struct Scope {
    pub(super) functions: BTreeMap<String, String>,
    // Restoration follows declaration order because types may depend on earlier bindings.
    pub(super) variables: Vec<(String, String)>,
}

fn check_name(name: &str) -> Result<(), String> {
    if matches!(name, "obs" | "generation" | "sequence")
        || name.starts_with("__")
        || name.starts_with("r#")
    {
        return Err(format!("Reserved binding {name}"));
    }
    Ok(())
}

impl Scope {
    fn binding(&mut self, line: &str) -> Result<String, String> {
        let line = format!("{};", line.trim_end_matches(';'));
        let Stmt::Local(binding) =
            syn::parse_str(&line).map_err(|e| format!("Invalid binding: {e}"))?
        else {
            return Err("Expected one local declaration".into());
        };
        let (pat, ty) = match binding.pat {
            Pat::Type(typed) => (*typed.pat, Some(typed.ty.to_token_stream())),
            pat => (pat, None),
        };
        let Pat::Ident(id) = pat else {
            return Err("Persist a single owned value with let name = expression".into());
        };
        let init = binding.init.ok_or("Expected an initializer")?;
        if id.by_ref.is_some() || id.subpat.is_some() || init.diverge.is_some() {
            return Err("Persistent bindings require one owned value".into());
        }
        let name = id.ident.to_string();
        check_name(&name)?;
        if self.variables.len() >= 64 {
            return Err("The session already has 64 variables".into());
        }
        if self.variables.iter().any(|(n, _)| n == &name) || self.functions.contains_key(&name) {
            return Err(format!("Duplicate binding {name}"));
        }
        let modifier = if id.mutability.is_some() { "mut " } else { "" };
        // The closure participates only in type inference. The guest takes
        // the actual value from the previous committed snapshot.
        let witness = match ty {
            Some(ty) => format!("|| -> {ty} {{ unreachable!() }}"),
            // Owning the first observation must not move a future observation
            // into the discarded closure.
            None => format!(
                "|| {{ let obs = gatekit_cell::Value::Null; ({}) }}",
                init.expr.to_token_stream()
            ),
        };
        let restore = format!(
            "let {modifier}{name} = gatekit_cell::restore(__state[{name:?}].take(), {witness});\n"
        );
        self.variables.push((name, restore));
        Ok(line)
    }

    /// Stage changes on a private copy. The caller publishes the copy only
    /// after compilation, a successful call and a checked state transfer.
    pub(super) fn generate(&mut self, line: &str, handler: bool) -> Result<String, String> {
        let existing = self.variables.len();
        let expression = line.trim_end_matches(';').trim_end();
        // A script is a single Rust block. Its locals stay private and
        // repeated runs can reuse the same declaration names.
        let body = if !handler
            && syn::parse_str::<syn::Block>(&format!("{{\n{line}\n}}"))
                .is_ok_and(|block| block.stmts.len() > 1)
        {
            format!("let __answer = {{\n{line}\n}};")
        } else if let Ok(function) = syn::parse_str::<ItemFn>(expression) {
            if handler {
                return Err("An event handler requires an expression".into());
            }
            let name = function.sig.ident.to_string();
            check_name(&name)?;
            if self.variables.iter().any(|(n, _)| n == &name) {
                return Err(format!("Duplicate binding {name}"));
            }
            if self.functions.len() >= 64 && !self.functions.contains_key(&name) {
                return Err("The session already has 64 functions".into());
            }
            self.functions.insert(name, expression.to_owned());
            "let __answer = ();".to_owned()
        } else if expression
            .strip_prefix("let")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        {
            if handler {
                return Err("An event handler requires an expression".into());
            }
            format!("{}\nlet __answer = ();", self.binding(line)?)
        } else {
            syn::parse_str::<syn::Expr>(expression)
                .map_err(|e| format!("Invalid Rust expression: {e}"))?;
            format!("let __answer = (\n{expression}\n);")
        };
        let mut source = String::from(
            r#"use gatekit_cell::{Value, json};
#[unsafe(no_mangle)]
pub extern "C" fn buffer() -> *mut u8 { gatekit_cell::buffer() }
#[unsafe(no_mangle)]
pub extern "C" fn run(len: usize) -> usize {
    gatekit_cell::execute(len, |mut __packet| {
        let obs = __packet["obs"].take();
        let generation = __packet["generation"].as_u64().unwrap();
        let sequence = __packet["sequence"].as_u64().unwrap();
        let mut __state = __packet["state"].take();
"#,
        );
        for item in self.functions.values() {
            source.push_str(item);
            source.push('\n');
        }
        for (_, restore) in &self.variables[..existing] {
            source.push_str(restore);
        }
        source.push_str(&body);
        source.push_str("\nlet mut __saved = json!({});\n");
        // Keep macro depth independent of the number of stored variables.
        for (name, _) in &self.variables {
            source.push_str(&format!(
                "gatekit_cell::save(&mut __saved, {name:?}, &{name});\n"
            ));
        }
        source.push_str("json!({\"answer\": __answer, \"state\": __saved})\n})\n}\n");
        if source.len() > 1 << 20 {
            return Err("Generated cell exceeds 1 MiB".into());
        }
        Ok(source)
    }
}
