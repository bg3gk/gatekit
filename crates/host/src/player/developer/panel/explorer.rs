//! Navigate a copied result without requesting another live operation.
use serde_json::Value;

#[derive(Default)]
pub(super) struct Explorer {
    value: Value,
    parents: Vec<usize>,
    cursor: usize,
    pub active: bool,
}

fn item(value: &Value, index: usize) -> Option<(String, &Value)> {
    match value {
        Value::Array(items) => items.get(index).map(|v| (format!("[{index}]"), v)),
        Value::Object(map) => map.iter().nth(index).map(|(k, v)| (k.clone(), v)),
        _ => None,
    }
}

fn len(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.len(),
        Value::Object(map) => map.len(),
        _ => 0,
    }
}

fn summary(value: &Value) -> String {
    match value {
        Value::Array(items) => format!("Array [{}]", items.len()),
        Value::Object(map) => format!("Object {{{}}}", map.len()),
        _ => value.to_string(),
    }
}

impl Explorer {
    pub fn snapshot(&self) -> Value {
        serde_json::json!({
            "active": self.active, "path": self.parents, "cursor": self.cursor,
            "count": len(self.level()), "heading":null, "selected":null, "truncated":false,
        })
    }

    pub fn set(&mut self, value: Value) {
        *self = Self {
            value,
            ..Self::default()
        };
    }
    pub fn toggle(&mut self) {
        self.active = !self.active && len(&self.value) > 0;
    }
    fn level(&self) -> &Value {
        self.parents
            .iter()
            .fold(&self.value, |value, &index| item(value, index).unwrap().1)
    }
    pub fn heading(&self) -> String {
        let mut node = &self.value;
        let mut label = String::from("Result");
        for &index in &self.parents {
            let (name, next) = item(node, index).unwrap();
            label.push_str(" / ");
            label.push_str(&name);
            node = next;
        }
        format!("{label}    {} / {}", self.cursor + 1, len(node))
    }
    pub fn entries(&self, count: usize) -> Vec<(usize, String, bool)> {
        let node = self.level();
        let first = (self.cursor + 1).saturating_sub(count);
        (first..first + count)
            .map_while(|i| {
                let (name, value) = item(node, i)?;
                let branch = if len(value) > 0 { "›" } else { " " };
                Some((
                    i,
                    format!("{branch} {name}   {}", summary(value)),
                    i == self.cursor,
                ))
            })
            .collect()
    }
    pub fn selected(&self) -> Option<String> {
        if !self.active {
            return None;
        }
        item(self.level(), self.cursor).map(|(_, v)| match v {
            Value::String(text) => text.clone(),
            _ => v.to_string(),
        })
    }
    pub fn move_by(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(len(self.level()).saturating_sub(1));
    }
    pub fn enter(&mut self, target: Option<usize>) {
        let index = target.unwrap_or(self.cursor);
        let Some((_, value)) = item(self.level(), index) else {
            return;
        };
        let branch = len(value) > 0;
        self.cursor = index;
        if branch {
            self.parents.push(index);
            self.cursor = 0;
        }
    }
    pub fn back(&mut self) {
        if let Some(previous) = self.parents.pop() {
            self.cursor = previous;
        } else {
            self.active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_rows_preserve_exact_integer_values_and_parent_selection() {
        let mut explorer = Explorer::default();
        explorer.set(serde_json::json!([false,{"id":u64::MAX},null]));
        explorer.toggle();
        explorer.move_by(1);
        explorer.enter(None);
        assert!(explorer.heading().contains("[1]"));
        assert_eq!(explorer.selected().unwrap(), u64::MAX.to_string());
        explorer.back();
        assert!(explorer.entries(3)[1].2);
        explorer.set(Value::Null);
        assert!(!explorer.active);
        assert!(explorer.selected().is_none());
    }
}
