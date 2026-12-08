use crate::ir::{Event, EventKind, Role, Session, WriteOpts, WriteOutcome};
use crate::util::uuid7;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Jsonl,
    Zstd,
}

impl Encoding {
    fn filename(self) -> &'static str {
        match self {
            Self::Jsonl => "session.v4.jsonl",
            Self::Zstd => "session.v4.jsonl.zstd",
        }
    }
}

fn artifact_encoding(name: &str) -> Option<Encoding> {
    let (stem, encoding) = if let Some(stem) = name.strip_suffix(".jsonl.zstd") {
        (stem, Encoding::Zstd)
    } else {
        (name.strip_suffix(".jsonl")?, Encoding::Jsonl)
    };
    (stem == "session"
        || stem
            .strip_prefix("session.v")
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())))
    .then_some(encoding)
}

fn directories(path: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut directories = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            directories.push(entry.path());
        }
    }
    Ok(directories)
}

fn store_encoding(root: &Path) -> Result<Encoding> {
    let mut encoding = None;
    for project in directories(root)? {
        for session in directories(&project)? {
            for entry in fs::read_dir(session)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                let name = entry.file_name();
                let Some(found) = name.to_str().and_then(artifact_encoding) else {
                    continue;
                };
                if encoding.is_some_and(|prior| prior != found) {
                    bail!("DSH session store {} already mixes JSONL and Zstandard logs; repair it before importing", root.display());
                }
                encoding = Some(found);
            }
        }
    }
    Ok(encoding.unwrap_or(Encoding::Zstd))
}

fn project_key(cwd: Option<&str>) -> String {
    let Some(cwd) = cwd else {
        return "_no-cwd".into();
    };
    let mut readable = String::new();
    let mut separator = false;
    for code in cwd.encode_utf16() {
        match char::from_u32(code.into()) {
            Some('/' | '\\' | ':') => {
                if !separator {
                    readable.push('-');
                }
                separator = true;
            }
            Some(ch) if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') => {
                readable.push(ch);
                separator = false;
            }
            _ => {
                use std::fmt::Write as _;
                write!(readable, "~{code:04X}").expect("writing to String");
                separator = false;
            }
        }
    }
    let slug = readable.trim_start_matches('-');
    let slug = if slug.is_empty() { "root" } else { slug };
    format!("--{}--", &slug[..slug.len().min(251)])
}

struct Log<'a> {
    id: &'a str,
    rows: Vec<Value>,
    surface: Vec<usize>,
    time: i64,
    turn: usize,
    step: usize,
    open: bool,
}

impl<'a> Log<'a> {
    fn new(id: &'a str, time: i64) -> Self {
        Self {
            id,
            rows: Vec::new(),
            surface: Vec::new(),
            time,
            turn: 0,
            step: 0,
            open: false,
        }
    }

    fn at(&mut self, time: i64) {
        self.time = self.time.max(time);
    }

    fn add(&mut self, kind: &str, data: Value) -> usize {
        let seq = self.rows.len();
        self.rows
            .push(json!({"type":kind,"seq":seq,"time":self.time,"data":data}));
        seq
    }

    fn append(&mut self, kind: &str, data: Value) -> usize {
        let seq = self.add(kind, data);
        self.rows[seq]["surfaceOp"] = json!("append");
        if kind != "system/message" {
            self.surface.push(seq);
        }
        seq
    }

    fn message(&self, role: &str, source: Value, content: Vec<Value>) -> Value {
        let id = uuid7(
            self.time,
            &format!("{}|message|{}", self.id, self.rows.len()),
        );
        json!({"id":id,"role":role,"source":source,"content":content})
    }

    fn begin_turn(&mut self) {
        if self.open {
            return;
        }
        self.open = true;
        self.turn += 1;
        self.step = 0;
        self.add("turn/start", json!({"turn":self.turn}));
        if self.turn == 1 {
            // Reserve the first surface node for DSH's own system prompt on resume.
            self.start_step();
            let message = self.message("system", json!({"kind":"system-prompt"}), vec![]);
            self.append(
                "system/message",
                json!({"turn":self.turn,"step":self.step,"message":message}),
            );
            self.end_step();
        }
    }

    fn close_turn(&mut self) {
        if self.open {
            self.add(
                "turn/end",
                json!({"turn":self.turn,"reason":{"kind":"completed"}}),
            );
            self.open = false;
        }
    }

    fn start_step(&mut self) {
        self.step += 1;
        self.add("step/start", json!({"turn":self.turn,"step":self.step}));
    }

    fn end_step(&mut self) {
        self.add("step/end", json!({"turn":self.turn,"step":self.step}));
    }

    fn user(&mut self, kind: &str, text: &str) {
        self.begin_turn();
        let message = self.message("user", json!({"kind":kind}), vec![text_block(text)]);
        self.append("user/message", message);
    }

    fn assistant(&mut self, content: Vec<Value>) {
        let message = self.message(
            "assistant",
            json!({"kind":"model","provider":"harness-bridge","model":"imported-history"}),
            content,
        );
        self.append(
            "assistant/message",
            json!({"turn":self.turn,"step":self.step,"message":message,"stream":[]}),
        );
    }

    fn assistant_step(&mut self, content: Vec<Value>) {
        if !content.is_empty() {
            self.begin_turn();
            self.start_step();
            self.assistant(content);
            self.end_step();
        }
    }

    fn tool_step(
        &mut self,
        name: &str,
        arguments: &str,
        time: i64,
        output: &str,
        mut content: Vec<Value>,
    ) {
        self.begin_turn();
        self.start_step();
        let id = uuid7(self.time, &format!("{}|call|{}", self.id, self.rows.len()));
        content.push(json!({"type":"tool-call","id":id,"name":name,"arguments":arguments}));
        self.assistant(content);
        let call_seq = self.add("tool/call", json!({"turn":self.turn,"step":self.step,"callId":id,"name":name,"arguments":arguments}));
        self.at(time);
        let mut result = self.message(
            "tool",
            json!({"kind":"tool","callId":id}),
            vec![text_block(output)],
        );
        result["toolCallId"] = json!(id);
        result["isError"] = json!(false);
        let seq = self.append(
            "tool/result",
            json!({"turn":self.turn,"step":self.step,"message":result}),
        );
        self.rows[seq]["sourceEventSeqs"] = json!([call_seq]);
        self.end_step();
    }

    fn checkpoint(&mut self) {
        if self.surface.is_empty() {
            return;
        }
        self.begin_turn();
        let seqs = std::mem::take(&mut self.surface);
        let message = self.message(
            "user",
            json!({"kind":"harness-bridge-context"}),
            vec![text_block(
                "The retained migration context follows. Earlier entries are archival.",
            )],
        );
        let seq = self.append("user/message", message);
        self.rows[seq]["surfaceOp"] =
            json!({"op":"replace","startSeq":seqs[0],"endSeq":seqs[seqs.len()-1]});
        self.rows[seq]["sourceEventSeqs"] = json!(seqs);
        self.close_turn();
    }
}

fn text_block(text: &str) -> Value {
    json!({"type":"text","text":text})
}

/// Match tool results within each source turn. A truncated or orphaned operation is displayed
/// as text because DSH cannot replay an incomplete native tool lifecycle.
fn tool_pairs(events: &[Event]) -> HashMap<usize, usize> {
    let mut calls = HashMap::new();
    let mut matched = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        match &event.kind {
            EventKind::TurnStart | EventKind::TurnEnd { .. } => calls.clear(),
            EventKind::ToolCall { call_id, name, .. } if !name.is_empty() => {
                calls.insert(call_id.as_str(), index);
            }
            EventKind::ToolResult { call_id, .. } => {
                if let Some(call) = calls.remove(call_id.as_str()) {
                    matched.insert(call, index);
                }
            }
            _ => {}
        }
    }
    matched
}

fn append_history(log: &mut Log<'_>, session: &Session, events: &[Event]) {
    let pairs = tool_pairs(events);
    let paired_results: HashSet<usize> = pairs.values().copied().collect();
    let mut reasoning = Vec::new();
    let explicit_turns = events
        .iter()
        .any(|event| matches!(event.kind, EventKind::TurnStart));
    let mut replied = false;
    for (index, event) in events.iter().enumerate() {
        log.at(session.event_ms(event, index as i64));
        match &event.kind {
            EventKind::TurnStart => {
                log.assistant_step(std::mem::take(&mut reasoning));
                log.close_turn();
                log.begin_turn();
                replied = false;
            }
            EventKind::TurnEnd { .. } => {
                log.assistant_step(std::mem::take(&mut reasoning));
                log.close_turn();
                replied = false;
            }
            EventKind::Message {
                role: Role::User,
                text,
                ..
            } => {
                log.assistant_step(std::mem::take(&mut reasoning));
                if replied && !explicit_turns {
                    log.close_turn();
                }
                log.user("user", text);
                replied = false;
            }
            EventKind::Message {
                role: Role::Developer,
                text,
                source_kind,
            } => {
                log.assistant_step(std::mem::take(&mut reasoning));
                if source_kind.as_deref() == Some("harness-bridge-context") {
                    log.user("harness-bridge-context", text);
                } else {
                    log.user(
                        "harness-bridge-context",
                        &format!("Imported conversation context:\n{text}"),
                    );
                }
            }
            EventKind::Message {
                role: Role::Assistant,
                text,
                ..
            } => {
                let mut content = std::mem::take(&mut reasoning);
                content.push(text_block(text));
                log.assistant_step(content);
                replied = true;
            }
            EventKind::Reasoning { text } => {
                reasoning.push(json!({"type":"reasoning","text":text}))
            }
            EventKind::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                if let Some(result_index) = pairs.get(&index) {
                    let result = &events[*result_index];
                    if let EventKind::ToolResult { text, .. } = &result.kind {
                        log.tool_step(
                            name,
                            arguments,
                            session.event_ms(result, *result_index as i64),
                            text,
                            std::mem::take(&mut reasoning),
                        );
                    }
                } else {
                    let mut content = std::mem::take(&mut reasoning);
                    content.push(text_block(&format!(
                        "Imported tool call {name} ({call_id}):\n{arguments}"
                    )));
                    log.assistant_step(content);
                }
            }
            EventKind::ToolResult { call_id, text } if !paired_results.contains(&index) => {
                log.assistant_step(vec![text_block(&format!(
                    "Imported tool result ({call_id}):\n{text}"
                ))]);
            }
            EventKind::Compaction {
                text: Some(text), ..
            } => {
                log.assistant_step(std::mem::take(&mut reasoning));
                log.user(
                    "harness-bridge-context",
                    &format!("Imported conversation summary:\n{text}"),
                );
            }
            EventKind::Meta { kind, data } if matches!(kind.as_str(), "goal" | "tool-registry") => {
                log.assistant_step(std::mem::take(&mut reasoning));
                log.user(
                    "harness-bridge-context",
                    &format!("Imported {kind} record:\n{data}"),
                );
            }
            _ => {}
        }
    }
    log.assistant_step(reasoning);
    log.close_turn();
}

fn encode(header: &Value, events: &[Value], encoding: Encoding) -> Result<Vec<u8>> {
    let mut head = serde_json::to_vec(header)?;
    head.push(b'\n');
    let mut body = Vec::new();
    for event in events {
        serde_json::to_writer(&mut body, event)?;
        body.push(b'\n');
    }
    if encoding == Encoding::Jsonl {
        head.extend(body);
        return Ok(head);
    }
    // DSH scans the first, checksummed frame independently to list a session.
    let mut compressed = Vec::new();
    for frame in [&head, &body].into_iter().filter(|frame| !frame.is_empty()) {
        let mut encoder = zstd::stream::write::Encoder::new(&mut compressed, 3)?;
        encoder.include_checksum(true)?;
        encoder.write_all(frame)?;
        encoder.finish()?;
    }
    Ok(compressed)
}

/// The desktop workspace sidebar lists `storages/workspace.json`
/// `tables.workspaces[].sessionIds` and takes each title from the session's
/// `storages/session_projcache/sessions/<id>.json` entry, so an imported
/// session that only has a transcript folder never shows up under its
/// project. Register the import the way the app registers its own sessions.
/// Legacy imports used the bare id next to the bare transcript folder, so
/// follow that convention instead of inventing a `session-` prefixed twin.
fn register(dsh_home: &Path, id: &str, cwd: &str, title: Option<&str>, updated_ms: i64) -> Result<()> {
    let storages = dsh_home.join("storages");

    // projcache entry: patch the display rows and keep everything the
    // desktop may already have written (telemetry, presets, model choice).
    let cache_dir = storages.join("session_projcache").join("sessions");
    let cache_path = cache_dir.join(format!("{id}.json"));
    let mut record = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| json!({"record": {}}));
    {
        let rows = record
            .as_object_mut()
            .expect("JSON object")
            .entry("record".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("record object")
            .entry("rows".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("rows object");
        if let Some(title) = title {
            let row = rows.entry("title".to_string()).or_insert_with(|| json!({}));
            if row
                .get("val")
                .and_then(Value::as_str)
                .is_none_or(|val| val.trim().is_empty())
            {
                row["ver"] = json!(1);
                row["seq"] = json!(0);
                row["val"] = json!(title);
            }
        }
        let working_directory = rows
            .entry("workingDirectory".to_string())
            .or_insert_with(|| json!({}));
        if working_directory.get("val").and_then(Value::as_str).is_none() {
            working_directory["ver"] = json!(1);
            working_directory["seq"] = json!(0);
            working_directory["val"] = json!(cwd);
        }
        let metadata = rows
            .entry("sessionListMetadata".to_string())
            .or_insert_with(|| json!({}));
        metadata["ver"] = json!(1);
        metadata["seq"] = json!(0);
        let value = metadata
            .as_object_mut()
            .expect("metadata object")
            .entry("val".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("metadata object");
        value.insert("blank".to_string(), json!(false));
        let prior = value.get("lastPromptAt").and_then(Value::as_i64).unwrap_or(0);
        value.insert("lastPromptAt".to_string(), json!(prior.max(updated_ms)));
    }
    fs::create_dir_all(&cache_dir)?;
    fs::write(&cache_path, serde_json::to_string_pretty(&record)?)?;

    // workspace registry: join (or create) the workspace of the destination
    // directory, case-insensitively, and keep a first backup like the preset
    // port does.
    let workspace_path = storages.join("workspace.json");
    let mut store = fs::read_to_string(&workspace_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| {
            json!({
                "unit": {"name": "workspace", "version": 2},
                "global": {"initialized": true, "workspaceIds": [], "archivedSessionIds": [], "pinnedSessionIds": []},
                "tables": {"workspaces": {}}
            })
        });
    let now = chrono::DateTime::from_timestamp_millis(updated_ms)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(|| updated_ms.to_string());
    let workspace_key = {
        let normalize = |path: &str| {
            path.trim_end_matches(['\\', '/'])
                .replace('\\', "/")
                .to_lowercase()
        };
        let want = normalize(cwd);
        let root = store.as_object_mut().expect("JSON object");
        let workspaces = root
            .entry("tables".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("tables object")
            .entry("workspaces".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("workspaces object");
        let workspace_key = workspaces
            .iter()
            .find(|(_, entry)| {
                entry
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|path| normalize(path) == want)
            })
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| uuid7(updated_ms, &format!("dsh-workspace|{cwd}")));
        let workspace = workspaces
            .entry(workspace_key.clone())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("workspace object");
        if workspace.get("path").is_none() {
            workspace.insert("path".to_string(), json!(cwd));
            // A cwd string can carry another platform's separators (a Windows
            // path imported on Linux), so the project folder is the last
            // segment by either separator, not only the native one.
            let title = cwd
                .trim_end_matches(['\\', '/'])
                .rsplit(['\\', '/'])
                .next()
                .filter(|segment| !segment.is_empty())
                .unwrap_or(cwd);
            workspace.insert("title".to_string(), json!(title));
            workspace.insert("createdAt".to_string(), json!(now));
        }
        workspace.insert("updatedAt".to_string(), json!(now));
        let sessions = workspace
            .entry("sessionIds".to_string())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("sessionIds array");
        if !sessions.iter().any(|entry| {
            entry.as_str() == Some(id)
                || entry
                    .as_str()
                    .is_some_and(|entry| entry.strip_prefix("session-") == Some(id))
        }) {
            sessions.push(json!(id));
        }
        workspace_key
    };
    {
        let root = store.as_object_mut().expect("JSON object");
        let global = root
            .entry("global".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("global object");
        global.insert("initialized".to_string(), json!(true));
        let workspace_ids = global
            .entry("workspaceIds".to_string())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("workspaceIds array");
        if !workspace_ids
            .iter()
            .any(|entry| entry.as_str() == Some(workspace_key.as_str()))
        {
            workspace_ids.push(json!(workspace_key));
        }
    }
    fs::create_dir_all(&storages)?;
    let backup = workspace_path.with_extension("json.bak-harness-bridge");
    if !backup.exists() {
        let _ = fs::copy(&workspace_path, &backup);
    }
    fs::write(&workspace_path, serde_json::to_string_pretty(&store)?)?;
    debug_assert!(!workspace_key.is_empty());
    Ok(())
}

fn publish(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("DSH log has no parent directory")?;
    fs::create_dir_all(dir)?;
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    pending.write_all(data)?;
    pending.as_file().sync_all()?;
    match pending.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            if fs::read(path)? == data {
                Ok(())
            } else {
                bail!(
                    "DSH session {} already exists with different history",
                    path.display()
                )
            }
        }
        Err(err) => Err(err.into()),
    }
}

pub(super) fn write(dsh_home: &Path, session: &Session, opts: &WriteOpts) -> Result<WriteOutcome> {
    let cwd = opts
        .cwd
        .as_deref()
        .or(session.cwd.as_deref())
        .filter(|path| !path.is_empty());
    let id = uuid7(session.created_ms, &format!("dsh-import|{}", session.id));
    let root = dsh_home.join("sessions");
    let encoding = store_encoding(&root)?;
    let path = root
        .join(project_key(cwd))
        .join(&id)
        .join(encoding.filename());
    let mut header = json!({
        "type":"session","version":4,"id":id,"createdAt":session.created_ms.max(0),
        "isSeeded":false,"delegationDepth":0
    });
    if let Some(cwd) = cwd {
        header["cwd"] = json!(cwd);
    }
    if let Some(preset) = &session.agent_preset {
        header["agentPreset"] = json!(preset);
    }
    if let Some(parent) = &session.parent_session {
        let depth = session
            .events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::Meta { kind, data } if kind == "migration-parent-depth" => {
                    data["depth"].as_u64()
                }
                _ => None,
            })
            .unwrap_or(1);
        header["parentSession"] = json!(parent);
        header["origin"] = json!("subagent");
        header["delegationDepth"] = json!(depth);
    }

    let mut log = Log::new(&id, session.created_ms.max(0));
    append_history(&mut log, session, &session.events);
    if let Some(resume) = &session.resume_events {
        log.at(session.updated_ms);
        log.checkpoint();
        append_history(&mut log, session, resume);
    }
    let title = opts
        .name
        .as_deref()
        .or(session.title.as_deref())
        .map(str::trim)
        .filter(|title| !title.is_empty());
    if let Some(title) = title {
        log.add(
            "session/title",
            json!({"title":title,"messageSeqs":[],"source":{"kind":"user"}}),
        );
    }
    if !opts.dry_run {
        let data = encode(&header, &log.rows, encoding)?;
        publish(&path, &data)?;
        if let Some(cwd) = cwd {
            register(dsh_home, &id, cwd, title, session.updated_ms.max(0))?;
        }
    }
    let event_count = log.rows.len();
    Ok(WriteOutcome {
        provider: "dsh".into(),
        location: path.to_string_lossy().into_owned(),
        native_id: id,
        extra: json!({"events":event_count,"compression":if encoding==Encoding::Zstd {"zstd"} else {"none"}}),
    })
}
