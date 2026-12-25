//! Chat and two mini-apps, all described the same way.
use crate::table::{Op, Table, Type::*};
use crate::{Expr, Machine, Query};
use anyhow::Result;
use serde_json::{Value, json};

pub fn install(machine: &Machine) -> Result<()> {
    machine.define(
        Table::new(
            "dialogs",
            &[("title", Text), ("last", Text), ("active", Int)],
        )
        .index(&["active"]),
    )?;
    machine.define(
        Table::new(
            "messages",
            &[("dialog", Text), ("author", Text), ("text", Text), ("status", Text), ("position", Int)],
        )
        .index(&["dialog", "position"])
        .action(
            "send",
            &[("id", Text), ("dialog", Text), ("text", Text)],
            json!([
                {"op":"insert","table":"messages","row":{"id":"$id","dialog":"$dialog","author":"me","text":"$text","status":"queued","position":"$seq"}},
                {"op":"update","table":"dialogs","id":"$dialog","set":{"last":"$text","active":"$seq"}}
            ]),
        ),
    )?;
    machine.define(
        Table::new("projects", &[("name", Text), ("open", Bool)]).action(
            "close",
            &[("id", Text)],
            json!([
                {"op":"update","table":"projects","id":"$id","set":{"open":false}},
                {"op":"update_where","table":"tasks","where":{"eq":["project","$id"]},"set":{"done":true}}
            ]),
        ),
    )?;
    machine.define(
        Table::new("tasks", &[("project", Text), ("title", Text), ("done", Bool)])
            .action(
                "add",
                &[("id", Text), ("project", Text), ("title", Text)],
                json!([
                    {"op":"check","table":"projects","id":"$project","where":{"eq":["open",true]}},
                    {"op":"insert","table":"tasks","row":{"id":"$id","project":"$project","title":"$title","done":false}}
                ]),
            )
            .action(
                "finish",
                &[("id", Text)],
                json!([{"op":"update","table":"tasks","id":"$id","set":{"done":true}}]),
            )
            .slow_action("tidy", &[]),
    )?;
    machine.define(
        Table::new("budgets", &[("name", Text), ("spent", Int), ("taps", Int)]).action(
            "tap",
            &[("id", Text)],
            json!([{"op":"inc","table":"budgets","id":"$id","column":"taps","by":1}]),
        ),
    )?;
    machine.define(
        Table::new("expenses", &[("budget", Text), ("amount", Int), ("note", Text)])
            .action(
                "add",
                &[("id", Text), ("budget", Text), ("amount", Int)],
                json!([
                    {"op":"insert","table":"expenses","row":{"id":"$id","budget":"$budget","amount":"$amount"}},
                    {"op":"inc","table":"budgets","id":"$budget","column":"spent","by":"$amount"}
                ]),
            )
            .action(
                "move",
                &[("id", Text), ("from", Text), ("to", Text), ("amount", Int)],
                json!([
                    {"op":"check","table":"expenses","id":"$id","where":{"and":[{"eq":["budget","$from"]},{"eq":["amount","$amount"]}]}},
                    {"op":"update","table":"expenses","id":"$id","set":{"budget":"$to"}},
                    {"op":"inc","table":"budgets","id":"$from","column":"spent","by":"-$amount"},
                    {"op":"inc","table":"budgets","id":"$to","column":"spent","by":"$amount"}
                ]),
            ),
    )?;
    machine.handle("tasks", "tidy", |write, _| {
        for task in
            write.read(&Query::table("tasks").filter(Expr::Eq("done".into(), true.into())))?
        {
            write.apply(Op::Delete {
                table: "tasks".into(),
                id: task["id"].clone(),
            })?;
        }
        Ok(())
    });
    Ok(())
}

pub fn insert(table: &str, row: Value) -> Op {
    let Value::Object(row) = row else {
        panic!("A row is an object")
    };
    Op::Insert {
        table: table.into(),
        row,
    }
}

pub fn dialogs() -> Query {
    Query::table("dialogs").order("active", true).limit(50)
}

pub fn messages(dialog: &str, limit: u32) -> Query {
    Query::table("messages")
        .filter(Expr::Eq("dialog".into(), dialog.into()))
        .order("position", true)
        .limit(limit)
}

pub fn open_tasks() -> Query {
    Query::table("tasks").filter(Expr::Eq("done".into(), false.into()))
}
