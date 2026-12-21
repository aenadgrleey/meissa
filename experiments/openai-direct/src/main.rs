use meissa_openai_auth as auth;
use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    time::Duration,
};

fn request(model: &str, input: &[Value]) -> Value {
    json!({"model":model,"store":false,"stream":true,"input":input,
 "instructions":"Use code once with JavaScript source exactly return meissa.challenge() to retrieve a synthetic challenge. Then reply only with the returned string.",
 "tools":[{"type":"function","name":"code","description":"Accepts a JavaScript function body. Only return meissa.challenge() is supported.","strict":true,"parameters":{"type":"object","properties":{"source":{"type":"string"}},"required":["source"],"additionalProperties":false}}]})
}
fn completed(reader: impl BufRead) -> Result<Value> {
    for line in reader.lines() {
        let line = line?;
        let Some(s) = line.strip_prefix("data:") else {
            continue;
        };
        let event: Value = serde_json::from_str(s.trim())?;
        match event["type"].as_str() {
            Some("response.completed") => return Ok(event["response"].clone()),
            Some("response.failed" | "response.incomplete" | "error") => {
                bail!("Stream failed: {}", event["type"])
            }
            _ => {}
        }
    }
    bail!("Missing response.completed")
}
fn call_id(output: &[Value]) -> Result<&str> {
    let mut calls = output
        .iter()
        .filter(|item| item["type"] != "reasoning" && item["type"] != "message");
    let call = calls.next().context("No tool call")?;
    ensure!(
        calls.next().is_none() && call["type"] == "function_call" && call["name"] == "code",
        "Expected exactly one code call"
    );
    let args: Value =
        serde_json::from_str(call["arguments"].as_str().context("Missing arguments")?)?;
    ensure!(
        args["source"]
            .as_str()
            .is_some_and(|s| s.trim().trim_end_matches(';') == "return meissa.challenge()"),
        "Unexpected source"
    );
    call["call_id"].as_str().context("No call ID")
}
fn main() -> Result<()> {
    let http = Client::builder()
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let token = auth::access(&http)?;
    let catalog: Value = http
        .get("https://api.openai.com/v1/models")
        .bearer_auth(&token)
        .send()?
        .error_for_status()?
        .json()?;
    let model = catalog["models"]
        .as_array()
        .context("Missing models")?
        .iter()
        .find(|m| m["visibility"] == "list")
        .and_then(|m| m["slug"].as_str())
        .context("No visible model")?;
    eprintln!("Testing {model} with one declared tool");
    let send = |input: &[Value]| -> Result<Vec<Value>> {
        let res = http
            .post("https://api.openai.com/v1/responses")
            .bearer_auth(&token)
            .json(&request(model, input))
            .send()?
            .error_for_status()?;
        let response = completed(BufReader::new(res))?;
        Ok(response["output"].as_array().context("No output")?.clone())
    };
    let mut input = vec![json!({"role":"user","content":"Retrieve the challenge."})];
    let first = send(&input)?;
    let id = call_id(&first)?.to_owned();
    let challenge = uuid::Uuid::new_v4().to_string();
    input.extend(first);
    input.push(json!({"type":"function_call_output","call_id":id,"output":challenge}));
    let second = send(&input)?;
    ensure!(
        second
            .iter()
            .all(|item| item["type"] == "reasoning" || item["type"] == "message"),
        "Unexpected extra call"
    );
    let answer: String = second
        .iter()
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect();
    ensure!(answer.trim() == challenge, "Incorrect challenge response");
    println!("PASS: one code call and exact tool result echoed. No program executed.");
    Ok(())
}
#[test]
fn probe_contract() {
    let body = request("model", &[]);
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(body["tools"][0]["name"], "code");
    let call = json!({"type":"function_call","name":"code","arguments":r#"{"source":"return meissa.challenge();"}"#,"call_id":"test"});
    assert_eq!(call_id(std::slice::from_ref(&call)).unwrap(), "test");
    assert!(call_id(&[call.clone(), call]).is_err());
    assert!(call_id(&[json!({"type":"web_search_call"})]).is_err());
    assert!(completed(&b"data: {\"type\":\"response.failed\"}\n"[..]).is_err());
    assert!(completed(&b"data: {\"type\":\"response.completed\",\"response\":{}}\n"[..]).is_ok());
}
