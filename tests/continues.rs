//! Exercise CLI selection and handoff output without a user's session stores.
use serde_json::{json, Value};
use std::{fs, process::Command};

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Work Folder");
        let sessions = dir.path().join("pi/sessions/demo");
        fs::create_dir(&project).unwrap();
        // On macOS a temporary directory can be reached through /var -> /private/var.
        #[cfg(unix)]
        let project = project.canonicalize().unwrap();
        fs::create_dir_all(&sessions).unwrap();
        for (id, day, cwd) in [
            ("local-old", 1, project.clone()),
            ("local-new", 2, project.clone()),
            ("elsewhere", 3, project.join("nested")),
        ] {
            let ts = format!("2026-10-0{day}T00:00:00Z");
            let mut rows = vec![json!({
                "type":"session", "version":3, "id":id, "timestamp":ts, "cwd":cwd
            })];
            let messages = [
                json!({"role":"user","content":"first question"}),
                json!({"role":"assistant","content":[
                    {"type":"thinking","thinking":"private thought"},
                    {"type":"text","text":"first answer"},
                    {"type":"toolCall","id":"call","name":"read","arguments":{"path":"src/main.rs","other":"private argument"}}
                ]}),
                json!({"role":"toolResult","toolCallId":"call","content":"private output"}),
                json!({"role":"user","content":"next question"}),
                json!({"role":"assistant","content":[{"type":"text","text":format!("answer for {id}")}]}),
            ];
            for (i, message) in messages.into_iter().enumerate() {
                rows.push(json!({
                    "type":"message","timestamp":ts,"id":i.to_string(),
                    "parentId":i.checked_sub(1).map(|n| n.to_string()),"message":message
                }));
            }
            let body = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(sessions.join(format!("{id}.jsonl")), body + "\n").unwrap();
        }
        Self(dir)
    }

    fn run(&self, args: &[&str], success: bool) -> String {
        let root = self.0.path();
        let result = Command::new(env!("CARGO_BIN_EXE_harness-bridge"))
            .current_dir(root.join("Work Folder"))
            .arg("--pi-home")
            .arg(root.join("pi"))
            .arg("--codex-home")
            .arg(root.join("codex"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.success(), success, "{args:?}: {result:?}");
        String::from_utf8(result.stdout).unwrap()
    }
}

#[test]
fn project_filter_precedes_limits_and_recent_selection() {
    let fixture = Fixture::new();
    fixture.run(&["--json", "list", "--source", "pi", "--jsonl"], false);
    fixture.run(&["list", "--source", "pi", "--jsonl", "--json"], false);
    let output = fixture.run(
        &["list", "--source", "pi", "--here", "--jsonl", "-n", "1"],
        true,
    );
    let rows: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "local-new");
    let output = fixture.run(
        &[
            "inspect", "--from", "pi", "--here", "--recent", "2", "--preset", "minimal", "--json",
        ],
        true,
    );
    let view: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(view["id"], "local-old");
    assert_eq!(view["messages"].as_array().unwrap().len(), 3);
    assert_eq!(view["messages"][2]["text"], "answer for local-old");
    assert_eq!(view["tools"], json!([]));
    assert_eq!(view["omitted"], json!({"messages":1,"tools":1}));
    for selection in [
        &["--recent", "0"][..],
        &["--recent", "3"],
        &["local-new", "--recent", "1"],
        &["elsewhere"],
        &["local-"],
        &[],
    ] {
        let mut args = vec!["inspect", "--from", "pi", "--here"];
        args.extend_from_slice(selection);
        fixture.run(&args, false);
    }
}

#[test]
fn handoff_is_selective_and_never_overwrites_markdown() {
    let fixture = Fixture::new();
    let args = [
        "handoff",
        "local-new",
        "--source",
        "pi",
        "--preset",
        "full",
        "--write-md",
        "context.md",
    ];
    let output = fixture.run(&args, true);
    let path = fixture.0.path().join("Work Folder/context.md");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(output.trim(), text.trim());
    for part in [
        "# Session handoff",
        "first question",
        "answer for local-new",
        "src/main.rs",
    ] {
        assert!(text.contains(part), "{text}");
    }
    for marker in ["private thought", "private argument", "private output"] {
        assert!(!text.contains(marker), "{text}");
    }
    fs::write(&path, "keep this file").unwrap();
    fixture.run(&args, false);
    assert_eq!(fs::read_to_string(path).unwrap(), "keep this file");
}
