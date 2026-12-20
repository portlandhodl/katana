//! Reads OrcaSlicer's JSON presets and flattens their `inherits` chains.
use serde_json::{Map, Value};
use std::{collections::HashMap, fs, path::Path};

pub type Preset = Map<String, Value>;

#[derive(Default)]
pub struct Profiles {
    pub machine: HashMap<String, Preset>,
    pub process: HashMap<String, Preset>,
    pub filament: HashMap<String, Preset>,
}

fn load_dir(dir: &Path, out: &mut HashMap<String, Preset>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for path in entries.flatten().map(|e| e.path()) {
        if path.is_dir() {
            load_dir(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "json") {
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let preset: Preset = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            if let Some(name) = preset.get("name").and_then(Value::as_str) {
                out.insert(name.to_string(), preset);
            }
        }
    }
    Ok(())
}

/// Child values win over the parent's.
pub fn flatten(all: &HashMap<String, Preset>, name: &str) -> Result<Preset, String> {
    fn go(all: &HashMap<String, Preset>, name: &str, depth: u8) -> Result<Preset, String> {
        if depth > 20 {
            return Err(format!("preset inheritance is too deep at '{name}'"));
        }
        let own = all.get(name).ok_or_else(|| format!("preset '{name}' not found"))?;
        let mut merged = match own.get("inherits").and_then(Value::as_str) {
            Some(parent) if !parent.is_empty() => go(all, parent, depth + 1)?,
            _ => Preset::new(),
        };
        // `instantiation` describes one preset only; it must not leak to children.
        merged.remove("instantiation");
        merged.extend(own.clone());
        merged.remove("inherits");
        Ok(merged)
    }
    go(all, name, 0)
}

impl Profiles {
    pub fn load(root: &Path) -> Result<Self, String> {
        let mut p = Self::default();
        load_dir(&root.join("machine"), &mut p.machine)?;
        load_dir(&root.join("process"), &mut p.process)?;
        load_dir(&root.join("filament"), &mut p.filament)?;
        Ok(p)
    }

    /// Selectable presets that declare themselves compatible with `printer`.
    pub fn compatible(all: &HashMap<String, Preset>, printer: &str) -> Vec<String> {
        let mut names: Vec<String> = all
            .keys()
            .filter(|n| {
                flatten(all, n).is_ok_and(|p| {
                    p.get("instantiation").and_then(Value::as_str) == Some("true")
                        && p.get("compatible_printers")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(printer)))
                })
            })
            .cloned()
            .collect();
        names.sort();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Preset {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn child_overrides_parent_and_base_is_hidden() {
        let all = HashMap::from([
            ("base".into(), obj(json!({"name":"base","a":"1","b":"1","instantiation":"true","compatible_printers":["X"]}))),
            ("kid".into(), obj(json!({"name":"kid","inherits":"base","b":"2"}))),
        ]);
        let kid = flatten(&all, "kid").unwrap();
        assert_eq!((&kid["a"], &kid["b"], &kid["name"]), (&json!("1"), &json!("2"), &json!("kid")));
        assert_eq!(Profiles::compatible(&all, "X"), vec!["base"]);
    }

    #[test]
    fn cycles_and_missing_parents_are_errors() {
        let all = HashMap::from([
            ("a".into(), obj(json!({"inherits":"a"}))),
            ("b".into(), obj(json!({"inherits":"gone"}))),
        ]);
        assert!(flatten(&all, "a").is_err());
        assert!(flatten(&all, "b").is_err());
    }
}
