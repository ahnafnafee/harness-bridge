use super::*;
use crate::providers::Provider;

#[test]
fn discovery_reads_titles_on_demand_and_stops_on_cancellation() {
    let home = tempfile::tempdir().unwrap();
    let provider = DshProvider::new(home.path().to_path_buf());
    let cache = home.path().join("storages/session_projcache/sessions");
    std::fs::create_dir_all(&cache).unwrap();
    let first = "00000000-0000-7000-8000-000000000001";
    let second = "00000000-0000-7000-8000-000000000002";
    for name in [format!("session-{second}"), first.to_owned()] {
        let folder = home.path().join("sessions/project").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("session.v4.jsonl"), "").unwrap();
    }

    let mut titles = Vec::new();
    provider
        .discover_stream(&mut |row| {
            titles.push(row.title);
            if titles.len() == 1 {
                let other = if row.id == first { second } else { first };
                std::fs::write(
                    cache.join(format!("{other}.json")),
                    r#"{"record":{"rows":{"title":{"val":"Late title"}}}}"#,
                )
                .unwrap();
            }
            true
        })
        .unwrap();
    assert_eq!(titles, [None, Some("Late title".to_owned())]);

    let mut emitted = 0;
    provider
        .discover_stream(&mut |_| {
            emitted += 1;
            false
        })
        .unwrap();
    assert_eq!(emitted, 1);
    let rows = provider.discover().unwrap();
    assert_eq!(rows[0].id, first);
    assert_eq!(rows[1].id, second);
}

#[test]
fn native_folder_prefixes_and_parent_ids_preserve_legacy_discovery() {
    let home = std::env::temp_dir().join(format!(
        "hb-dsh-native-{}",
        uuid7(chrono::Utc::now().timestamp_millis(), "native-discovery")
    ));
    let root = "00000000-0000-7000-8000-000000000001";
    let legacy_child = "00000000-0000-7000-8000-000000000002";
    let native_child = "00000000-0000-7000-8000-000000000003";
    let cache = home.join("storages/session_projcache/sessions");
    std::fs::create_dir_all(&cache).unwrap();
    for (id, prefixed, parent, filename) in [
        (root, true, None, "session.v4.jsonl.zstd"),
        (
            legacy_child,
            false,
            Some(format!("session-{root}")),
            "session.v4.jsonl",
        ),
        (
            native_child,
            true,
            Some(root.to_string()),
            "session.jsonl.zstd",
        ),
        ("invalid", true, None, "session.v4.jsonl"),
    ] {
        let native_id = if prefixed {
            format!("session-{id}")
        } else {
            id.to_string()
        };
        let directory = home.join("sessions/project").join(&native_id);
        std::fs::create_dir_all(&directory).unwrap();
        let records = [
            json!({"type":"session","version":4,"id":native_id,"cwd":"project","parentSession":parent}),
            json!({"type":"user/message","time":1000,"data":{"id":"request","content":[{"type":"text","text":"retained task"}]}}),
        ];
        let text = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let bytes = if filename.ends_with(".zstd") {
            zstd::stream::encode_all(text.as_bytes(), 1).unwrap()
        } else {
            text.into_bytes()
        };
        std::fs::write(directory.join(filename), bytes).unwrap();
        std::fs::write(
            cache.join(format!("{native_id}.json")),
            json!({"record":{"rows":{"title":{"val":format!("title-{id}")}}}}).to_string(),
        )
        .unwrap();
    }
    let provider = DshProvider::new(home.clone());
    let references = provider.discover().unwrap();
    assert_eq!(references.len(), 3);
    let root_ref = references.iter().find(|r| r.id == root).unwrap();
    assert_eq!(
        root_ref.title.as_deref(),
        Some(format!("title-{root}").as_str())
    );
    assert!(root_ref.locator.contains(&format!("session-{root}")));
    assert_eq!(
        provider
            .read(root_ref)
            .unwrap()
            .first_user_text()
            .as_deref(),
        Some("retained task")
    );
    let children = provider.children(root_ref).unwrap();
    assert_eq!(children.len(), 2);
    for child in children {
        assert!(child.id == legacy_child || child.id == native_child);
        assert_eq!(
            provider.read(&child).unwrap().parent_session.as_deref(),
            Some(root)
        );
        assert!(provider.children(&child).unwrap().is_empty());
    }
    std::fs::remove_dir_all(home).unwrap();
}

fn migration_fixture() -> Session {
    use crate::ir::{Event, Role};

    let user = |text: &str| {
        Event::at(
            None,
            EventKind::Message {
                role: Role::User,
                text: text.into(),
                source_kind: None,
            },
        )
    };
    Session {
        source: "codex".into(),
        id: "fixture".into(),
        title: Some("Example migration".into()),
        cwd: Some(
            if cfg!(windows) {
                "C:\\work\\sample_\u{03b2}"
            } else {
                "/work/sample_\u{03b2}"
            }
            .into(),
        ),
        agent_preset: None,
        parent_session: None,
        origin: None,
        created_ms: 1000,
        updated_ms: 2000,
        events: vec![
            Event::at(None, EventKind::TurnStart),
            Event::at(
                None,
                EventKind::Message {
                    role: Role::Developer,
                    text: "Foreign context".into(),
                    source_kind: Some("developer".into()),
                },
            ),
            user("Original question"),
            Event::at(
                None,
                EventKind::ToolCall {
                    call_id: "read-1".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"fixture"}"#.into(),
                },
            ),
            Event::at(
                None,
                EventKind::ToolResult {
                    call_id: "read-1".into(),
                    text: "Saved tool output".into(),
                },
            ),
            Event::at(
                None,
                EventKind::ToolCall {
                    call_id: "incomplete".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                },
            ),
            Event::at(None, EventKind::TurnEnd { reason: None }),
        ],
        resume_events: Some(vec![user("Retained question")]),
        resume_context_unavailable: None,
    }
}

#[test]
fn normalized_migration_writes_checksummed_native_events_and_separate_retained_context() {
    let home = tempfile::tempdir().unwrap();
    let provider = DshProvider::new(home.path().to_path_buf());
    let session = migration_fixture();
    let outcome = provider.write(&session, &WriteOpts::default()).unwrap();
    let path = Path::new(&outcome.location);
    assert_eq!(path.file_name().unwrap(), "session.v4.jsonl.zstd");
    assert!(path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .ends_with(if cfg!(windows) {
            "--C-work-sample_~03B2--"
        } else {
            "--work-sample_~03B2--"
        }));
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
    assert_ne!(bytes[4] & 4, 0, "Zstandard frame checksum flag");

    let text = read_maybe_zstd(path).unwrap();
    assert!(text.ends_with('\n'));
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(header["delegationDepth"], 0);
    assert!(header.get("origin").is_none());
    let events: Vec<Value> = lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0]["type"], "turn/start");
    assert_eq!(events[1]["type"], "step/start");
    assert_eq!(events[2]["type"], "system/message");
    assert!(events
        .iter()
        .all(|event| event["type"] != "developer/message"));
    let calls: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "tool/call")
        .collect();
    let results: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "tool/result")
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(results.len(), 1);
    let call_id = &calls[0]["data"]["callId"];
    let advertised = events
        .iter()
        .find(|event| event["type"] == "assistant/message")
        .unwrap();
    assert_eq!(advertised["data"]["message"]["content"][0]["id"], *call_id);
    assert_eq!(results[0]["data"]["message"]["toolCallId"], *call_id);
    assert_eq!(results[0]["sourceEventSeqs"][0], calls[0]["seq"]);
    let checkpoint = events
        .iter()
        .find(|event| event["surfaceOp"]["op"] == "replace")
        .unwrap();
    assert!(!checkpoint["sourceEventSeqs"]
        .as_array()
        .unwrap()
        .contains(&events[2]["seq"]));

    let refs = provider.discover().unwrap();
    assert_eq!(refs.len(), 1);
    let restored = provider.read(&refs[0]).unwrap();
    assert_eq!(
        restored.first_user_text().as_deref(),
        Some("Original question")
    );
    let retained = serde_json::to_string(&restored.resume_events).unwrap();
    assert!(retained.contains("Retained question"));
    assert!(!retained.contains("Original question"));
    assert!(text.contains("Imported tool call read (incomplete)"));
}

#[test]
fn normalized_migration_respects_store_encoding_and_refuses_mixed_libraries() {
    let home = tempfile::tempdir().unwrap();
    let provider = DshProvider::new(home.path().to_path_buf());
    let existing = home.path().join("sessions/project/existing");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::write(existing.join("session.v4.jsonl"), b"existing").unwrap();
    let dry_run = WriteOpts {
        dry_run: true,
        ..WriteOpts::default()
    };
    let planned = provider.write(&migration_fixture(), &dry_run).unwrap();
    let path = Path::new(&planned.location);
    assert_eq!(path.file_name().unwrap(), "session.v4.jsonl");
    assert!(!path.exists());

    std::fs::write(existing.join("session.v3.jsonl.zstd"), b"existing").unwrap();
    let err = provider
        .write(&migration_fixture(), &WriteOpts::default())
        .unwrap_err();
    assert!(err.to_string().contains("already mixes"));
    assert!(!path.exists());
}

/// The destination cwd of [`migration_fixture`], per platform.
fn fixture_cwd() -> &'static str {
    if cfg!(windows) {
        "C:\\work\\sample_\u{03b2}"
    } else {
        "/work/sample_\u{03b2}"
    }
}

#[test]
fn imports_register_with_the_desktop_workspace_sidebar() {
    let home = tempfile::tempdir().unwrap();
    let provider = DshProvider::new(home.path().to_path_buf());
    let session = migration_fixture();
    let outcome = provider.write(&session, &WriteOpts::default()).unwrap();
    let id = outcome.native_id.as_str();

    let workspace_path = home.path().join("storages/workspace.json");
    let store: Value =
        serde_json::from_str(&std::fs::read_to_string(&workspace_path).unwrap()).unwrap();
    let workspaces = store["tables"]["workspaces"].as_object().unwrap();
    assert_eq!(workspaces.len(), 1, "one workspace per destination folder");
    let (key, workspace) = workspaces.iter().next().unwrap();
    assert_eq!(workspace["path"].as_str(), Some(fixture_cwd()));
    assert_eq!(workspace["title"].as_str(), Some("sample_\u{03b2}"));
    assert_eq!(
        workspace["sessionIds"].as_array().unwrap(),
        &vec![json!(id)]
    );
    assert!(store["global"]["workspaceIds"]
        .as_array()
        .unwrap()
        .contains(&json!(key)));
    assert!(workspace["createdAt"].is_string());

    let cache = home
        .path()
        .join(format!("storages/session_projcache/sessions/{id}.json"));
    let entry: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(
        entry["record"]["rows"]["title"]["val"].as_str(),
        Some("Example migration")
    );
    assert_eq!(
        entry["record"]["rows"]["workingDirectory"]["val"].as_str(),
        Some(fixture_cwd())
    );
    assert_eq!(
        entry["record"]["rows"]["sessionListMetadata"]["val"]["lastPromptAt"].as_i64(),
        Some(2000)
    );

    // a re-run registers the same session once and keeps the written title
    let rerun = provider.write(&session, &WriteOpts::default()).unwrap();
    assert_eq!(rerun.native_id, outcome.native_id);
    let store: Value =
        serde_json::from_str(&std::fs::read_to_string(&workspace_path).unwrap()).unwrap();
    assert_eq!(
        store["tables"]["workspaces"][key.as_str()]["sessionIds"]
            .as_array()
            .unwrap(),
        &vec![json!(id)]
    );
    let entry: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(
        entry["record"]["rows"]["title"]["val"].as_str(),
        Some("Example migration")
    );
}

#[test]
fn registration_reuses_an_existing_workspace_case_insensitively() {
    let home = tempfile::tempdir().unwrap();
    let storages = home.path().join("storages");
    std::fs::create_dir_all(&storages).unwrap();
    let workspace_path = storages.join("workspace.json");
    // a differently-cased seed must still match the fixture cwd
    let seed_path = fixture_cwd().to_uppercase();
    std::fs::write(
        &workspace_path,
        json!({
            "unit": {"name": "workspace", "version": 2},
            "global": {"initialized": true, "workspaceIds": ["w1"], "archivedSessionIds": [], "pinnedSessionIds": []},
            "tables": {"workspaces": {"w1": {"path": seed_path, "title": "Kept title",
                "sessionIds": ["session-other"], "createdAt": "seed", "updatedAt": "seed"}}}
        })
        .to_string(),
    )
    .unwrap();

    let provider = DshProvider::new(home.path().to_path_buf());
    let outcome = provider
        .write(&migration_fixture(), &WriteOpts::default())
        .unwrap();

    let store: Value =
        serde_json::from_str(&std::fs::read_to_string(&workspace_path).unwrap()).unwrap();
    let workspaces = store["tables"]["workspaces"].as_object().unwrap();
    assert_eq!(workspaces.len(), 1, "the existing workspace is reused");
    let workspace = &workspaces["w1"];
    assert_eq!(workspace["title"].as_str(), Some("Kept title"));
    assert_eq!(workspace["path"].as_str(), Some(seed_path.as_str()));
    assert_eq!(
        workspace["sessionIds"].as_array().unwrap(),
        &vec![json!("session-other"), json!(outcome.native_id)]
    );
    assert_eq!(
        store["global"]["workspaceIds"].as_array().unwrap(),
        &vec![json!("w1")]
    );
    // the seeded registry is backed up once before the first edit
    let backup: Value = serde_json::from_str(
        &std::fs::read_to_string(storages.join("workspace.json.bak-harness-bridge")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        backup["tables"]["workspaces"]["w1"]["sessionIds"]
            .as_array()
            .unwrap(),
        &vec![json!("session-other")]
    );
}

#[test]
fn normalized_migration_does_not_overwrite_changed_destination_history() {
    let home = tempfile::tempdir().unwrap();
    let provider = DshProvider::new(home.path().to_path_buf());
    let mut session = migration_fixture();
    let opts = WriteOpts::default();
    let outcome = provider.write(&session, &opts).unwrap();
    let bytes = std::fs::read(&outcome.location).unwrap();
    assert_eq!(
        provider.write(&session, &opts).unwrap().location,
        outcome.location
    );
    session.title = Some("Changed".into());
    let err = provider.write(&session, &opts).unwrap_err();
    assert!(err.to_string().contains("different history"));
    assert_eq!(std::fs::read(&outcome.location).unwrap(), bytes);
}
