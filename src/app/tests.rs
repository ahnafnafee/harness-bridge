use super::*;

#[test]
fn opencode_preview_tracks_database_wal_and_archive() {
    let outcome = WriteOutcome {
        provider: "opencode".into(),
        location: "store#1/opencode.db#ses_one".into(),
        native_id: "ses_one".into(),
        extra: json!({"archive":"archive.json"}),
    };
    assert_eq!(
        destination_paths(&outcome),
        [
            "store#1/opencode.db",
            "store#1/opencode.db-wal",
            "archive.json"
        ]
    );
}

fn fixture(root: &Path) -> (Homes, SessionRef) {
    let claude = root.join("claude");
    let project = claude.join("projects/demo");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("source-one.jsonl"),json!({"type":"user","uuid":"u","parentUuid":null,"sessionId":"source-one","timestamp":"2026-10-21T10:00:00Z","cwd":"C:/work","message":{"role":"user","content":"captured prompt"}}).to_string()+"\n").unwrap();
    let homes = Homes {
        claude: Some(claude),
        codex: Some(root.join("codex")),
        qoder: Some(root.join("qoder")),
        ..Default::default()
    };
    let reference = discover_provider("claude", &homes).unwrap().remove(0);
    (homes, reference)
}

#[test]
fn cached_preview_skips_discovery_but_reads_current_contents() {
    let root = tempfile::tempdir().unwrap();
    let (homes, mut reference) = fixture(root.path());
    // Keep a valid transcript under a name excluded from directory discovery.
    let path = Path::new(&reference.locator).with_extension("fixture");
    std::fs::rename(&reference.locator, &path).unwrap();
    reference.locator = path.to_string_lossy().into_owned();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("captured prompt", "latest prompt")).unwrap();

    let request = TransferRequest::new(&reference, "qoder");
    assert!(TransferPlan::prepare(request.clone(), &homes).is_err());
    let plan = TransferPlan::prepare_selected(request, &homes, Some(reference)).unwrap();
    assert!(!homes.qoder.unwrap().exists());
    let outcome = plan.execute().unwrap();
    let written = std::fs::read_to_string(outcome.location).unwrap();
    assert!(written.contains("latest prompt"));
}

#[test]
fn cached_preview_requires_a_matching_server_selection() {
    let root = tempfile::tempdir().unwrap();
    let (homes, reference) = fixture(root.path());
    let mut request = TransferRequest::new(&reference, "qoder");
    for cached in [
        None,
        Some(SessionRef {
            id: "another".into(),
            ..reference.clone()
        }),
        Some(SessionRef {
            provider: "pi".into(),
            ..reference.clone()
        }),
    ] {
        // A missing reference must not trigger a full scan of this valid store.
        assert!(TransferPlan::prepare_selected(request.clone(), &homes, cached).is_err());
    }
    let mut payload = serde_json::to_value(&request).unwrap();
    payload["locator"] = json!(reference.locator);
    assert!(serde_json::from_value::<TransferRequest>(payload).is_err());

    let file = root.path().join("session.hbridge.json");
    export(&reference, &homes, &file, false, false).unwrap();
    request.file = Some(file);
    request.from.clear();
    request.id.clear();
    assert!(TransferPlan::prepare_selected(request.clone(), &homes, Some(reference)).is_err());
    assert!(TransferPlan::prepare_selected(request, &homes, None).is_ok());
}

#[test]
fn streamed_discovery_stops_when_the_consumer_cancels() {
    let root = tempfile::tempdir().unwrap();
    let (homes, reference) = fixture(root.path());
    std::fs::copy(
        &reference.locator,
        Path::new(&reference.locator).with_file_name("second.jsonl"),
    )
    .unwrap();
    let source = providers::provider_named("claude", &homes).unwrap();
    assert_eq!(source.discover().unwrap().len(), 2);
    let mut rows = 0;
    source
        .discover_stream(&mut |_| {
            rows += 1;
            false
        })
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn confirmation_uses_the_previewed_source_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let (homes, reference) = fixture(root.path());
    let plan = TransferPlan::prepare(TransferRequest::new(&reference, "qoder"), &homes).unwrap();
    assert!(!homes.qoder.as_ref().unwrap().exists());
    assert_eq!(plan.preview.extra["dry_run"], true);
    std::fs::write(&reference.locator, "source changed after preview\n").unwrap();
    let outcome = plan.execute().unwrap();
    let written = std::fs::read_to_string(outcome.location).unwrap();
    assert!(written.contains("captured prompt"));
    assert!(!written.contains("source changed after preview"));
    assert_eq!(
        std::fs::read_to_string(reference.locator).unwrap(),
        "source changed after preview\n"
    );
}

#[test]
fn changed_destination_requires_a_new_preview() {
    let root = tempfile::tempdir().unwrap();
    let (homes, reference) = fixture(root.path());
    let plan = TransferPlan::prepare(TransferRequest::new(&reference, "qoder"), &homes).unwrap();
    let location = PathBuf::from(&plan.preview.location);
    std::fs::create_dir_all(location.parent().unwrap()).unwrap();
    std::fs::write(&location, "later destination turns").unwrap();
    assert!(plan
        .execute()
        .unwrap_err()
        .to_string()
        .contains("destination changed"));
    assert_eq!(
        std::fs::read_to_string(location).unwrap(),
        "later destination turns"
    );
}

#[test]
fn source_only_destinations_and_ambiguous_queries_fail_before_writes() {
    let root = tempfile::tempdir().unwrap();
    let (homes, reference) = fixture(root.path());
    assert!(TransferPlan::prepare(TransferRequest::new(&reference, "qoder-ide"), &homes).is_err());
    assert!(!homes.qoder.as_ref().unwrap().exists());
    let mut other = reference.clone();
    other.id = "source-two".into();
    other.title = reference.title.clone();
    let references = vec![reference, other];
    assert!(resolve(&references, "").is_err());
    assert!(resolve(&references, "source-").is_err());
    assert_eq!(resolve(&references, "source-one").unwrap().id, "source-one");
    assert!(matches(&references[0], "claude work"));
    assert!(!matches(&references[0], "missing"));
}

#[test]
fn portable_import_uses_the_same_preview_pipeline() {
    let root = tempfile::tempdir().unwrap();
    let (homes, reference) = fixture(root.path());
    let file = root.path().join("session.hbridge.json");
    export(&reference, &homes, &file, false, false).unwrap();
    let mut request = TransferRequest::new(&reference, "qoder");
    request.from.clear();
    request.id.clear();
    request.file = Some(file);
    let plan = TransferPlan::prepare(request, &homes).unwrap();
    assert!(!Path::new(&plan.preview.location).exists());
    assert!(plan.execute().is_ok());
}

#[test]
fn claude_to_antigravity_writes_into_empty_stores() {
    let root = tempfile::tempdir().unwrap();
    let (mut homes, reference) = fixture(root.path());
    // no existing Antigravity conversation to copy from
    homes.agy = Some(root.path().join("agy"));
    homes.agy_ide = Some(root.path().join("agy-ide"));
    for target in ["agy", "agy-ide"] {
        let plan = TransferPlan::prepare(TransferRequest::new(&reference, target), &homes).unwrap();
        assert_eq!(plan.preview.extra["dry_run"], true);
        assert!(!root.path().join(target).exists());
        let archive = PathBuf::from(plan.preview.extra["archive"].as_str().unwrap());
        let outcome = plan.execute().unwrap();
        let written = std::fs::read(&outcome.location).unwrap();
        assert!(written
            .windows("captured prompt".len())
            .any(|part| part == b"captured prompt"));
        let archive = std::fs::read_to_string(archive).unwrap();
        assert!(archive.contains("captured prompt"));
        let listed = discover_provider(target, &homes).unwrap();
        assert!(listed.iter().any(|found| found.id == outcome.native_id));
    }
}
