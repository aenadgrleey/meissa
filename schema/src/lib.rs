//! Reads `meissa.yaml`. Everything written there is checked here, so a mistake
//! stops the build and names its line.
pub mod rust;

use indexmap::IndexMap;
use proc_macro2::TokenStream;
use serde::Deserialize;
use serde_saphyr::Spanned;
use std::{path::Path, str::FromStr};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/meissa.yaml");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub tables: IndexMap<Name, Table>,
    pub views: IndexMap<Name, View>,
    pub events: IndexMap<Name, Event>,
    pub journal: IndexMap<Name, Record>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub about: String,
    /// The name of one row in code.
    pub row: String,
    pub load: Load,
    /// How a table that is loaded whole is sorted. Parts have an order of their own.
    pub order: Option<Spanned<Name>>,
    pub columns: IndexMap<Name, Spanned<Type>>,
    #[serde(default)]
    pub private: IndexMap<Name, Spanned<Type>>,
}

/// How a client gets the rows.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Load {
    /// All of them, so there are no holes.
    Whole,
    /// Pages of the rows with the same value in this column. Such a table also
    /// has `place` and `seq`, which say where a row stands.
    PartsBy(Spanned<Name>),
}

/// A list without a table of its own.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub about: String,
    pub row: String,
    pub columns: IndexMap<Name, Spanned<Type>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub from: From,
    pub about: String,
    /// Its name for programs that send JSON.
    pub call: Spanned<Call>,
    #[serde(default)]
    pub fields: IndexMap<Name, Spanned<Type>>,
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub reply: Reply,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum From {
    /// Any screen.
    Client,
    /// Only a raw connection.
    Program,
}

/// What a connection has to be ready for.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub enum Access {
    #[default]
    Control,
    Streaming,
    ExecApproval,
    Rows,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub enum Reply {
    /// With the ID of a dialog.
    Selected,
    /// With the ID of a message.
    Queued,
    SwitchQueued,
    /// With the name of a profile.
    ProviderAdded,
    /// With the name of an agent.
    AgentAdded,
    Directory,
    /// With the events of a dialog.
    History,
    #[default]
    Submitted,
}

/// One kind of record in the journal.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub kind: RecordKind,
    #[serde(default = "everyone")]
    pub to: Vec<Scope>,
    /// Otherwise it is only shown live.
    #[serde(default = "yes")]
    pub saved: bool,
    #[serde(default)]
    pub fields: IndexMap<Name, Spanned<Type>>,
    /// Values without names, instead of `fields`.
    pub value: Option<Values>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    /// An instruction for Machine.
    Command,
    /// Something that has happened.
    Fact,
    /// What became of a command.
    Feedback,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    OwnerMachine,
    OtherMachines,
    Remotes,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Values {
    Several(Vec<Type>),
    One(Type),
}

impl Values {
    pub fn types(&self) -> &[Type] {
        match self {
            Self::One(ty) => std::slice::from_ref(ty),
            Self::Several(types) => types,
        }
    }
}

fn everyone() -> Vec<Scope> {
    vec![Scope::OwnerMachine, Scope::Remotes]
}

fn yes() -> bool {
    true
}

/// A name that is safe in Rust and in SQL.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(try_from = "String")]
pub struct Name(pub String);

impl TryFrom<String> for Name {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        let fits = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        match fits && syn::parse_str::<syn::Ident>(&name).is_ok() {
            true => Ok(Self(name)),
            false => Err(format!("`{name}` is not a snake_case name")),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct Call {
    pub group: Name,
    pub method: Name,
}

impl TryFrom<String> for Call {
    type Error = String;

    fn try_from(call: String) -> Result<Self, String> {
        let (group, method) = call.split_once('.').ok_or("expected `group.method`")?;
        Ok(Self {
            group: group.to_owned().try_into()?,
            method: method.to_owned().try_into()?,
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Written")]
pub struct Type {
    pub kind: Kind,
    /// Written with a question mark.
    pub optional: bool,
    /// Written with `[]`.
    pub many: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Written {
    Name(String),
    OneOf(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Id,
    Text,
    Bool,
    /// A position in the journal of Machine.
    Event,
    Number,
    /// A number that is not negative.
    Count,
    Path,
    /// `table.id`
    Row(String),
    /// One of these words.
    OneOf(Vec<Name>),
    /// A type written in Rust, stored as JSON.
    Rust(String),
}

impl TryFrom<Written> for Type {
    type Error = String;

    fn try_from(written: Written) -> Result<Self, String> {
        let text = match written {
            Written::Name(text) => text,
            Written::OneOf(words) => {
                let words = words.into_iter().map(Name::try_from);
                return Ok(Self {
                    kind: Kind::OneOf(words.collect::<Result<_, _>>()?),
                    optional: false,
                    many: false,
                });
            }
        };
        let (bare, optional, many) = match (text.strip_suffix('?'), text.strip_suffix("[]")) {
            (Some(bare), _) => (bare, true, false),
            (_, Some(bare)) => (bare, false, true),
            _ => (text.as_str(), false, false),
        };
        let kind = match bare {
            "id" => Kind::Id,
            "text" => Kind::Text,
            "bool" => Kind::Bool,
            "event" => Kind::Event,
            "number" => Kind::Number,
            "count" => Kind::Count,
            "path" => Kind::Path,
            other if other.starts_with(|c: char| c.is_ascii_uppercase()) => {
                syn::parse_str::<syn::Ident>(other).map_err(|_| "not a type name")?;
                Kind::Rust(other.into())
            }
            other => match other.strip_suffix(".id") {
                Some(table) => Kind::Row(table.into()),
                None => {
                    return Err(format!(
                        "unknown type `{other}`, expected id, text, bool, number, count, path, event or TABLE.id"
                    ));
                }
            },
        };
        Ok(Self {
            kind,
            optional,
            many,
        })
    }
}

impl FromStr for Schema {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let schema: Self = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
        schema.check()?;
        Ok(schema)
    }
}

impl Schema {
    fn check(&self) -> Result<(), String> {
        for (name, table) in &self.tables {
            let id = table.columns.get(&Name("id".into()));
            if id.is_none_or(|t| t.value.kind != Kind::Id || t.value.optional) {
                return Err(format!("table `{}` needs a column `id: id`", name.0));
            }
            let mut taken = vec!["version"];
            match (&table.load, &table.order) {
                (Load::Whole, Some(order)) if table.columns.contains_key(&order.value) => {}
                (Load::Whole, Some(order)) => return Err(at(order, "no such column to order by")),
                (Load::Whole, None) => return Err(format!("table `{}` needs an `order`", name.0)),
                (Load::PartsBy(_), Some(order)) => {
                    return Err(at(order, "parts are ordered by `place` and `seq`"));
                }
                (Load::PartsBy(by), None) => {
                    let ty = table.columns.get(&by.value).map(|ty| &ty.value);
                    if !ty.is_some_and(|ty| matches!(ty.kind, Kind::Row(_)) && !ty.optional) {
                        return Err(at(by, "parts need a column with a `TABLE.id`"));
                    }
                    taken.extend(["place", "seq", "key"]);
                }
            }
            for (column, ty) in &table.private {
                if table.columns.contains_key(column) {
                    return Err(at(ty, &format!("`{}` is already a column", column.0)));
                }
            }
            for (column, ty) in table.columns.iter().chain(&table.private) {
                if taken.contains(&column.0.as_str()) {
                    return Err(at(ty, &format!("`{}` is added by itself", column.0)));
                }
                self.check_type(ty)?;
                if ty.value.many || matches!(ty.value.kind, Kind::Count | Kind::Path) {
                    return Err(at(ty, "a table cannot store this type yet"));
                }
            }
        }
        for view in self.views.values() {
            for ty in view.columns.values() {
                if matches!(ty.value.kind, Kind::OneOf(_)) {
                    return Err(at(ty, "only tables can have this type so far"));
                }
                self.check_type(ty)?;
            }
        }
        for (name, record) in &self.journal {
            let problem = if record.to.is_empty() {
                "needs someone in `to`"
            } else if (1..record.to.len()).any(|at| record.to[at..].contains(&record.to[at - 1])) {
                "names the same receiver twice"
            } else if record.value.is_some() && !record.fields.is_empty() {
                "has both `value` and `fields`"
            } else {
                continue;
            };
            return Err(format!("journal record `{}` {problem}", name.0));
        }
        for ty in self.journal.values().flat_map(|r| r.fields.values()) {
            if matches!(ty.value.kind, Kind::OneOf(_)) {
                return Err(at(ty, "only tables can have this type so far"));
            }
            self.check_type(ty)?;
        }
        let mut calls = std::collections::HashSet::new();
        for event in self.events.values() {
            let Call { group, method } = &event.call.value;
            if !calls.insert((&group.0, &method.0)) {
                return Err(at(&event.call, "another event has this call"));
            }
            for ty in event.fields.values() {
                if matches!(ty.value.kind, Kind::OneOf(_)) {
                    return Err(at(ty, "only tables can have this type so far"));
                }
                self.check_type(ty)?;
            }
        }
        Ok(())
    }

    fn check_type(&self, ty: &Spanned<Type>) -> Result<(), String> {
        match &ty.value.kind {
            Kind::Row(table) if !self.tables.contains_key(&Name(table.clone())) => {
                Err(at(ty, &format!("no such table `{table}`")))
            }
            _ => Ok(()),
        }
    }
}

fn at<T>(value: &Spanned<T>, problem: &str) -> String {
    format!("line {}: {problem}", value.referenced.line())
}

/// Call this from `build.rs`, then include the file from `OUT_DIR`.
pub fn build(file: &str, part: fn(&Schema) -> TokenStream) {
    println!("cargo::rerun-if-changed={FILE}");
    let made = std::fs::read_to_string(FILE)
        .map_err(|e| e.to_string())
        .and_then(|text| text.parse())
        .and_then(|schema| rust::format(part(&schema)));
    let out = std::env::var_os("OUT_DIR").expect("run this from build.rs");
    let path = Path::new(&out).join(file);
    if let Err(error) = made.and_then(|code| std::fs::write(path, code).map_err(|e| e.to_string()))
    {
        let error = error.replace('\n', "\ncargo::error=");
        println!("cargo::error=meissa.yaml: {error}");
    }
}

#[cfg(test)]
mod tests;
