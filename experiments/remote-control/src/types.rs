//! Turn live catalogs into TypeScript declarations for one program.
use crate::{Action, Code};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt::Write,
};

/// JSON.parse returns `any` in the standard library, which would switch checking off.
const PRELUDE: &str = "interface JSON { parse(text: string): unknown }
declare const console: { log(...values: unknown[]): void };
";

/// Everything one program can reach: nested names with a typed action at each leaf.
pub enum Tree<T> {
    Branch(BTreeMap<String, Tree<T>>),
    Leaf(T),
}

impl<T> Default for Tree<T> {
    fn default() -> Self {
        Self::Branch(BTreeMap::new())
    }
}

impl<T> Tree<T> {
    /// Fails if an action and a group would share a name.
    pub fn insert(&mut self, path: &[&str], leaf: T) -> Result<()> {
        let Self::Branch(children) = self else {
            bail!("'{}' is below another action", path.join("."));
        };
        match path {
            [] | [""] => bail!("An action needs a name"),
            [name] => match children.entry(name.to_string()) {
                Entry::Vacant(entry) => _ = entry.insert(Self::Leaf(leaf)),
                Entry::Occupied(_) => bail!("'{name}' is already taken"),
            },
            [name, rest @ ..] => children
                .entry(name.to_string())
                .or_default()
                .insert(rest, leaf)?,
        }
        Ok(())
    }
}

pub fn declarations<T>(api: &Tree<T>, action: impl Fn(&T) -> &Action) -> Result<String> {
    let codes: Vec<String> = Code::ALL
        .iter()
        .map(|code| json!(code).to_string())
        .collect();
    let mut out = String::from(PRELUDE);
    writeln!(
        out,
        "interface Error {{ readonly code?: {} }}",
        codes.join(" | ")
    )?;
    let Tree::Branch(globals) = api else {
        bail!("Expected named targets")
    };
    for (name, tree) in globals {
        write!(out, "declare const {name}: ")?;
        declare(tree, &action, 0, &mut out)?;
        writeln!(out, ";")?;
    }
    Ok(out)
}

fn declare<T>(
    tree: &Tree<T>,
    action: &impl Fn(&T) -> &Action,
    depth: usize,
    out: &mut String,
) -> Result<()> {
    match tree {
        Tree::Leaf(leaf) => write!(out, "{}", signature(action(leaf))?)?,
        Tree::Branch(children) => {
            writeln!(out, "{{")?;
            let indent = "  ".repeat(depth + 1);
            for (name, child) in children {
                if let Tree::Leaf(leaf) = child {
                    // A description is outside text. It must not end the comment.
                    let text = action(leaf).description.replace("*/", "* /");
                    writeln!(out, "{indent}/** {} */", text.replace(['\r', '\n'], " "))?;
                }
                write!(out, "{indent}readonly {}: ", key(name))?;
                declare(child, action, depth + 1, out)?;
                writeln!(out, ";")?;
            }
            write!(out, "{}}}", "  ".repeat(depth))?;
        }
    }
    Ok(())
}

pub fn signature(action: &Action) -> Result<String> {
    let args = match action.args["properties"].as_object() {
        Some(fields) if !fields.is_empty() => {
            let optional = action.args["required"].as_array().is_none_or(Vec::is_empty);
            let mark = if optional { "?" } else { "" };
            format!("args{mark}: {}", root(&action.args)?)
        }
        _ => String::new(),
    };
    Ok(format!("({args}) => Promise<{}>", root(&action.result)?))
}

fn root(schema: &Value) -> Result<String> {
    let mut path = Vec::new();
    ts(schema, schema, &mut path).with_context(|| format!("Cannot type {schema}"))
}

/// An unknown schema is an error. Guessing `any` would hide a missing check.
fn ts<'a>(schema: &'a Value, root: &'a Value, path: &mut Vec<&'a str>) -> Result<String> {
    if schema == &Value::Bool(true) {
        return Ok("unknown".into());
    }
    let object = schema.as_object().context("Expected a schema object")?;
    if let Some(reference) = object.get("$ref") {
        let reference = reference.as_str().context("Invalid $ref")?;
        if path.contains(&reference) {
            bail!("Recursive types are outside this spike");
        }
        let pointer = reference.strip_prefix('#').context("External $ref")?;
        let target = root.pointer(pointer).context("Broken $ref")?;
        path.push(reference);
        let result = ts(target, root, path);
        path.pop();
        return result;
    }
    if let Some(value) = object.get("const") {
        return Ok(value.to_string());
    }
    if let Some(values) = object.get("enum") {
        let values = values.as_array().context("Invalid enum")?;
        return Ok(union(values.iter().map(Value::to_string)));
    }
    if let Some(options) = object.get("oneOf").or(object.get("anyOf")) {
        let options = options.as_array().context("Invalid union")?;
        let options: Result<Vec<_>> = options.iter().map(|o| ts(o, root, path)).collect();
        return Ok(union(options?));
    }
    // Ignoring one of these would declare a wider type than the tool accepts.
    if let Some(key) = ["allOf", "not", "if", "patternProperties"]
        .iter()
        .find(|k| object.contains_key(**k))
    {
        bail!("Unsupported keyword {key}");
    }
    match object.get("type") {
        Some(Value::String(kind)) => typed(kind, schema, root, path),
        Some(Value::Array(kinds)) => {
            let kinds: Result<Vec<_>> = kinds
                .iter()
                .map(|kind| typed(kind.as_str().context("Invalid type")?, schema, root, path))
                .collect();
            Ok(union(kinds?))
        }
        // Rust's serde_json::Value carries annotations and nothing else.
        None if object
            .keys()
            .all(|k| matches!(k.as_str(), "$schema" | "title" | "description")) =>
        {
            Ok("unknown".into())
        }
        _ => bail!("Unsupported schema {schema}"),
    }
}

fn typed<'a>(
    kind: &str,
    schema: &'a Value,
    root: &'a Value,
    path: &mut Vec<&'a str>,
) -> Result<String> {
    Ok(match kind {
        "string" | "boolean" | "null" => kind.into(),
        "number" | "integer" => "number".into(),
        "array" => format!("Array<{}>", ts(&schema["items"], root, path)?),
        "object" => {
            let more = &schema["additionalProperties"];
            let map = more.is_object() || more == &Value::Bool(true);
            match (map, schema.get("properties").is_some()) {
                (true, false) => return Ok(format!("Record<string, {}>", ts(more, root, path)?)),
                (true, true) => bail!("An object with both fields and a map is unsupported"),
                (false, _) => {}
            }
            let required = schema["required"].as_array().cloned().unwrap_or_default();
            let mut fields = Vec::new();
            for (name, field) in schema["properties"].as_object().into_iter().flatten() {
                let optional = if required.contains(&json!(name)) {
                    ""
                } else {
                    "?"
                };
                fields.push(format!(
                    "{}{optional}: {}",
                    key(name),
                    ts(field, root, path)?
                ));
            }
            format!("{{ {} }}", fields.join("; "))
        }
        _ => bail!("Unsupported type {kind}"),
    })
}

/// Quote only the names that need it, so messages match what the agent writes.
fn key(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    if name.chars().all(plain) && !name.starts_with(|c: char| c.is_ascii_digit()) {
        name.into()
    } else {
        json!(name).to_string()
    }
}

fn union(options: impl IntoIterator<Item = String>) -> String {
    options.into_iter().collect::<Vec<_>>().join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_become_types_or_errors_but_never_any() {
        for (schema, expected) in [
            (json!({ "type": ["string", "null"] }), Some("string | null")),
            (
                json!({ "type": "array", "items": { "enum": ["a", 1] } }),
                Some("Array<\"a\" | 1>"),
            ),
            (
                json!({ "type": "object", "additionalProperties": { "type": "integer" } }),
                Some("Record<string, number>"),
            ),
            (
                json!({ "$ref": "#/$defs/A", "$defs": { "A": { "const": "x" } } }),
                Some("\"x\""),
            ),
            (json!({ "type": "object", "allOf": [] }), None),
            (json!({ "minimum": 3 }), None),
            (
                json!({ "$ref": "#/$defs/A", "$defs": { "A": {
                    "type": "array", "items": { "$ref": "#/$defs/A" } } } }),
                None,
            ),
        ] {
            assert_eq!(root(&schema).ok().as_deref(), expected, "{schema}");
        }
    }
}
