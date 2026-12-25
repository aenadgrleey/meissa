//! A long list that is loaded in parts, newest first. Each side knows which
//! stretches of the list the Remote holds. Whatever lies between them is a hole.
use crate::query::{Expr, Query};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;

/// A place in the list: the value it is sorted by, then the row ID.
pub type Key = (Value, String);

/// Every row between two places, both included. No `lo` means the very
/// beginning, no `hi` means the end, along with everything added there later.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub lo: Option<Key>,
    pub hi: Option<Key>,
}

/// Load more rows next to a place. Without a place, start at the newest row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub from: Option<Key>,
    pub older: bool,
    pub limit: u32,
}

pub(crate) fn column(query: &Query) -> Result<&str> {
    match &query.order {
        Some((column, true)) if column != "id" => Ok(column),
        _ => anyhow::bail!("A feed is sorted by a column, newest first"),
    }
}

/// The whole list, without a limit. A row without a place is not in it.
pub(crate) fn base(query: &Query) -> Result<Query> {
    let mut parts = vec![Expr::Ne(column(query)?.into(), Value::Null)];
    parts.extend(query.filter.clone());
    let mut base = query.clone();
    base.filter = Some(Expr::And(parts));
    base.limit = None;
    Ok(base)
}

pub(crate) fn within(query: &Query, ranges: &[Range]) -> Result<Query> {
    let column = column(query)?;
    let edge = |key: &Key, up: bool| {
        let (c, value, id) = (column.to_owned(), key.0.clone(), Value::from(key.1.clone()));
        // The first condition repeats the others in a form an index can use.
        let list = if up {
            let same = Expr::Ge("id".into(), id);
            [
                Expr::Ge(c.clone(), value.clone()),
                Expr::Or(vec![Expr::Gt(c, value), same]),
            ]
        } else {
            let same = Expr::Le("id".into(), id);
            [
                Expr::Le(c.clone(), value.clone()),
                Expr::Or(vec![Expr::Lt(c, value), same]),
            ]
        };
        Expr::And(list.into())
    };
    let one = |range: &Range| {
        let lo = range.lo.as_ref().map(|k| edge(k, true));
        let hi = range.hi.as_ref().map(|k| edge(k, false));
        Expr::And(lo.into_iter().chain(hi).collect())
    };
    let mut query = base(query)?;
    let ranges = Expr::Or(ranges.iter().map(one).collect());
    query.filter = Some(Expr::And(
        query.filter.into_iter().chain([ranges]).collect(),
    ));
    Ok(query)
}

fn compare(a: &Key, b: &Key) -> Ordering {
    let values = match (&a.0, &b.0) {
        (Value::Number(a), Value::Number(b)) => match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => a
                .as_f64()
                .partial_cmp(&b.as_f64())
                .unwrap_or(Ordering::Equal),
        },
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (a, b) => a.as_str().cmp(&b.as_str()),
    };
    values.then_with(|| a.1.cmp(&b.1))
}

/// Add a stretch, newest first. Stretches that share a place become one, which
/// is how a hole closes.
pub(crate) fn add(ranges: &mut Vec<Range>, new: Range) {
    ranges.push(new);
    ranges.sort_by(|a, b| match (&a.hi, &b.hi) {
        (None, None) => Ordering::Equal,
        (None, _) => Ordering::Less,
        (_, None) => Ordering::Greater,
        (Some(a), Some(b)) => compare(b, a),
    });
    let mut out: Vec<Range> = Vec::new();
    for next in ranges.drain(..) {
        let Some(last) = out.last_mut() else {
            out.push(next);
            continue;
        };
        let touch = match (&last.lo, &next.hi) {
            (Some(lo), Some(hi)) => compare(lo, hi) != Ordering::Greater,
            _ => true,
        };
        if !touch {
            out.push(next);
            continue;
        }
        let lower = match (&last.lo, &next.lo) {
            (Some(a), Some(b)) => compare(b, a) == Ordering::Less,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if lower {
            last.lo = next.lo;
        }
    }
    *ranges = out;
}

impl Page {
    /// One row more than asked for, because the row at `from` is often known.
    pub(crate) fn query(&self, query: &Query) -> Result<Query> {
        ensure!(
            (1..=1000).contains(&self.limit),
            "A page has 1 to 1,000 rows"
        );
        let (lo, hi) = if self.older {
            (None, self.from.clone())
        } else {
            (self.from.clone(), None)
        };
        let mut page = within(query, &[Range { lo, hi }])?;
        page.order = Some((column(query)?.into(), self.older));
        page.limit = Some(self.rows());
        Ok(page)
    }

    fn rows(&self) -> u32 {
        self.limit + u32::from(self.from.is_some())
    }

    /// What this page covers, given how many rows came and the last one.
    pub(crate) fn range(&self, count: usize, last: Option<Key>) -> Result<Range> {
        ensure!(self.older || self.from.is_some(), "Newer than what?");
        let far = if count < self.rows() as usize {
            None
        } else {
            Some(last.context("A full page has a last row")?)
        };
        Ok(if self.older {
            Range {
                lo: far,
                hi: self.from.clone(),
            }
        } else {
            Range {
                lo: self.from.clone(),
                hi: far,
            }
        })
    }
}
