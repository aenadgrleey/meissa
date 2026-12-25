//! Tables and actions are descriptions, so a mini-app needs no code in a Remote.
//! Machine and Remotes share this file. Both apply the same four operations.
use crate::query::{Expr, Query};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub type Object = Map<String, Value>;
pub type Tables = BTreeMap<String, Table>;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    Text,
    Int,
    Real,
    Bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub kind: Type,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    /// Every table also has a text `id`.
    pub columns: Vec<Column>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub actions: BTreeMap<String, Action>,
}

/// `"$name"` stands for an argument, `"-$name"` for its negative and `"$seq"`
/// for the next position.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub params: BTreeMap<String, Type>,
    /// Absent when only Machine's own code knows the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops: Option<Vec<Op>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Insert {
        table: String,
        row: Object,
    },
    Update {
        table: String,
        id: Value,
        set: Object,
    },
    Delete {
        table: String,
        id: Value,
    },
    Inc {
        table: String,
        id: Value,
        column: String,
        by: Value,
    },
    /// Refuse the whole command unless the row still matches. It protects a
    /// command prepared offline from acting on data someone has changed since.
    Check {
        table: String,
        id: Value,
        #[serde(rename = "where")]
        filter: Expr,
    },
    /// Changes every row that matches, so its result depends on having them all.
    UpdateWhere {
        table: String,
        #[serde(rename = "where")]
        filter: Expr,
        set: Object,
    },
}

/// Names are checked when a table is defined. Quoting is a second guard.
pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', ""))
}

pub(crate) fn sql_name(table: &str) -> String {
    quote(&format!("t_{table}"))
}

pub(crate) fn version_index(table: &str) -> String {
    quote(&format!("i_{table}__v"))
}

pub(crate) fn sql_value(kind: Type, value: &Value) -> Result<Sql> {
    Ok(match (kind, value) {
        (_, Value::Null) => Sql::Null,
        (Type::Text, Value::String(s)) => Sql::Text(s.clone()),
        (Type::Bool, Value::Bool(b)) => Sql::Integer(i64::from(*b)),
        (Type::Int, Value::Number(n)) if n.is_i64() => Sql::Integer(n.as_i64().unwrap()),
        (Type::Real, Value::Number(n)) => Sql::Real(n.as_f64().context("Bad number")?),
        _ => bail!("Expected {kind:?}, got {value}"),
    })
}

impl Table {
    pub fn new(name: &str, columns: &[(&str, Type)]) -> Self {
        Self {
            name: name.into(),
            columns: columns
                .iter()
                .map(|(name, kind)| Column {
                    name: (*name).into(),
                    kind: *kind,
                })
                .collect(),
            ..Self::default()
        }
    }
    pub fn index(mut self, columns: &[&str]) -> Self {
        self.indexes
            .push(columns.iter().map(|c| (*c).to_owned()).collect());
        self
    }
    /// An action made of operations. A Remote can show its result before Machine answers.
    pub fn action(mut self, name: &str, params: &[(&str, Type)], ops: Value) -> Self {
        let ops = serde_json::from_value(ops).expect("Bad operations");
        self.insert_action(name, params, Some(ops));
        self
    }
    /// An action Machine runs in its own code. A Remote waits for the rows.
    pub fn slow_action(mut self, name: &str, params: &[(&str, Type)]) -> Self {
        self.insert_action(name, params, None);
        self
    }
    fn insert_action(&mut self, name: &str, params: &[(&str, Type)], ops: Option<Vec<Op>>) {
        let params = params.iter().map(|(n, k)| ((*n).into(), *k)).collect();
        self.actions.insert(name.into(), Action { params, ops });
    }

    pub(crate) fn type_of(&self, column: &str) -> Result<Type> {
        if column == "id" {
            return Ok(Type::Text);
        }
        self.columns
            .iter()
            .find(|c| c.name == column)
            .map(|c| c.kind)
            .with_context(|| format!("No column '{}.{column}'", self.name))
    }

    pub(crate) fn create(&self, db: &Connection) -> Result<()> {
        let simple =
            |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        ensure!(simple(&self.name), "Bad table name '{}'", self.name);
        let mut sql = format!(
            "CREATE TABLE IF NOT EXISTS {} (id TEXT PRIMARY KEY, _v INTEGER NOT NULL, _c INTEGER NOT NULL",
            sql_name(&self.name)
        );
        for column in &self.columns {
            ensure!(
                simple(&column.name) && !["id", "_v", "_c"].contains(&column.name.as_str()),
                "Bad column name '{}'",
                column.name
            );
            let kind = match column.kind {
                Type::Text => "TEXT",
                Type::Real => "REAL",
                Type::Int | Type::Bool => "INTEGER",
            };
            sql += &format!(", {} {kind}", quote(&column.name));
        }
        sql += ") WITHOUT ROWID;";
        let mut index = |columns: &[String]| -> Result<()> {
            for column in columns.iter().filter(|c| *c != "_v") {
                self.type_of(column)?;
            }
            let name = quote(&format!("i_{}_{}", self.name, columns.join("_")));
            let list: Vec<_> = columns.iter().map(|c| quote(c)).collect();
            sql += &format!(
                "CREATE INDEX IF NOT EXISTS {name} ON {}({});",
                sql_name(&self.name),
                list.join(",")
            );
            Ok(())
        };
        index(&["_v".into()])?;
        for columns in &self.indexes {
            index(columns)?;
        }
        db.execute_batch(&sql)?;
        Ok(())
    }

    /// `id` first, then the columns in the declared order.
    pub(crate) fn select(&self) -> String {
        self.columns
            .iter()
            .fold("id".into(), |list, c| list + "," + &quote(&c.name))
    }

    pub(crate) fn read(&self, row: &Row<'_>) -> rusqlite::Result<Vec<Value>> {
        let mut out = vec![json!(row.get::<_, String>(0)?)];
        for (at, column) in self.columns.iter().enumerate() {
            let at = at + 1;
            out.push(match column.kind {
                Type::Text => json!(row.get::<_, Option<String>>(at)?),
                Type::Int => json!(row.get::<_, Option<i64>>(at)?),
                Type::Real => json!(row.get::<_, Option<f64>>(at)?),
                Type::Bool => json!(row.get::<_, Option<bool>>(at)?),
            });
        }
        Ok(out)
    }

    pub(crate) fn object(&self, row: Vec<Value>) -> Object {
        let names = std::iter::once("id").chain(self.columns.iter().map(|c| c.name.as_str()));
        names.map(str::to_owned).zip(row).collect()
    }

    /// `v` is the version of this change, `c` the version that made the row.
    pub(crate) fn put(&self, db: &Connection, row: &[Value], v: i64, c: i64) -> Result<()> {
        ensure!(row.len() == self.columns.len() + 1, "Wrong row length");
        let mut values = vec![
            sql_value(Type::Text, &row[0])?,
            Sql::Integer(v),
            Sql::Integer(c),
        ];
        for (column, value) in self.columns.iter().zip(&row[1..]) {
            values.push(sql_value(column.kind, value)?);
        }
        let marks = vec!["?"; values.len()].join(",");
        db.prepare_cached(&format!(
            "INSERT OR REPLACE INTO {} VALUES({marks})",
            sql_name(&self.name)
        ))?
        .execute(params_from_iter(values))?;
        Ok(())
    }
}

impl Action {
    pub(crate) fn check(&self, args: &Object) -> Result<()> {
        for name in args.keys() {
            ensure!(self.params.contains_key(name), "Unknown argument '{name}'");
        }
        for (name, kind) in &self.params {
            let value = args
                .get(name)
                .with_context(|| format!("Missing argument '{name}'"))?;
            sql_value(*kind, value).with_context(|| format!("Argument '{name}'"))?;
        }
        Ok(())
    }

    /// The operations with arguments filled in.
    pub(crate) fn resolve(&self, args: &Object, seq: i64) -> Result<Vec<Op>> {
        let one = |value: &Value| -> Result<Value> {
            if let Some(name) = value.as_str().and_then(|s| s.strip_prefix("-$")) {
                let number = args.get(name).and_then(Value::as_i64);
                let number = number.and_then(i64::checked_neg);
                return Ok(number
                    .with_context(|| format!("'{name}' is not a number"))?
                    .into());
            }
            match value.as_str().and_then(|s| s.strip_prefix('$')) {
                None => Ok(value.clone()),
                Some("seq") => Ok(seq.into()),
                Some(name) => args
                    .get(name)
                    .cloned()
                    .with_context(|| format!("Missing argument '{name}'")),
            }
        };
        let all = |map: &Object| -> Result<Object> {
            map.iter().map(|(k, v)| Ok((k.clone(), one(v)?))).collect()
        };
        let ops = self.ops.iter().flatten().map(|op| {
            Ok(match op {
                Op::Insert { table, row } => Op::Insert {
                    table: table.clone(),
                    row: all(row)?,
                },
                Op::Update { table, id, set } => Op::Update {
                    table: table.clone(),
                    id: one(id)?,
                    set: all(set)?,
                },
                Op::Delete { table, id } => Op::Delete {
                    table: table.clone(),
                    id: one(id)?,
                },
                Op::Inc {
                    table,
                    id,
                    column,
                    by,
                } => Op::Inc {
                    table: table.clone(),
                    id: one(id)?,
                    column: column.clone(),
                    by: one(by)?,
                },
                Op::Check { table, id, filter } => Op::Check {
                    table: table.clone(),
                    id: one(id)?,
                    filter: filter.fill(&one)?,
                },
                Op::UpdateWhere { table, filter, set } => Op::UpdateWhere {
                    table: table.clone(),
                    filter: filter.fill(&one)?,
                    set: all(set)?,
                },
            })
        });
        ops.collect()
    }
}

impl Op {
    pub(crate) fn table(&self) -> &str {
        match self {
            Self::Insert { table, .. }
            | Self::Update { table, .. }
            | Self::Delete { table, .. }
            | Self::Inc { table, .. }
            | Self::Check { table, .. }
            | Self::UpdateWhere { table, .. } => table,
        }
    }

    fn id(&self) -> &str {
        let id = match self {
            Self::Insert { row, .. } => row.get("id"),
            Self::Update { id, .. }
            | Self::Delete { id, .. }
            | Self::Inc { id, .. }
            | Self::Check { id, .. } => Some(id),
            Self::UpdateWhere { .. } => None,
        };
        id.and_then(Value::as_str).unwrap_or("")
    }

    /// The only place that changes a row, on Machine and in a Remote's preview.
    pub(crate) fn apply(&self, db: &Connection, tables: &Tables, v: i64) -> Result<()> {
        let (name, id) = (self.table(), self.id());
        let table = tables
            .get(name)
            .with_context(|| format!("No table '{name}'"))?;
        let sql = sql_name(name);
        let setters = |set: &Object| -> Result<(String, Vec<Sql>)> {
            ensure!(!set.contains_key("id"), "A row keeps its ID");
            let mut list = String::from("_v=?");
            let mut values = vec![Sql::Integer(v)];
            for (column, value) in set {
                list += &format!(",{}=?", quote(column));
                values.push(sql_value(table.type_of(column)?, value)?);
            }
            Ok((list, values))
        };
        if let Self::UpdateWhere { filter, set, .. } = self {
            let query = Query::table(name).filter(filter.clone()).compile(tables)?;
            let (list, mut values) = setters(set)?;
            values.extend(query.params);
            db.prepare_cached(&format!("UPDATE {sql} SET {list} WHERE {}", query.filter))?
                .execute(params_from_iter(values))?;
            return Ok(());
        }
        ensure!(!id.is_empty(), "A row needs a text ID");
        if let Self::Check { filter, .. } = self {
            let query = Query::table(name).filter(filter.clone()).compile(tables)?;
            let mut values = query.params;
            values.push(Sql::Text(id.into()));
            let holds = db
                .prepare_cached(&format!(
                    "SELECT 1 FROM {sql} WHERE ({}) AND id=?",
                    query.filter
                ))?
                .exists(params_from_iter(values))?;
            ensure!(holds, "Row '{id}' in '{name}' has changed");
            return Ok(());
        }
        let changed = match self {
            Self::UpdateWhere { .. } | Self::Check { .. } => unreachable!("Handled above"),
            Self::Insert { row, .. } => {
                for column in row.keys() {
                    table.type_of(column)?;
                }
                let taken = db
                    .prepare_cached(&format!("SELECT 1 FROM {sql} WHERE id=?"))?
                    .exists([id])?;
                ensure!(!taken, "Row '{id}' already exists");
                let get = |c: &str| row.get(c).cloned().unwrap_or(Value::Null);
                let mut list = vec![get("id")];
                list.extend(table.columns.iter().map(|c| get(&c.name)));
                // A Remote may still hold the row that had this ID before.
                let before = db
                    .prepare_cached("SELECT c FROM tomb WHERE tab=? AND id=?")?
                    .query_row([name, id], |r| r.get(0))
                    .optional()?;
                table.put(db, &list, v, before.unwrap_or(v))?;
                db.prepare_cached("DELETE FROM tomb WHERE tab=? AND id=?")?
                    .execute([name, id])?;
                1
            }
            Self::Update { set, .. } => {
                let (list, mut values) = setters(set)?;
                values.push(Sql::Text(id.into()));
                db.prepare_cached(&format!("UPDATE {sql} SET {list} WHERE id=?"))?
                    .execute(params_from_iter(values))?
            }
            Self::Inc { column, by, .. } => {
                let kind = table.type_of(column)?;
                ensure!(matches!(kind, Type::Int | Type::Real), "Not a number");
                let c = quote(column);
                db.prepare_cached(&format!(
                    "UPDATE {sql} SET {c}=coalesce({c},0)+?,_v=? WHERE id=?"
                ))?
                .execute(params![sql_value(kind, by)?, v, id])?
            }
            Self::Delete { .. } => {
                db.prepare_cached(&format!(
                    "INSERT OR REPLACE INTO tomb SELECT ?1,id,?3,_c FROM {sql} WHERE id=?2"
                ))?
                .execute(params![name, id, v])?;
                db.prepare_cached(&format!("DELETE FROM {sql} WHERE id=?"))?
                    .execute([id])?
            }
        };
        ensure!(changed == 1, "No row '{id}' in '{name}'");
        Ok(())
    }
}

pub(crate) const COMMON: &str = "
    CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS defs (name TEXT PRIMARY KEY, def TEXT NOT NULL) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS tomb (tab TEXT, id TEXT, v INTEGER NOT NULL, c INTEGER NOT NULL, PRIMARY KEY(tab,id)) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS tomb_v ON tomb(tab,v);";

pub(crate) fn meta<T: rusqlite::types::FromSql>(db: &Connection, key: &str) -> Result<Option<T>> {
    Ok(db
        .prepare_cached("SELECT value FROM meta WHERE key=?")?
        .query_row([key], |r| r.get(0))
        .optional()?)
}

pub(crate) fn set_meta(db: &Connection, key: &str, value: impl rusqlite::ToSql) -> Result<()> {
    db.prepare_cached("INSERT OR REPLACE INTO meta VALUES(?,?)")?
        .execute(params![key, value])?;
    Ok(())
}

pub(crate) fn define(db: &Connection, tables: &mut Tables, table: Table) -> Result<()> {
    table.create(db)?;
    db.execute(
        "INSERT OR REPLACE INTO defs VALUES(?,?)",
        params![table.name, serde_json::to_string(&table)?],
    )?;
    tables.insert(table.name.clone(), table);
    Ok(())
}

pub(crate) fn load(db: &Connection) -> Result<Tables> {
    let mut query = db.prepare("SELECT def FROM defs")?;
    let defs = query.query_map([], |r| r.get::<_, String>(0))?;
    let mut tables = Tables::new();
    for def in defs {
        let table: Table = serde_json::from_str(&def?)?;
        tables.insert(table.name.clone(), table);
    }
    Ok(tables)
}

pub(crate) fn open(path: &std::path::Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.set_prepared_statement_cache_capacity(256);
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    db.execute_batch(COMMON)?;
    Ok(db)
}
