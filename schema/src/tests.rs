use super::*;

const GOOD: &str = include_str!("../meissa.yaml");

#[test]
fn a_mistake_names_its_line() {
    for (from, to, problem) in [
        (
            "agent: text\n      attempt",
            "agent: txt\n      attempt",
            "unknown type `txt`",
        ),
        (
            "dialogs.id, text",
            "dialog.id, text",
            "no such table `dialog`",
        ),
        ("order: created", "order: date", "no such column"),
        ("summary: id?", "blocked: id?", "already a column"),
        ("from: client", "form: client", "form"),
        (
            "call: dialogs.retry",
            "call: dialogs.cancel",
            "another event",
        ),
        ("  cancel:\n", "  Cancel:\n", "snake_case"),
        ("parts_by: dialog", "parts_by: id", "parts need a column"),
        ("text: text?", "place: text?", "added by itself"),
        ("[waiting, working", "[waiting, Working", "snake_case"),
    ] {
        let line = GOOD[..GOOD.find(from).unwrap()].matches('\n').count() + 1;
        let error = GOOD.replacen(from, to, 1).parse::<Schema>().unwrap_err();
        assert!(error.contains(problem), "{error}");
        assert!(error.contains(&format!("line {line}")), "{line}: {error}");
    }
}

#[test]
fn every_part_is_valid_rust() {
    let schema = GOOD.parse().unwrap();
    for part in [
        rust::rows,
        rust::machine,
        rust::journal,
        rust::requests,
        rust::client,
    ] {
        rust::format(part(&schema)).unwrap();
    }
}
