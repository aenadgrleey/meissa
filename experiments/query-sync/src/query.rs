//! A query is data. It is checked against the table before any SQL exists.
use crate::table::{Table, Tables, quote, sql_value};
use anyhow::{Context, Result, ensure};
use rusqlite::types::Value as Sql;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expr {
    Eq(String, Value),
    Ne(String, Value),
    Lt(String, Value),
    Le(String, Value),
    Gt(String, Value),
    Ge(String, Value),
    Contains(String, String),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Query {
    pub table: String,
    #[serde(rename = "where", default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Expr>,
    /// A column and whether it is descending. The row ID always breaks ties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<(String, bool)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

pub(crate) struct Compiled {
    pub filter: String,
    pub order: String,
    pub limit: String,
    pub params: Vec<Sql>,
}

impl Query {
    pub fn table(name: &str) -> Self {
        Self {
            table: name.into(),
            filter: None,
            order: None,
            limit: None,
        }
    }
    pub fn filter(mut self, filter: Expr) -> Self {
        self.filter = Some(filter);
        self
    }
    pub fn order(mut self, column: &str, descending: bool) -> Self {
        self.order = Some((column.into(), descending));
        self
    }
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    pub(crate) fn compile(&self, tables: &Tables) -> Result<Compiled> {
        let table = tables
            .get(&self.table)
            .with_context(|| format!("No table '{}'", self.table))?;
        let mut params = Vec::new();
        let filter = match &self.filter {
            Some(e) => e.compile(table, &mut params, 0)?,
            None => "1".into(),
        };
        let order = match &self.order {
            Some((column, descending)) => {
                table.type_of(column)?;
                let way = if *descending { "DESC" } else { "ASC" };
                format!("ORDER BY {} {way}, id {way}", quote(column))
            }
            None => "ORDER BY id".into(),
        };
        Ok(Compiled {
            filter,
            order,
            limit: self.limit.map(|n| format!("LIMIT {n}")).unwrap_or_default(),
            params,
        })
    }
}

impl Expr {
    /// Replace each value, for conditions written with `$argument`.
    pub(crate) fn fill(&self, one: &impl Fn(&Value) -> Result<Value>) -> Result<Self> {
        let list = |l: &[Self]| l.iter().map(|e| e.fill(one)).collect::<Result<_>>();
        Ok(match self {
            Self::Eq(c, v) => Self::Eq(c.clone(), one(v)?),
            Self::Ne(c, v) => Self::Ne(c.clone(), one(v)?),
            Self::Lt(c, v) => Self::Lt(c.clone(), one(v)?),
            Self::Le(c, v) => Self::Le(c.clone(), one(v)?),
            Self::Gt(c, v) => Self::Gt(c.clone(), one(v)?),
            Self::Ge(c, v) => Self::Ge(c.clone(), one(v)?),
            Self::Contains(..) => self.clone(),
            Self::And(l) => Self::And(list(l)?),
            Self::Or(l) => Self::Or(list(l)?),
            Self::Not(e) => Self::Not(Box::new(e.fill(one)?)),
        })
    }

    fn compile(&self, table: &Table, params: &mut Vec<Sql>, depth: usize) -> Result<String> {
        ensure!(depth < 16, "The condition is nested too deeply");
        let mut compare = |column: &str, sign: &str, value: &Value| {
            params.push(sql_value(table.type_of(column)?, value)?);
            Ok(format!("{} {sign} ?", quote(column)))
        };
        match self {
            // `IS` also finds empty values.
            Self::Eq(c, v) => compare(c, "IS", v),
            Self::Ne(c, v) => compare(c, "IS NOT", v),
            Self::Lt(c, v) => compare(c, "<", v),
            Self::Le(c, v) => compare(c, "<=", v),
            Self::Gt(c, v) => compare(c, ">", v),
            Self::Ge(c, v) => compare(c, ">=", v),
            Self::Contains(c, text) => {
                let kind = table.type_of(c)?;
                params.push(sql_value(kind, &Value::from(text.as_str()))?);
                Ok(format!("instr({}, ?) > 0", quote(c)))
            }
            Self::Not(e) => Ok(format!(
                "({}) IS NOT TRUE",
                e.compile(table, params, depth + 1)?
            )),
            Self::And(list) | Self::Or(list) => {
                let (word, empty) = match self {
                    Self::And(_) => (" AND ", "1"),
                    _ => (" OR ", "0"),
                };
                if list.is_empty() {
                    return Ok(empty.into());
                }
                let parts = list
                    .iter()
                    .map(|e| e.compile(table, params, depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                Ok(format!("({})", parts.join(word)))
            }
        }
    }
}
