//! Qwen Code ChatRecord JSONL. The active parent chain and compressedHistory
//! determine model input. Only retained events go into the native file.
use super::Provider;
use crate::{
    ir::{Event, EventKind, Role, Session, SessionRef, WriteOpts, WriteOutcome},
    util::iso_ms,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

pub fn provider(_: &'static str, home: Option<PathBuf>) -> Box<dyn Provider> {
    Box::new(Qwen(
        home.unwrap_or_else(|| crate::util::home().join(".qwen")),
    ))
}
struct Qwen(PathBuf);

// Qwen 0.21.13 interprets UUIDs outside versions 1..=5 as search titles.
// Derive a stable v4-shaped identifier from the entire migration key.
fn native_id(seed: &str) -> String {
    let hex = format!("{:x}", Sha256::digest(seed.as_bytes()));
    format!(
        "{}-{}-4{}-a{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

fn project(cwd: &str) -> String {
    #[cfg(windows)]
    let cwd = cwd.to_lowercase();
    // JS replaces each non-alphanumeric UTF-16 code unit, including both
    // halves of a surrogate pair.
    cwd.encode_utf16()
        .map(|c| match char::from_u32(c.into()) {
            Some(c) if c.is_ascii_alphanumeric() => c,
            _ => '-',
        })
        .collect()
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing Qwen {key}"))
}

fn timestamp(record: &Value) -> Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(field(record, "timestamp")?)?.timestamp_millis())
}

fn content(message: &Value, time: i64) -> Result<Vec<Event>> {
    let role = match field(message, "role")? {
        "user" => Role::User,
        "model" => Role::Assistant,
        other => anyhow::bail!("unknown Qwen message role {other}"),
    };
    let mut events = Vec::new();
    for part in message["parts"].as_array().context("missing Qwen parts")? {
        let kind = if let Some(call) = part.get("functionCall") {
            EventKind::ToolCall {
                call_id: field(call, "id")?.into(),
                name: field(call, "name")?.into(),
                arguments: call
                    .get("args")
                    .map(Value::to_string)
                    .unwrap_or_else(|| "{}".into()),
            }
        } else if let Some(result) = part.get("functionResponse") {
            let output = result.get("response").context("missing Qwen response")?;
            EventKind::ToolResult {
                call_id: field(result, "id")?.into(),
                text: output["output"]
                    .as_str()
                    .or_else(|| output.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| output.to_string()),
            }
        } else if let Some(text) = part["text"].as_str() {
            if part["thought"] == true {
                EventKind::Reasoning { text: text.into() }
            } else {
                EventKind::Message {
                    role,
                    text: text.into(),
                    source_kind: None,
                }
            }
        } else if part.get("inlineData").is_some() || part.get("fileData").is_some() {
            events.push(Event::at(
                Some(time),
                EventKind::Meta {
                    kind: "qwen-attachment".into(),
                    data: part.clone(),
                },
            ));
            EventKind::Message {
                role,
                text: "[Qwen attachment retained in archive only]".into(),
                source_kind: Some("qwen-attachment".into()),
            }
        } else {
            anyhow::bail!("unsupported Qwen message part")
        };
        events.push(Event::at(Some(time), kind));
    }
    Ok(events)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Archive {
    session: Session,
    bytes: usize,
    sha256: String,
}
fn archive(path: &Path) -> PathBuf {
    path.with_extension("hbridge.json")
}

// List by header even when a later message or checkpoint cannot be converted.
// Reading the selected session will surface the specific failure.
fn reference(path: &Path) -> Result<SessionRef> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut first = String::new();
    loop {
        first.clear();
        ensure!(reader.read_line(&mut first)? != 0, "empty Qwen transcript");
        if !first.trim().is_empty() {
            break;
        }
    }
    let row: Value = serde_json::from_str(&first)?;
    let created = timestamp(&row)?;
    let mut updated = created;
    let mut title = None;
    let mut prompt = None;
    // Renames can precede later activity. Keep the last valid timestamp
    // even with an unfinished final line. Skip tool data and checkpoints.
    #[derive(serde::Deserialize)]
    struct Entry {
        timestamp: Option<String>,
        subtype: Option<String>,
        #[serde(rename = "type")]
        kind: Option<String>,
    }
    let mut line = first;
    loop {
        if let Ok(entry) = serde_json::from_str::<Entry>(&line) {
            if entry.subtype.as_deref() == Some("custom_title") {
                title = serde_json::from_str::<Value>(&line)?["systemPayload"]["customTitle"]
                    .as_str()
                    .map(str::to_owned);
            }
            if entry.kind.as_deref() == Some("user") && prompt.is_none() {
                let row = serde_json::from_str::<Value>(&line)?;
                prompt = row["message"]["parts"]
                    .as_array()
                    .and_then(|parts| {
                        parts
                            .iter()
                            .filter(|part| part["thought"] != true)
                            .find_map(|part| part["text"].as_str())
                    })
                    .map(|s| s.chars().take(100).collect());
            }
            if let Some(time) = entry
                .timestamp
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
            {
                updated = time.timestamp_millis();
            }
        }
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
    }
    Ok(SessionRef {
        provider: "qwen".into(),
        id: field(&row, "sessionId")?.into(),
        title: title.or(prompt),
        cwd: Some(field(&row, "cwd")?.into()),
        created_ms: Some(created),
        updated_ms: Some(updated),
        locator: path.to_string_lossy().into_owned(),
        migrated: archive(path).exists(),
    })
}

fn read_session(path: &Path) -> Result<Session> {
    let data = fs::read(path)?;
    let rows = std::str::from_utf8(&data)?
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(serde_json::from_str::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let first = rows.first().context("empty Qwen transcript")?;
    let id = field(first, "sessionId")?;
    let mut parents = HashMap::new();
    let mut leaf = None;
    let mut title = None;
    for row in &rows {
        ensure!(field(row, "sessionId")? == id, "mixed Qwen session ids");
        if row["type"] == "system" {
            match row["subtype"].as_str() {
                Some("session_artifact_event" | "session_artifact_snapshot") => continue,
                Some("custom_title") => {
                    title = row["systemPayload"]["customTitle"]
                        .as_str()
                        .map(str::to_owned)
                }
                _ => {}
            }
        }
        let uuid = field(row, "uuid")?;
        let parent = match row.get("parentUuid") {
            Some(Value::Null) => None,
            _ => Some(field(row, "parentUuid")?),
        };
        if let Some(prev) = parents.insert(uuid, parent) {
            ensure!(prev == parent, "conflicting Qwen fragment parents");
        } else if let Some(p) = parent {
            ensure!(
                parents.contains_key(p) && p != uuid,
                "missing or cyclic Qwen parent"
            );
        }
        leaf = Some(uuid);
    }
    let mut active = HashSet::new();
    while let Some(uuid) = leaf {
        ensure!(active.insert(uuid), "cyclic Qwen history");
        leaf = parents[uuid];
    }
    let mut events = Vec::new();
    let mut parent_session = None;
    let mut prefix = 0;
    // A native continuation appends records. Never trust the archive as
    // current context, and only attach it to the exact original prefix.
    if archive(path).try_exists()? {
        let saved: Archive = serde_json::from_slice(&fs::read(archive(path))?)?;
        let bytes = data.get(..saved.bytes).context("truncated Qwen import")?;
        ensure!(
            format!("{:x}", Sha256::digest(bytes)) == saved.sha256,
            "Qwen import prefix changed"
        );
        prefix = bytes.iter().filter(|&&c| c == b'\n').count();
        events = saved.session.events;
        parent_session = saved.session.parent_session;
    }
    let mut retained = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let time = timestamp(row)?;
        let mut items = Vec::new();
        if !active.contains(field(row, "uuid")?) || row["subtype"] == "realtime_message" {
            items.push(Event::at(
                Some(time),
                EventKind::Meta {
                    kind: "qwen-inactive".into(),
                    data: row.clone(),
                },
            ));
        } else if row["type"] == "system" {
            if row["subtype"] == "chat_compression" {
                let history = row["systemPayload"]["compressedHistory"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                    .context("incomplete Qwen compression")?;
                retained.clear();
                for m in history {
                    retained.extend(content(m, time)?);
                }
                ensure!(!retained.is_empty(), "empty Qwen compression");
            }
            items.push(Event::at(
                Some(time),
                EventKind::Meta {
                    kind: "qwen-system".into(),
                    data: row.clone(),
                },
            ));
        } else {
            ensure!(
                matches!(
                    row["type"].as_str(),
                    Some("user" | "assistant" | "tool_result")
                ),
                "unsupported Qwen record"
            );
            items = content(&row["message"], time)?;
            retained.extend(items.iter().cloned());
        }
        if i >= prefix {
            events.extend(items);
        }
    }
    retained.retain(|e| !matches!(e.kind, EventKind::Reasoning { .. } | EventKind::Meta { .. }));
    ensure!(!retained.is_empty(), "no usable Qwen context");
    Ok(Session {
        source: "qwen".into(),
        id: id.into(),
        title,
        cwd: Some(field(first, "cwd")?.into()),
        agent_preset: None,
        parent_session,
        origin: None,
        created_ms: timestamp(first)?,
        updated_ms: timestamp(rows.last().unwrap())?,
        events,
        resume_events: Some(retained),
        resume_context_unavailable: None,
    })
}

fn publish(path: &Path, bytes: &[u8], dry: bool) -> Result<()> {
    if path.try_exists()? {
        ensure!(
            fs::read(path)? == bytes,
            "Qwen destination changed, refusing to overwrite {}",
            path.display()
        );
    } else if !dry {
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(bytes)?;
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

impl Provider for Qwen {
    fn name(&self) -> &'static str {
        "qwen"
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn discover(&self) -> Result<Vec<SessionRef>> {
        let mut result = Vec::new();
        self.discover_stream(&mut |session| {
            result.push(session);
            true
        })?;
        Ok(result)
    }

    fn discover_stream(&self, emit: &mut dyn FnMut(SessionRef) -> bool) -> Result<()> {
        let root = self.0.join("projects");
        if !root.is_dir() {
            return Ok(());
        }
        for project in fs::read_dir(root)? {
            let chats = project?.path().join("chats");
            if !chats.is_dir() {
                continue;
            }
            for file in fs::read_dir(chats)? {
                let path = file?.path();
                if path.extension().is_none_or(|ext| ext != "jsonl") {
                    continue;
                }
                if let Ok(session) = reference(&path) {
                    if !emit(session) {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    fn children(&self, parent: &SessionRef) -> Result<Vec<SessionRef>> {
        let mut children = Vec::new();
        for r in self.discover()? {
            if r.migrated && self.read(&r)?.parent_session.as_ref() == Some(&parent.id) {
                children.push(r);
            }
        }
        Ok(children)
    }

    fn read(&self, r: &SessionRef) -> Result<Session> {
        let session = read_session(Path::new(&r.locator))?;
        ensure!(session.id == r.id, "Qwen session id changed");
        Ok(session)
    }

    fn write(&self, s: &Session, opts: &WriteOpts) -> Result<WriteOutcome> {
        ensure!(
            s.resume_context_unavailable.is_none(),
            "Qwen needs retained context"
        );
        let cwd = opts
            .cwd
            .as_deref()
            .or(s.cwd.as_deref())
            .filter(|p| !p.trim().is_empty())
            .context("Qwen needs a destination folder, pass --cwd")?;
        let id = native_id(&serde_json::to_string(&(
            "qwen",
            &s.source,
            &s.id,
            project(cwd),
        ))?);
        let path = self
            .0
            .join("projects")
            .join(project(cwd))
            .join("chats")
            .join(format!("{id}.jsonl"));
        let mut data = Vec::new();
        let mut parent: Option<String> = None;
        let mut calls = HashMap::new();
        let mut counts = std::collections::BTreeMap::new();
        let mut records = 0;
        let context = s.resume_events.as_ref().unwrap_or(&s.events);
        let mut append = |time: i64, kind: &str, provenance: &str, body: Value| -> Result<()> {
            let uuid = native_id(&format!("{id}/{records}"));
            let mut row = json!({"uuid":uuid,"parentUuid":parent,"sessionId":id,"timestamp":iso_ms(time),"type":kind,"provenance":provenance,"cwd":cwd,"version":"0.22.1"});
            row.as_object_mut()
                .unwrap()
                .extend(body.as_object().unwrap().clone());
            serde_json::to_writer(&mut data, &row)?;
            data.push(b'\n');
            parent = Some(uuid);
            records += 1;
            Ok(())
        };
        let mut emitted = 0;
        let mut model_parts = Vec::new();
        for (i, event) in context.iter().enumerate() {
            let time = event
                .time_ms
                .unwrap_or_else(|| s.created_ms.saturating_add(i as i64));
            let mut count = |key: &'static str| *counts.entry(key).or_insert(0usize) += 1;
            let (role, part) = match &event.kind {
                EventKind::Message {
                    role: Role::Developer,
                    text,
                    ..
                } => {
                    count("developer_as_user");
                    (
                        Role::User,
                        json!({"text":format!("[developer context]\n{text}")}),
                    )
                }
                EventKind::Message { role, text, .. } => (*role, json!({"text":text})),
                EventKind::Reasoning { text } => {
                    count("reasoning_as_text");
                    (
                        Role::Assistant,
                        json!({"text":format!("[reasoning]\n{text}")}),
                    )
                }
                EventKind::Compaction {
                    text: Some(text), ..
                } => {
                    count("summary_as_user");
                    (
                        Role::User,
                        json!({"text":format!("[compacted context]\n{text}")}),
                    )
                }
                EventKind::Compaction { .. } => {
                    count("archive_only_compaction");
                    continue;
                }
                EventKind::Meta { .. } => {
                    count("archive_only_meta");
                    continue;
                }
                EventKind::TurnStart | EventKind::TurnEnd { .. } => {
                    count("archive_only_turn_boundary");
                    continue;
                }
                EventKind::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => {
                    ensure!(
                        !call_id.is_empty()
                            && !name.is_empty()
                            && calls.insert(call_id, name).is_none(),
                        "missing or duplicate Qwen tool call"
                    );
                    let args = serde_json::from_str::<Value>(arguments)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| {
                            count("wrapped_arguments");
                            json!({"input":arguments})
                        });
                    (
                        Role::Assistant,
                        json!({"functionCall":{"id":call_id,"name":name,"args":args}}),
                    )
                }
                EventKind::ToolResult { call_id, text } => {
                    let name = calls
                        .remove(call_id)
                        .context("Qwen result without tool call")?;
                    append(
                        time,
                        "tool_result",
                        "tool_result",
                        json!({"message":{"role":"user","parts":[{"functionResponse":{"id":call_id,"name":name,"response":{"output":text}}}]},"toolCallResult":{"callId":call_id,"status":"success","resultDisplay":text}}),
                    )?;
                    emitted += 1;
                    continue;
                }
            };
            if role == Role::Assistant {
                // Parallel tool calls belong to one model turn. Splitting
                // them would place a new model turn before the first result.
                model_parts.push(part);
                if matches!(
                    context.get(i + 1).map(|e| &e.kind),
                    Some(EventKind::ToolCall { .. })
                ) {
                    count("joined_model_parts");
                    continue;
                }
                append(
                    time,
                    "assistant",
                    "assistant_output",
                    json!({"model":"unknown","message":{"role":"model","parts":model_parts}}),
                )?;
                model_parts.clear();
            } else {
                append(
                    time,
                    "user",
                    "real_user",
                    json!({"message":{"role":"user","parts":[part]}}),
                )?;
            }
            emitted += 1;
        }
        ensure!(calls.is_empty(), "unresolved Qwen tool call");
        ensure!(emitted > 0, "no usable Qwen messages");
        if let Some(title) = opts.name.as_ref().or(s.title.as_ref()) {
            append(
                s.updated_ms,
                "system",
                "system",
                json!({"subtype":"custom_title","systemPayload":{"customTitle":title,"titleSource":"manual"}}),
            )?;
        }
        let sidecar = archive(&path);
        let saved = serde_json::to_vec(&Archive {
            session: s.clone(),
            bytes: data.len(),
            sha256: format!("{:x}", Sha256::digest(&data)),
        })?;
        publish(&path, &data, true)?;
        publish(&sidecar, &saved, opts.dry_run)?;
        if !opts.dry_run {
            publish(&path, &data, false)?;
        }
        Ok(WriteOutcome {
            provider: "qwen".into(),
            location: path.to_string_lossy().into_owned(),
            native_id: id,
            extra: json!({"cwd":cwd,"archive":sidecar,"archive_events":s.events.len(),"resume_events":context.len(),"native_records":records,"conversions":counts,"dry_run":opts.dry_run}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, parent: Option<&str>, body: Value) -> Value {
        let mut row = json!({"uuid":id,"sessionId":"session","cwd":"/demo","parentUuid":parent,"timestamp":"2026-08-31T12:00:00Z","version":"0.22.1"});
        row.as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        row
    }
    fn prompt(id: &str, parent: Option<&str>, text: &str) -> Value {
        row(
            id,
            parent,
            json!({"type":"user","message":{"role":"user","parts":[{"text":text}]}}),
        )
    }
    fn transcript(path: &Path, records: &[Value]) {
        fs::write(
            path,
            records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
    }

    #[test]
    fn qwen_active_branch_replacement_and_append() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("source.jsonl");
        transcript(
            &src,
            &[
                prompt("a", None, "old"),
                row(
                    "b",
                    Some("a"),
                    json!({"type":"system","subtype":"chat_compression","systemPayload":{"compressedHistory":[{"role":"user","parts":[{"text":"summary"}]}]}}),
                ),
                prompt("c", Some("b"), "rewound"),
                prompt("d", Some("b"), "active"),
                row(
                    "e",
                    Some("d"),
                    json!({"type":"assistant","message":{"role":"model","parts":[{"thought":true,"text":"private"},{"functionCall":{"id":"f","name":"read_file","args":{"path":"README"}}}]}}),
                ),
                row(
                    "f",
                    Some("e"),
                    json!({"type":"tool_result","message":{"role":"user","parts":[{"functionResponse":{"id":"f","name":"read_file","response":{"output":"hello"}}}]}}),
                ),
            ],
        );
        let source = read_session(&src)?;
        let home = temp.path().join("new");
        let target = Qwen(home.clone());
        let mut opts = WriteOpts {
            dry_run: true,
            name: Some("test".into()),
            cwd: None,
        };
        let preview = target.write(&source, &opts)?;
        assert_eq!(&preview.native_id[14..15], "4");
        assert!(!home.exists());
        opts.dry_run = false;
        let output = target.write(&source, &opts)?;
        assert_eq!(preview.native_id, output.native_id);
        assert_eq!(target.write(&source, &opts)?.native_id, output.native_id);
        assert_eq!(target.discover()?.len(), 1);
        let path = Path::new(&output.location);
        let text = fs::read_to_string(path)?;
        for absent in ["old", "rewound", "private"] {
            assert!(!text.contains(absent));
        }
        let native: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(native[0]["message"]["parts"][0]["text"], "summary");
        assert_eq!(native[1]["message"]["parts"][0]["text"], "active");
        assert_eq!(
            native[3]["message"]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );
        assert_eq!(read_session(path)?.events.len(), source.events.len());
        let mut next = prompt("new", native.last().unwrap()["uuid"].as_str(), "later");
        next["sessionId"] = json!(output.native_id);
        writeln!(fs::OpenOptions::new().append(true).open(path)?, "{next}")?;
        let resumed = read_session(path)?;
        assert_eq!(resumed.events.len(), source.events.len() + 1);
        assert_eq!(resumed.resume_events.unwrap().len(), 5);
        assert!(target.write(&source, &opts).is_err());
        Ok(())
    }
    #[test]
    fn qwen_rejects_incomplete_history() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("bad.jsonl");
        transcript(&path, &[prompt("a", Some("missing"), "text")]);
        assert!(read_session(&path).is_err());
        transcript(
            &path,
            &[
                prompt("a", None, "text"),
                row(
                    "b",
                    Some("a"),
                    json!({"type":"system","subtype":"chat_compression"}),
                ),
            ],
        );
        assert!(read_session(&path).is_err());
        Ok(())
    }
    #[test]
    fn qwen_stream_discovery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let chats = dir.path().join("projects/demo/chats");
        fs::create_dir_all(&chats)?;
        let mut rich = prompt("first", None, "start");
        rich["message"]["parts"] = json!([{"fileData":{}},{"text":"question"}]);
        let rich_path = dir.path().join("rich.jsonl");
        transcript(&rich_path, &[rich]);
        assert_eq!(reference(&rich_path)?.title.as_deref(), Some("question"));
        for i in 0..3 {
            let path = chats.join(format!("{i}.jsonl"));
            transcript(
                &path,
                &[
                    prompt("first", None, "start"),
                    row(
                        "title",
                        Some("first"),
                        json!({"subtype":"custom_title","systemPayload":{"customTitle":"renamed"}}),
                    ),
                    row(
                        "later",
                        Some("title"),
                        json!({"timestamp":"2026-08-31T12:01:00Z","toolOutput":"x".repeat(256000)}),
                    ),
                ],
            );
            fs::OpenOptions::new()
                .append(true)
                .open(&path)?
                .write_all(b"\n{")?;
        }
        let p = provider("qwen", Some(dir.path().into()));
        let mut seen = 0;
        p.discover_stream(&mut |r| {
            seen += 1;
            assert_eq!(r.title.as_deref(), Some("renamed"));
            assert_eq!(r.updated_ms.unwrap() - r.created_ms.unwrap(), 60_000);
            assert_eq!(r.cwd.as_deref(), Some("/demo"));
            false
        })?;
        assert_eq!(seen, 1);
        assert_eq!(p.discover()?.len(), 3);
        Ok(())
    }
}
