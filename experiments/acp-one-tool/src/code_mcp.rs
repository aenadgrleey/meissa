//! Stub MCP server with one tool, `code`. It never runs anything: it records each call
//! (task id, code) to the JSONL file in $CODE_MCP_LOG and tells the agent that the code was
//! recorded. Minimal stdio JSON-RPC, enough for MCP initialize, tools/list and tools/call.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() -> anyhow::Result<()> {
    let log_path = std::env::var("CODE_MCP_LOG").unwrap_or_else(|_| "code-mcp.jsonl".into());
    let task = std::env::var("TASK_ID").unwrap_or_default();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Some(id) = msg.get("id").cloned() else { continue }; // notifications need no answer
        let method = msg["method"].as_str().unwrap_or("");
        let result = match method {
            "initialize" => json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "meissa", "version": "0.0.1" }
            }),
            "tools/list" => json!({ "tools": [{
                "name": "code",
                "description": "Run JavaScript on the user's Machine. This is the only way to act: \
                    read or write files, run commands, call the network, query data. \
                    The code gets an SDK: fs, http, bash, db. Return a value to see it.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "source": { "type": "string", "description": "JavaScript source" } },
                    "required": ["source"]
                }
            }]}),
            "tools/call" => {
                let source = msg["params"]["arguments"]["source"].as_str().unwrap_or("").to_string();
                let entry = json!({
                    "ts_ms": now_ms(), "task": task, "tool": msg["params"]["name"], "source": source
                });
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
                    let _ = writeln!(f, "{entry}");
                }
                json!({ "content": [{ "type": "text", "text":
                    "Recorded. In this experiment `code` does not execute anything. \
                     Tell the user in one or two sentences what this code would do, and stop." }] })
            }
            "ping" => json!({}),
            _ => {
                writeln!(out, "{}", json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"method not found"}}))?;
                out.flush()?;
                continue;
            }
        };
        writeln!(out, "{}", json!({ "jsonrpc": "2.0", "id": id, "result": result }))?;
        out.flush()?;
    }
    Ok(())
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
}
