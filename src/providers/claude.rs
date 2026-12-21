//! Claude Code provider.
//!
//! Transcripts: `~/.claude/projects/<slug>/<session-uuid>.jsonl` where the slug
//! maps every char outside [A-Za-z0-9] to '-'. Records chain via
//! parentUuid/uuid; user records carry tool_result blocks, assistant records
//! carry thinking/text/tool_use blocks. No index — the directory is the list.

use crate::ir::{Event, EventKind, Role, Session, SessionRef, WriteOpts, WriteOutcome};
use crate::util::{claude_slug, uuid7};
use anyhow::Context;
use serde_json::{json, Value};
use std::path::Path;

mod context;
#[cfg(test)]
mod tests;

pub struct ClaudeProvider {
    pub claude_home: std::path::PathBuf,
}

impl ClaudeProvider {
    pub fn new(claude_home: std::path::PathBuf) -> Self {
        ClaudeProvider { claude_home }
    }

    fn custom_title(&self, slug: &str, id: &str) -> Option<String> {
        let p = self
            .claude_home
            .join("projects")
            .join(slug)
            .join(id)
            .join("custom-title.json");
        let txt = std::fs::read_to_string(p).ok()?;
        let v: Value = serde_json::from_str(&txt).ok()?;
        v.get("customTitle")
            .and_then(|t| t.as_str())
            .map(str::to_string)
    }

    fn parse_ts(ts: &str) -> Option<i64> {
        chrono::DateTime::parse_from_rfc3339(ts)
            .ok()
            .map(|d| d.timestamp_millis())
    }
}

impl super::Provider for ClaudeProvider {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn name(&self) -> &'static str {
        "claude"
    }

    fn discover(&self) -> anyhow::Result<Vec<SessionRef>> {
        let mut refs = Vec::new();
        self.discover_stream(&mut |reference| {
            refs.push(reference);
            true
        })?;
        Ok(refs)
    }

    fn discover_stream(&self, emit: &mut dyn FnMut(SessionRef) -> bool) -> anyhow::Result<()> {
        // Projects have no recency index. Prioritize active project directories,
        // then their newest transcripts, without opening unrelated projects.
        let projects = self.claude_home.join("projects");
        let mut dirs = std::fs::read_dir(projects)?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .collect::<Vec<_>>();
        dirs.sort_by_cached_key(|entry| {
            std::cmp::Reverse(entry.metadata().and_then(|m| m.modified()).ok())
        });
        for dir in dirs {
            let slug = dir.file_name();
            // Reuse the directory listing to avoid a failed filesystem open
            // per transcript when the optional title folder is absent.
            let mut siblings = std::collections::HashSet::new();
            let mut files = Vec::new();
            for entry in std::fs::read_dir(dir.path())?.filter_map(Result::ok) {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "jsonl") {
                    files.push((entry.metadata().and_then(|m| m.modified()).ok(), path));
                } else {
                    siblings.insert(entry.file_name().to_string_lossy().to_ascii_lowercase());
                }
            }
            files.sort_unstable_by(|a, b| b.cmp(a));
            for (updated, path) in files {
                let id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_owned();
                let (cwd, first_prompt, created_ms) = discovery_metadata(&path);
                let title = if siblings.contains(&id.to_ascii_lowercase()) {
                    self.custom_title(&slug.to_string_lossy(), &id)
                        .or(first_prompt)
                } else {
                    first_prompt
                };
                if !emit(SessionRef {
                    provider: "claude".into(),
                    id,
                    title,
                    cwd,
                    created_ms,
                    updated_ms: updated.map(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0)
                    }),
                    locator: path.to_string_lossy().into_owned(),
                    migrated: false,
                }) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn read(&self, r: &SessionRef) -> anyhow::Result<Session> {
        let text = crate::util::read_maybe_zstd(Path::new(&r.locator))?;
        let mut evs: Vec<Event> = Vec::new();
        let mut title = r.title.clone();
        let mut cwd: Option<String> = None;
        let mut created_ms = i64::MAX;
        let mut updated_ms = 0i64;
        let records: Vec<Value> = text
            .lines()
            .filter_map(|ln| serde_json::from_str(ln).ok())
            .collect();
        let mut event_ranges = Vec::with_capacity(records.len());

        for o in &records {
            let first_event = evs.len();
            let typ = o
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let ts = o
                .get("timestamp")
                .and_then(|t| t.as_str())
                .and_then(Self::parse_ts);
            if let Some(t) = ts {
                created_ms = created_ms.min(t);
                updated_ms = updated_ms.max(t);
            }
            match typ.as_str() {
                "system"
                    if o.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
                {
                    evs.push(Event::at(
                        ts,
                        EventKind::Compaction {
                            id: o.get("uuid").and_then(Value::as_str).map(str::to_string),
                            text: None,
                        },
                    ));
                }
                "ai-title" => {
                    title = o
                        .get("aiTitle")
                        .and_then(|t| t.as_str())
                        .map(str::to_string)
                        .or(title);
                }
                "user" | "assistant" => {
                    if cwd.is_none() {
                        cwd = o.get("cwd").and_then(|c| c.as_str()).map(str::to_string);
                    }
                    let msg = o.get("message").cloned().unwrap_or(Value::Null);
                    let content = msg.get("content").cloned().unwrap_or(Value::Null);
                    match content {
                        Value::String(s) if !s.trim().is_empty() => {
                            evs.push(Event::at(
                                ts,
                                EventKind::Message {
                                    role: if typ == "user" {
                                        Role::User
                                    } else {
                                        Role::Assistant
                                    },
                                    text: s,
                                    source_kind: None,
                                },
                            ));
                        }
                        Value::Array(blocks) => {
                            for b in blocks {
                                let btype = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                                match (typ.as_str(), btype) {
                                    (_, "text") => {
                                        let s = b
                                            .get("text")
                                            .and_then(|t| t.as_str())
                                            .unwrap_or_default();
                                        if !s.trim().is_empty() {
                                            evs.push(Event::at(
                                                ts,
                                                EventKind::Message {
                                                    role: if typ == "user" {
                                                        Role::User
                                                    } else {
                                                        Role::Assistant
                                                    },
                                                    text: s.to_string(),
                                                    source_kind: None,
                                                },
                                            ));
                                        }
                                    }
                                    ("assistant", "thinking") => {
                                        let s = b
                                            .get("thinking")
                                            .and_then(|t| t.as_str())
                                            .unwrap_or_default();
                                        if !s.trim().is_empty() {
                                            evs.push(Event::at(
                                                ts,
                                                EventKind::Reasoning {
                                                    text: s.to_string(),
                                                },
                                            ));
                                        }
                                    }
                                    ("assistant", "tool_use") => {
                                        evs.push(Event::at(
                                            ts,
                                            EventKind::ToolCall {
                                                call_id: b
                                                    .get("id")
                                                    .and_then(|i| i.as_str())
                                                    .unwrap_or_default()
                                                    .to_string(),
                                                name: b
                                                    .get("name")
                                                    .and_then(|n| n.as_str())
                                                    .unwrap_or("unknown")
                                                    .to_string(),
                                                arguments: serde_json::to_string(
                                                    b.get("input").unwrap_or(&json!({})),
                                                )?,
                                            },
                                        ));
                                    }
                                    ("user", "tool_result") => {
                                        let out = match b.get("content") {
                                            Some(Value::String(s)) => s.clone(),
                                            Some(Value::Array(blocks)) => {
                                                let parts: Vec<String> = blocks
                                                    .iter()
                                                    .filter_map(|bb| {
                                                        bb.get("text")
                                                            .and_then(|t| t.as_str())
                                                            .map(str::to_string)
                                                    })
                                                    .collect();
                                                parts.join("\n\n")
                                            }
                                            _ => String::new(),
                                        };
                                        evs.push(Event::at(
                                            ts,
                                            EventKind::ToolResult {
                                                call_id: b
                                                    .get("tool_use_id")
                                                    .and_then(|i| i.as_str())
                                                    .unwrap_or_default()
                                                    .to_string(),
                                                text: out,
                                            },
                                        ));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {} // attachments, queue-operations, last-prompt
            }
            event_ranges.push(first_event..evs.len());
        }
        if created_ms == i64::MAX {
            created_ms = updated_ms;
        }

        let child = Path::new(&r.locator)
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "subagents");
        let parent_session = if child {
            records.iter().find_map(|o| {
                o.get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        } else {
            None
        };
        let resume_events = context::resume_events(&records, &event_ranges, &evs, child)?;
        Ok(Session {
            source: "claude".into(),
            id: r.id.clone(),
            title,
            cwd,
            agent_preset: None,
            parent_session,
            origin: None,
            created_ms,
            updated_ms,
            events: evs,
            resume_events,
            resume_context_unavailable: None,
        })
    }

    fn children(&self, parent: &SessionRef) -> anyhow::Result<Vec<SessionRef>> {
        let path = Path::new(&parent.locator);
        let dir = path.with_extension("").join("subagents");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut children = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                children.push(SessionRef {
                    provider: "claude".into(),
                    id: std::fs::File::open(&path)
                        .ok()
                        .and_then(|file| {
                            std::io::BufRead::lines(std::io::BufReader::new(file))
                                .next()?
                                .ok()
                        })
                        .and_then(|line| serde_json::from_str::<Value>(&line).ok())
                        .and_then(|record| {
                            record["harnessBridgeSessionId"]
                                .as_str()
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| format!("{}/{name}", parent.id)),
                    title: Some(name.into()),
                    cwd: parent.cwd.clone(),
                    created_ms: None,
                    updated_ms: None,
                    locator: path.to_string_lossy().into(),
                    migrated: false,
                });
            }
        }
        children.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(children)
    }

    fn write(&self, s: &Session, opts: &WriteOpts) -> anyhow::Result<WriteOutcome> {
        // Claude Code finds a session through the folder of its project; an
        // empty folder would put the transcript directly under `projects`
        let cwd = opts
            .cwd
            .as_deref()
            .or(s.cwd.as_deref())
            .filter(|cwd| !cwd.trim().is_empty())
            .map(str::to_string)
            .context("Claude Code needs a destination folder; pass --cwd")?;
        let session_id = uuid7(
            s.created_ms,
            &format!("harness-bridge/v1|{}|{}", s.source, s.id),
        );
        let slug = claude_slug(&cwd);
        let project = self.claude_home.join("projects").join(&slug);
        let path = match &s.parent_session {
            Some(parent) => {
                let parent_path = s
                    .events
                    .iter()
                    .rev()
                    .find_map(|event| match &event.kind {
                        EventKind::Meta { kind, data } if kind == "migration-parent-depth" => {
                            data["location"].as_str()
                        }
                        _ => None,
                    })
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| project.join(format!("{parent}.jsonl")));
                parent_path
                    .with_extension("")
                    .join("subagents")
                    .join(format!("agent-{session_id}.jsonl"))
            }
            None => project.join(format!("{session_id}.jsonl")),
        };

        let mut records: Vec<Value> = Vec::new();
        let mut parent_uuid: Option<String> = None;
        let mut offset: i64 = 0;

        let push = |records: &mut Vec<Value>,
                    parent: &mut Option<String>,
                    typ: &str,
                    ts_ms: i64,
                    message: Value,
                    extra: Value| {
            let uuid = uuid7(ts_ms, &format!("claude|{}|{}", s.id, records.len()));
            let mut rec = json!({
                "parentUuid": parent.clone(),
                "isSidechain": s.parent_session.is_some(),
                "type": typ,
                "message": message,
                "uuid": uuid,
                "timestamp": crate::util::iso_ms(ts_ms),
                "cwd": cwd,
                "sessionId": s.parent_session.as_ref().unwrap_or(&session_id),
                "agentId": if s.parent_session.is_some() {Some(&session_id)} else {None},
                "harnessBridgeSessionId": session_id,
                "version": "2.1.150",
            });
            if let Value::Object(map) = &mut rec {
                if let Value::Object(extra) = extra {
                    for (k, v) in extra {
                        map.insert(k, v);
                    }
                }
            }
            *parent = Some(uuid);
            records.push(rec);
        };

        let mut tool_calls: std::collections::HashMap<String, (String, i64)> =
            std::collections::HashMap::new();
        let write_events: Vec<&Event> = s
            .events
            .iter()
            .chain(s.resume_events.iter().flatten())
            .collect();
        for (index, e) in write_events.into_iter().enumerate() {
            if index == s.events.len() && s.resume_events.is_some() {
                push(
                    &mut records,
                    &mut parent_uuid,
                    "system",
                    s.updated_ms,
                    Value::Null,
                    json!({"subtype":"compact_boundary", "parentUuid":null,
                        "content":"Migration resume checkpoint", "compactMetadata":{"trigger":"manual"}}),
                );
                push(
                    &mut records,
                    &mut parent_uuid,
                    "user",
                    s.updated_ms,
                    json!({"role":"user", "content":"The retained migration context follows; earlier transcript entries are archival."}),
                    json!({"isCompactSummary":true}),
                );
            }
            let ts = s.event_ms(e, offset);
            offset += 1;
            match &e.kind {
                EventKind::Message {
                    role,
                    text,
                    source_kind,
                } => match role {
                    Role::User => {
                        push(
                            &mut records,
                            &mut parent_uuid,
                            "user",
                            ts,
                            json!({"role": "user", "content": text}),
                            json!({"userType": "external", "sourceKind": source_kind}),
                        );
                    }
                    Role::Assistant => {
                        push(
                            &mut records,
                            &mut parent_uuid,
                            "assistant",
                            ts,
                            json!({"role": "assistant", "content": [{"type": "text", "text": text}], "model": "imported"}),
                            json!({}),
                        );
                    }
                    // Claude Code has no developer channel; context notes stay in the IR
                    // and are dropped here (documented lossy conversion).
                    Role::Developer => {}
                },
                EventKind::Reasoning { text } => {
                    let content = if s.resume_events.is_none() || index >= s.events.len() {
                        json!([{"type":"text", "text":format!("[Imported reasoning]\n{text}")}])
                    } else {
                        json!([{"type":"thinking", "thinking":text, "signature":""}])
                    };
                    push(
                        &mut records,
                        &mut parent_uuid,
                        "assistant",
                        ts,
                        json!({"role": "assistant", "content":content, "model": "imported"}),
                        json!({}),
                    );
                }
                EventKind::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => {
                    let input: Value = serde_json::from_str(arguments)
                        .unwrap_or_else(|_| json!({"raw": arguments}));
                    tool_calls.insert(call_id.clone(), (name.clone(), ts));
                    push(
                        &mut records,
                        &mut parent_uuid,
                        "assistant",
                        ts,
                        json!({"role": "assistant", "content": [{"type": "tool_use", "id": call_id, "name": name, "input": input}], "model": "imported"}),
                        json!({}),
                    );
                }
                EventKind::ToolResult { call_id, text } => {
                    let (name, _t) = tool_calls
                        .get(call_id)
                        .cloned()
                        .unwrap_or_else(|| ("imported".into(), ts));
                    let _ = name;
                    push(
                        &mut records,
                        &mut parent_uuid,
                        "user",
                        ts,
                        json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id, "content": text}]}),
                        json!({}),
                    );
                }
                EventKind::Compaction { id: _, text } => {
                    if let Some(t) = text {
                        push(
                            &mut records,
                            &mut parent_uuid,
                            "user",
                            ts,
                            json!({"role": "user", "content": format!("[compacted context]\n\n{t}")}),
                            json!({}),
                        );
                    }
                }
                EventKind::TurnStart | EventKind::TurnEnd { .. } => {}
                EventKind::Meta { .. } => {}
            }
        }
        let title = opts
            .name
            .clone()
            .or_else(|| s.title.clone())
            .unwrap_or_else(|| {
                s.first_user_text()
                    .map(|t| t.lines().next().unwrap_or_default().to_string())
                    .unwrap_or_default()
            });
        records.push(json!({
            "type": "ai-title", "aiTitle": title, "sessionId": session_id,
        }));

        if !opts.dry_run {
            std::fs::create_dir_all(path.parent().unwrap())?;
            let body: Vec<String> = records.iter().map(|r| r.to_string()).collect();
            std::fs::write(&path, body.join("\n") + "\n")?;
            // CLI title sidecar (the resume picker reads this too)
            let sidecar = path.parent().unwrap().join(&session_id);
            std::fs::create_dir_all(&sidecar).ok();
            std::fs::write(
                sidecar.join("custom-title.json"),
                json!({"customTitle": title}).to_string(),
            )
            .ok();
        }
        // The Claude Desktop app lists a session only through its own registry.
        // A child gets no entry of its own, and a temporary home must stay out
        // of the real app. A dry run names the instance and writes nothing.
        let (registered_in_desktop, desktop_registry) = match self
            .desktop_registry(s.parent_session.is_some())
        {
            None => (false, Value::Null),
            Some(roots) => {
                match self.register_desktop_entry(&roots, &session_id, &title, &cwd, s, opts.dry_run)
                {
                    Err(error) => (false, json!(format!("error: {error}"))),
                    Ok(None) => (
                        false,
                        json!("The registry of the Claude Desktop app holds no session, so the app does not list this session."),
                    ),
                    Ok(Some(dir)) => (!opts.dry_run, json!(dir.to_string_lossy())),
                }
            }
        };

        Ok(WriteOutcome {
            provider: "claude".into(),
            location: path.to_string_lossy().to_string(),
            native_id: session_id,
            extra: json!({"records": records.len(), "slug": slug, "dry_run": opts.dry_run,
                          "registered_in_desktop": registered_in_desktop,
                          "desktop_registry": desktop_registry}),
        })
    }
}

/// Read a bounded transcript head for the library; full validation belongs to read.
fn discovery_metadata(path: &Path) -> (Option<String>, Option<String>, Option<i64>) {
    use std::io::{BufRead, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return (None, None, None);
    };
    let mut cwd = None;
    let mut title = None;
    let mut created = None;
    for line in std::io::BufReader::new(file.take(262_144))
        .lines()
        .map_while(Result::ok)
    {
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if cwd.is_none() {
            cwd = record["cwd"].as_str().map(str::to_owned);
        }
        if created.is_none() {
            created = record["timestamp"]
                .as_str()
                .and_then(ClaudeProvider::parse_ts);
        }
        if title.is_none()
            && record["type"] == "user"
            && record["isMeta"] != true
            && record["isCompactSummary"] != true
        {
            let content = &record["message"]["content"];
            let text = content.as_str().or_else(|| {
                content
                    .as_array()
                    .and_then(|blocks| blocks.iter().find_map(|block| block["text"].as_str()))
            });
            title = text.filter(|text| !text.trim().is_empty()).map(|text| {
                text.lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(100)
                    .collect()
            });
        }
        if cwd.is_some() && title.is_some() && created.is_some() {
            break;
        }
    }
    (cwd, title, created)
}

fn turns_count(s: &Session) -> i64 {
    s.events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                EventKind::Message {
                    role: Role::User,
                    ..
                }
            )
        })
        .count() as i64
}

/// Roots of the session registry of the Claude Desktop app, in the order of
/// the app versions that use them. Version 18 and later keep the data in
/// `Claude-Data` next to the app packages, and earlier versions wrote below
/// the package. `%APPDATA%` is the last fallback. A root holds one directory
/// for each workspace, and a workspace holds one for each instance.
fn desktop_registry_roots(local: Option<&Path>, appdata: Option<&Path>) -> Vec<std::path::PathBuf> {
    let mut roots = Vec::new();
    if let Some(local) = local {
        let mut keep = |entry: std::fs::DirEntry, tail: &[&str]| {
            let mut root = entry.path();
            for part in tail {
                root = root.join(part);
            }
            if root.is_dir() {
                roots.push(root);
            }
        };
        for entry in std::fs::read_dir(local.join("Claude-Data"))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
        {
            keep(entry, &["claude-code-sessions"]);
        }
        for entry in std::fs::read_dir(local.join("Packages"))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
        {
            if entry.file_name().to_string_lossy().starts_with("Claude") {
                keep(
                    entry,
                    &["LocalCache", "Roaming", "Claude", "claude-code-sessions"],
                );
            }
        }
    }
    if let Some(appdata) = appdata {
        let root = appdata.join("Claude").join("claude-code-sessions");
        if root.is_dir() {
            roots.push(root);
        }
    }
    roots
}

/// The instance directory of one registry root that lists the most sessions.
/// An instance that already lists sessions of `cwd` wins over a larger one.
fn listing_instance(root: &Path, cwd: &str) -> anyhow::Result<Option<std::path::PathBuf>> {
    let mut best: Option<(std::path::PathBuf, usize, bool)> = None;
    for ws in std::fs::read_dir(root)?.filter_map(|e| e.ok()) {
        let ws_path = ws.path();
        if !ws_path.is_dir() {
            continue;
        }
        for inst in std::fs::read_dir(&ws_path)?.filter_map(|e| e.ok()) {
            let inst_path = inst.path();
            if !inst_path.is_dir() {
                continue;
            }
            let mut count = 0usize;
            let mut cwd_match = false;
            for f in std::fs::read_dir(&inst_path)?.filter_map(|e| e.ok()) {
                let fname = f.file_name().to_string_lossy().to_string();
                if fname.starts_with("local_") && fname.ends_with(".json") {
                    count += 1;
                    if !cwd_match {
                        if let Ok(o) = serde_json::from_str::<Value>(
                            &std::fs::read_to_string(f.path()).unwrap_or_default(),
                        ) {
                            if o.get("cwd").and_then(|c| c.as_str()) == Some(cwd) {
                                cwd_match = true;
                            }
                        }
                    }
                }
            }
            if count > 0 {
                let better = match &best {
                    None => true,
                    Some((_, bc, bm)) => (cwd_match && !(*bm)) || (cwd_match == *bm && count > *bc),
                };
                if better {
                    best = Some((inst_path, count, cwd_match));
                }
            }
        }
    }
    Ok(best.map(|(path, _, _)| path))
}

#[cfg(test)]
thread_local! {
    /// The home and the registry roots that stand in for the real ones in a test.
    static TEST_DESKTOP: std::cell::RefCell<Option<(std::path::PathBuf, Vec<std::path::PathBuf>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The Claude Code home of the user and the registry roots that exist on this
/// machine. A test supplies its own, so that no test reaches the registry of the
/// real app.
#[cfg(not(test))]
fn user_home_and_registry_roots() -> (std::path::PathBuf, Vec<std::path::PathBuf>) {
    (
        crate::util::default_claude_home(),
        desktop_registry_roots(
            std::env::var_os("LOCALAPPDATA").as_deref().map(Path::new),
            std::env::var_os("APPDATA").as_deref().map(Path::new),
        ),
    )
}

#[cfg(test)]
fn user_home_and_registry_roots() -> (std::path::PathBuf, Vec<std::path::PathBuf>) {
    TEST_DESKTOP
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| (crate::util::default_claude_home(), Vec::new()))
}

impl ClaudeProvider {
    /// The registry roots that a write may use. A temporary home must not
    /// register a session in the real app, and a child gets no entry of its own.
    fn desktop_registry(&self, child: bool) -> Option<Vec<std::path::PathBuf>> {
        if child {
            return None;
        }
        let (home, roots) = user_home_and_registry_roots();
        (self.claude_home == home).then_some(roots)
    }

    /// The Claude Desktop app does not scan `~/.claude/projects` — it keeps its own
    /// registry of `<workspace>/<instance>/local_<uuid>.json` entries that bind UI
    /// sessions to CLI session files through `cliSessionId`. A dry run only names
    /// the instance that a real write uses.
    fn register_desktop_entry(
        &self,
        roots: &[std::path::PathBuf],
        session_id: &str,
        title: &str,
        cwd: &str,
        s: &Session,
        dry_run: bool,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        // The first root that holds sessions receives the entry, so that a
        // registry left behind by an earlier app version stays untouched.
        let mut chosen = None;
        for root in roots {
            if let Some(instance) = listing_instance(root, cwd)? {
                chosen = Some(instance);
                break;
            }
        }
        let Some(inst_dir) = chosen else {
            return Ok(None);
        };
        if dry_run {
            return Ok(Some(inst_dir));
        }

        let local_uuid = crate::util::uuid7(s.created_ms, &format!("claude-desktop|{}", s.id));
        let entry = json!({
            "sessionId": format!("local_{local_uuid}"),
            "cliSessionId": session_id,
            "cwd": cwd,
            "originCwd": cwd,
            "lastFocusedAt": s.updated_ms,
            "createdAt": s.created_ms,
            "lastActivityAt": s.updated_ms,
            "model": "claude-opus-5-5",
            "effort": "xhigh",
            "effortInherited": true,
            "isArchived": false,
            "title": title,
            "titleSource": "auto",
            "permissionMode": "auto",
            "chromePermissionMode": "skip_all_permission_checks",
            "completedTurns": turns_count(s),
            "alwaysAllowedReasons": [],
            "sessionPermissionUpdates": [],
            "remoteMcpServersConfig": [],
        });
        std::fs::create_dir_all(&inst_dir)?;
        std::fs::write(
            inst_dir.join(format!("local_{local_uuid}.json")),
            entry.to_string(),
        )?;
        Ok(Some(inst_dir))
    }
}
