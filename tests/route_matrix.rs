//! Exercise the public transfer pipeline. Synthetic fixtures avoid credentials,
//! network calls and dependence on the running user's session history.
use anyhow::{ensure, Context, Result};
use harness_bridge::{
    app::{self, TransferPlan, TransferRequest},
    ir::{Event, EventKind, Role, SessionRef, WriteOpts},
    providers::{provider_named, Homes, CATALOG},
};
use std::{fs, path::Path};

fn homes(root: &Path, cwd: &Path) -> Result<Homes> {
    fs::create_dir_all(root.join("codex/sessions"))?;
    fs::write(
        root.join("codex/sessions/template.jsonl"),
        include_str!("corpus/v1/template.jsonl"),
    )?;
    let db = root.join("zcode.sqlite");
    rusqlite::Connection::open(&db)?.execute_batch(include_str!("corpus/v1/zcode.sql"))?;
    let opencode = root.join("opencode");
    fs::create_dir_all(&opencode)?;
    let conn = rusqlite::Connection::open(opencode.join("opencode.db"))?;
    conn.execute_batch(include_str!("corpus/opencode.sql"))?;
    conn.execute(
        "INSERT INTO project(id,worktree,time_created,time_updated,sandboxes)
         VALUES('test-project',?1,0,0,'[]')",
        [cwd.display().to_string()],
    )?;
    Ok(Homes {
        opencode: Some(opencode),
        pi: Some(root.join("pi")),
        omp: Some(root.join("omp")),
        qwen: Some(root.join("qwen")),
        claude: Some(root.join("claude")),
        codex: Some(root.join("codex")),
        agy: Some(root.join("agy")),
        agy_ide: Some(root.join("agy-ide")),
        qoder: Some(root.join("qoder")),
        qoder_ide_db: None,
        dsh: Some(root.join("dsh")),
        zcode_db: Some(db),
        export: None,
    })
}

fn seed(root: &Path, h: &mut Homes, source: &str) -> Result<SessionRef> {
    let web = match source {
        "chatgpt" => Some(("conversations.json", include_str!("corpus/v1/chatgpt.json"))),
        "claude-web" => Some((
            "conversations.json",
            include_str!("corpus/v1/claude-web.json"),
        )),
        "gemini-web" => Some(("MyActivity.json", include_str!("corpus/v1/gemini.json"))),
        _ => None,
    };
    if let Some((name, body)) = web {
        let path = root.join(name);
        fs::write(&path, body)?;
        h.export = Some(path);
        return app::discover_provider(source, h)?
            .pop()
            .context("missing web fixture");
    }
    let dir = root.join("qoder/projects/demo/transcript");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("seed.jsonl"),
        include_str!("corpus/v1/transcript.jsonl"),
    )?;
    let fixture = provider_named("qoder-ide", h)?;
    let reference = fixture.discover()?.pop().context("missing fixture")?;
    if source == "qoder-ide" {
        return Ok(reference);
    }
    let provider = provider_named(source, h)?;
    // This fixture has one linear history and no checkpoint. Seed an
    // uncompacted session without introducing artificial resume boundaries.
    let mut session = fixture.read(&reference)?;
    session.resume_events = None;
    session.cwd = Some(root.display().to_string());
    let written = provider.write(
        &session,
        &WriteOpts {
            cwd: Some(root.display().to_string()),
            ..Default::default()
        },
    )?;
    provider
        .discover()?
        .into_iter()
        .find(|r| r.id == written.native_id)
        .context("seed missing from catalog")
}

// Expected values come from the fixture, never from another adapter's output.
fn check(events: &[Event], tools: bool) -> Result<()> {
    let mut messages = Vec::new();
    let mut calls = Vec::new();
    let mut results = Vec::new();
    for (i, event) in events.iter().enumerate() {
        match &event.kind {
            EventKind::Message { role, text, .. }
                if matches!(text.as_str(), "Read café.txt" | "It says hello.") =>
            {
                messages.push((i, *role, text.as_str()))
            }
            EventKind::ToolCall {
                call_id,
                name,
                arguments,
            } => calls.push((i, call_id, name, arguments)),
            EventKind::ToolResult { call_id, text } => results.push((i, call_id, text)),
            _ => {}
        }
    }
    ensure!(
        matches!(
            &messages[..],
            [
                (_, Role::User, "Read café.txt"),
                (_, Role::Assistant, "It says hello.")
            ]
        ),
        "unexpected messages {messages:?}"
    );
    if tools {
        ensure!(
            calls.len() == 1 && results.len() == 1,
            "expected one tool exchange, got {calls:?} {results:?}"
        );
        let (ci, id, name, args) = calls[0];
        let (ri, result_id, text) = results[0];
        ensure!(
            messages[0].0 < ci && ci < ri && ri < messages[1].0,
            "tool exchange out of sequence"
        );
        ensure!(
            !id.is_empty()
                && id == result_id
                && name == "Read"
                && serde_json::from_str::<serde_json::Value>(args)?
                    == serde_json::json!({"path":"café.txt"})
                && text == "hello",
            "unexpected tool exchange {calls:?} {results:?}"
        );
    } else {
        ensure!(calls.is_empty() && results.is_empty(), "unexpected tools");
    }
    Ok(())
}

fn route(from: &str, to: &str, tools: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path();
    let mut h = homes(path, path)?;
    let reference = seed(path, &mut h, from)?;
    let mut request = TransferRequest::new(&reference, to);
    request.cwd = Some(path.display().to_string());
    // Direct transfers exclude self-copies. Portable imports support moving
    // between two isolated installations of the same client.
    if from == to {
        let file = path.join("bundle.hbridge.json");
        app::export(&reference, &h, &file, false, false)?;
        request.file = Some(file);
        request.from.clear();
        request.id.clear();
        h = homes(&path.join("receiver"), path)?;
    }
    let plan = TransferPlan::prepare(request, &h)?;
    let id = plan.preview.native_id.clone();
    let target = provider_named(to, &h)?;
    if let Ok(visible) = target.discover() {
        ensure!(
            !visible.iter().any(|r| r.id == id),
            "preview created session"
        );
    }
    let outcome = plan.execute()?;
    ensure!(outcome.native_id == id, "preview id changed");
    let written = target
        .discover()?
        .into_iter()
        .find(|r| r.id == id)
        .context("destination missing from catalog")?;
    let session = target.read(&written)?;
    ensure!(
        session.resume_context_unavailable.is_none(),
        "context unavailable"
    );
    // Several native archives append a second copy of the retained context.
    // Check the first complete exchange and require exactly one in active context.
    let end = session
        .events
        .iter()
        .position(|e| {
            matches!(&e.kind, EventKind::Message { role: Role::Assistant, text, .. } if text == "It says hello.")
        })
        .context("archive missing response")?;
    check(&session.events[..=end], tools).context("archive")?;
    check(
        session.resume_events.as_deref().unwrap_or(&session.events),
        tools,
    )
    .context("resume")
}

#[test]
fn every_catalog_route() {
    let mut errors = Vec::new();
    for from in CATALOG {
        for to in CATALOG.iter().filter(|p| p.writable) {
            if let Err(err) = route(from.name, to.name, !from.export_required) {
                errors.push(format!("{} -> {}: {err:#}", from.name, to.name));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn pinned_pi_session_reaches_every_other_destination() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path();
    let h = homes(path, path)?;
    let dir = path.join("pi/sessions/--project--");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("session.jsonl"),
        include_str!("native/pi/session.jsonl"),
    )?;
    let reference = app::discover_provider("pi", &h)?
        .pop()
        .context("missing native Pi session")?;
    let header: serde_json::Value = serde_json::from_str(
        include_str!("native/pi/session.jsonl")
            .lines()
            .next()
            .unwrap(),
    )?;
    ensure!(reference.id == header["id"]);
    for to in CATALOG.iter().filter(|p| p.writable && p.name != "pi") {
        let mut request = TransferRequest::new(&reference, to.name);
        request.cwd = Some(path.display().to_string());
        let outcome = TransferPlan::prepare(request, &h)?.execute()?;
        let provider = provider_named(to.name, &h)?;
        let written = provider
            .discover()?
            .into_iter()
            .find(|r| r.id == outcome.native_id)
            .with_context(|| format!("{} missing Pi import", to.name))?;
        let session = provider.read(&written)?;
        let messages: Vec<_> = session
            .resume_events
            .as_deref()
            .unwrap_or(&session.events)
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Message { role, text, .. } if text.starts_with("probe-") => {
                    Some((*role, text.as_str()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            [
                (Role::User, "probe-user-01"),
                (Role::Assistant, "probe-reply-01")
            ],
            "{}",
            to.name
        );
    }
    Ok(())
}
