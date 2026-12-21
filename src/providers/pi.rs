//! Pi and Oh My Pi v3 append-only session trees.
use super::Provider;
use crate::{
    ir::*,
    util::{home, iso_ms, uuid7},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

struct Pi {
    name: &'static str,
    root: PathBuf,
}

pub fn provider(name: &'static str, dir: Option<PathBuf>) -> Box<dyn Provider> {
    // Both clients can use PI_CODING_AGENT_DIR. Never let the same
    // environment variable merge their incompatible journals by default.
    let root = dir
        .or_else(|| match name {
            "pi" => std::env::var_os("PI_CODING_AGENT_DIR")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            _ => None,
        })
        .unwrap_or_else(|| home().join(format!(".{name}/agent")))
        .join("sessions");
    Box::new(Pi { name, root })
}

const ARCHIVE: &str = "harness-bridge.archive.v1";
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing Pi journal field {k}"))
}
fn time(v: &Value) -> Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(field(v, "timestamp")?)?.timestamp_millis())
}
fn message(role: Role, text: &str) -> EventKind {
    EventKind::Message {
        role,
        text: text.into(),
        source_kind: None,
    }
}

fn decode(row: &Value, out: &mut Vec<Event>) -> Result<()> {
    let ts = Some(time(row)?);
    let mut push = |kind| out.push(Event::at(ts, kind));
    match field(row, "type")? {
        "compaction" => push(EventKind::Compaction {
            id: Some(field(row, "id")?.into()),
            text: Some(field(row, "summary")?.into()),
        }),
        "branch_summary" => push(message(
            Role::User,
            &format!("[branch summary]\n{}", field(row, "summary")?),
        )),
        "session_info" => {}
        "custom" if row["customType"] == ARCHIVE => {}
        "message" | "custom_message" => {
            let (m, role) = if row["type"] == "custom_message" {
                (row, "user")
            } else {
                let m = &row["message"];
                (m, field(m, "role")?)
            };
            if role == "bashExecution" {
                if m["excludeFromContext"] != true {
                    push(message(
                        Role::User,
                        &format!(
                            "$ {}\n{}",
                            field(m, "command")?,
                            m["output"].as_str().context("missing bash output")?
                        ),
                    ));
                }
                return Ok(());
            }
            let blocks = &m["content"];
            let text = |v: &Value| -> Result<String> {
                if let Some(s) = v.as_str() {
                    return Ok(s.into());
                }
                let mut parts = vec![];
                for b in v.as_array().context("invalid Pi content")? {
                    ensure!(
                        b["type"] == "text",
                        "unsupported Pi content block {}",
                        b["type"]
                    );
                    parts.push(b["text"].as_str().context("invalid Pi text")?);
                }
                Ok(parts.join("\n"))
            };
            match role {
                "user" | "system" => push(message(
                    if role == "user" {
                        Role::User
                    } else {
                        Role::Developer
                    },
                    &text(blocks)?,
                )),
                "toolResult" => push(EventKind::ToolResult {
                    call_id: field(m, "toolCallId")?.into(),
                    text: text(blocks)?,
                }),
                "assistant" => {
                    for b in blocks.as_array().context("invalid Pi assistant content")? {
                        push(match field(b, "type")? {
                            "text" => message(
                                Role::Assistant,
                                b["text"].as_str().context("missing assistant text")?,
                            ),
                            "thinking" => EventKind::Reasoning {
                                text: b["thinking"]
                                    .as_str()
                                    .context("missing thinking text")?
                                    .into(),
                            },
                            "toolCall" => EventKind::ToolCall {
                                call_id: field(b, "id")?.into(),
                                name: field(b, "name")?.into(),
                                arguments: serde_json::to_string(
                                    b["arguments"].as_object().context("invalid Pi arguments")?,
                                )?,
                            },
                            other => anyhow::bail!("unsupported Pi assistant block {other}"),
                        })
                    }
                }
                other => anyhow::bail!("unsupported Pi role {other}"),
            }
        }
        kind @ ("model_change" | "thinking_level_change" | "custom" | "label") => {
            push(EventKind::Meta {
                kind: format!("pi-{kind}"),
                data: row.clone(),
            })
        }
        other => anyhow::bail!("unsupported Pi entry {other}"),
    }
    Ok(())
}

fn rows(path: &Path) -> Result<Vec<Value>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(|s| Ok(serde_json::from_str(s)?))
        .collect()
}
fn header(rows: &[Value]) -> Result<(&Value, &[Value])> {
    let offset = usize::from(rows.first().is_some_and(|r| r["type"] == "title"));
    let h = rows.get(offset).context("missing Pi session")?;
    ensure!(h["type"] == "session", "invalid Pi session header");
    Ok((h, &rows[offset + 1..]))
}
fn title(rows: &[Value]) -> Option<String> {
    rows.iter()
        .rev()
        .find(|r| r["type"] == "session_info")
        .and_then(|r| r["name"].as_str())
        .or_else(|| rows.first()?.get("title")?.as_str())
        .filter(|t| !t.is_empty())
        .map(String::from)
}

fn parse(name: &str, rows: &[Value]) -> Result<Session> {
    let (h, entries) = header(rows)?;
    ensure!(
        h["version"] == 3,
        "unsupported {name} session version {} (expected v3)",
        h["version"]
    );
    let mut index = HashMap::new();
    let mut parents = vec![];
    for (i, e) in entries.iter().enumerate() {
        let p = match e.get("parentId") {
            Some(Value::Null) => None,
            _ => Some(
                *index
                    .get(field(e, "parentId")?)
                    .context("missing or cyclic Pi parent")?,
            ),
        };
        parents.push(p);
        ensure!(
            index.insert(field(e, "id")?, i).is_none(),
            "duplicate Pi entry ID"
        );
    }
    let mut branch = vec![];
    let mut cursor = entries.len().checked_sub(1);
    while let Some(i) = cursor {
        branch.push(&entries[i]);
        cursor = parents[i];
    }
    branch.reverse();
    // Model input follows the latest compaction, then retained entries before it,
    // then new activity. Only the current leaf's ancestors are in this conversation.
    let mut active = vec![];
    let start = if let Some(i) = branch.iter().rposition(|e| e["type"] == "compaction") {
        let first = field(branch[i], "firstKeptEntryId")?;
        let from = branch[..=i]
            .iter()
            .position(|e| e["id"] == first)
            .context("invalid Pi compaction anchor")?;
        decode(branch[i], &mut active)?;
        for e in &branch[from..i] {
            if e["type"] != "compaction" {
                decode(e, &mut active)?
            }
        }
        i + 1
    } else {
        0
    };
    for e in &branch[start..] {
        decode(e, &mut active)?
    }
    let mut events = vec![];
    for e in &branch {
        if e["type"] == "custom" && e["customType"] == ARCHIVE {
            events = serde_json::from_value(e["data"]["events"].clone())?;
        } else {
            decode(e, &mut events)?
        }
    }
    let created_ms = time(h)?;
    Ok(Session {
        source: name.into(),
        id: field(h, "id")?.into(),
        cwd: Some(field(h, "cwd")?.into()),
        title: title(rows),
        agent_preset: None,
        parent_session: h["bridgeParentId"]
            .as_str()
            .or_else(|| h["parentSession"].as_str())
            .map(String::from),
        origin: None,
        created_ms,
        updated_ms: entries.last().map(time).transpose()?.unwrap_or(created_ms),
        events,
        resume_events: Some(active),
        resume_context_unavailable: None,
    })
}

impl Provider for Pi {
    fn name(&self) -> &'static str {
        self.name
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn discover(&self) -> Result<Vec<SessionRef>> {
        let mut refs = vec![];
        if !self.root.try_exists()? {
            return Ok(refs);
        }
        for bucket in fs::read_dir(&self.root)? {
            let bucket = bucket?;
            if !bucket.file_type()?.is_dir() {
                continue;
            }
            for file in fs::read_dir(bucket.path())? {
                let file = file?;
                let path = file.path();
                if !file.file_type()?.is_file() || path.extension().is_none_or(|e| e != "jsonl") {
                    continue;
                }
                let Ok(records) = rows(&path) else { continue };
                let Ok((h, entries)) = header(&records) else {
                    continue;
                };
                let Ok(id) = field(h, "id") else { continue };
                refs.push(SessionRef {
                    provider: self.name.into(),
                    id: id.into(),
                    cwd: h["cwd"].as_str().map(String::from),
                    title: title(&records).or_else(|| {
                        entries.iter().find(|e| e["message"]["role"] == "user")?["message"]
                            ["content"]
                            .as_str()
                            .map(|s| s.chars().take(100).collect())
                    }),
                    created_ms: time(h).ok(),
                    updated_ms: entries.last().and_then(|e| time(e).ok()),
                    locator: path.display().to_string(),
                    migrated: entries.iter().any(|e| e["customType"] == ARCHIVE),
                });
            }
        }
        Ok(refs)
    }
    fn children(&self, parent: &SessionRef) -> Result<Vec<SessionRef>> {
        let mut children = vec![];
        for r in self.discover()? {
            let records = rows(Path::new(&r.locator))?;
            let (h, _) = header(&records)?;
            if h["bridgeParentId"] == parent.id || h["parentSession"] == parent.locator {
                children.push(r)
            }
        }
        Ok(children)
    }
    fn read(&self, r: &SessionRef) -> Result<Session> {
        let s = parse(self.name, &rows(Path::new(&r.locator))?)?;
        ensure!(s.id == r.id, "Pi session changed after discovery");
        Ok(s)
    }
    fn write(&self, s: &Session, opts: &WriteOpts) -> Result<WriteOutcome> {
        write(self, s, opts)
    }
}
fn bucket(cwd: &str, omp: bool) -> String {
    let encode = |s: &str| s.replace(['/', '\\', ':'], "-");
    if omp {
        for (root, prefix) in [(home(), "-"), (std::env::temp_dir(), "-tmp")] {
            if let Ok(rel) = Path::new(cwd).strip_prefix(root) {
                let suffix = encode(&rel.to_string_lossy());
                return if suffix.is_empty() {
                    prefix.into()
                } else if prefix == "-" {
                    format!("-{suffix}")
                } else {
                    format!("-tmp-{suffix}")
                };
            }
        }
    }
    format!("--{}--", encode(cwd.trim_start_matches(['/', '\\'])))
}

fn title_slot(title: &str, ts: &str) -> Result<Value> {
    let mut text: String = title.chars().take(256).collect();
    loop {
        let mut slot = json!({"type":"title","v":1,"title":text,"updatedAt":ts,"pad":""});
        if !title.is_empty() {
            slot["source"] = json!("user")
        }
        let len = serde_json::to_vec(&slot)?.len() + 1;
        if len <= 256 {
            slot["pad"] = json!(" ".repeat(256 - len));
            return Ok(slot);
        }
        text.pop().context("invalid OMP title slot")?;
    }
}

fn assistant(blocks: Vec<Value>) -> Value {
    json!({"role":"assistant","api":"openai-completions","provider":"imported","model":"unknown",
        "stopReason":if blocks.iter().any(|b|b["type"]=="toolCall"){"toolUse"}else{"stop"},
        "usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,
                 "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},
        "content":blocks})
}

fn write(p: &Pi, s: &Session, opts: &WriteOpts) -> Result<WriteOutcome> {
    let cwd = opts
        .cwd
        .as_ref()
        .or(s.cwd.as_ref())
        .filter(|x| !x.trim().is_empty())
        .context("Pi needs a workspace. Supply --cwd")?;
    let title = opts
        .name
        .as_ref()
        .or(s.title.as_ref())
        .map(String::as_str)
        .unwrap_or_default();
    let id = uuid7(
        s.created_ms,
        &serde_json::to_string(&(p.name, &s.source, &s.id, cwd))?,
    );
    let ts = iso_ms(s.created_ms);
    let omp = p.name == "omp";
    let dir = p.root.join(bucket(cwd, omp));
    let path = dir.join(format!("{}_{id}.jsonl", ts.replace([':', '.'], "-")));
    let mut bytes = vec![];
    let mut h = json!({"type":"session","id":id,"version":3,"timestamp":ts,"cwd":cwd});
    if let Some(parent) = &s.parent_session {
        h["bridgeParentId"] = json!(parent);
        if let Some(location) = s.events.iter().rev().find_map(|e| match &e.kind {
            EventKind::Meta { kind, data } if kind == "migration-parent-depth" => {
                data["location"].as_str()
            }
            _ => None,
        }) {
            h["parentSession"] = json!(location)
        }
    }
    let mut truncated = false;
    if omp {
        let slot = title_slot(title, &ts)?;
        if !title.is_empty() {
            h["title"] = slot["title"].clone();
            h["titleSource"] = json!("user");
            truncated = slot["title"] != title;
        }
        writeln!(&mut bytes, "{slot}")?;
    }
    writeln!(&mut bytes, "{h}")?;
    let mut seq = 0usize;
    let mut parent = Value::Null;
    let mut append = |mut row: Value, ms: i64| -> Result<()> {
        seq += 1;
        row["id"] = json!(format!("{seq:08x}"));
        row["timestamp"] = json!(iso_ms(ms));
        row["parentId"] = parent.take();
        parent = row["id"].clone();
        writeln!(&mut bytes, "{row}")?;
        Ok(())
    };
    let mut pending = HashMap::new();
    let active = s.resume_events.as_ref().unwrap_or(&s.events);
    let (mut archive_only, mut reasoning, mut developer, mut summaries) = (0, 0, 0, 0);
    for (i, e) in active.iter().enumerate() {
        let ms = e.time_ms.unwrap_or(s.created_ms);
        let mut m = match &e.kind {
            EventKind::Message {
                role: Role::Assistant,
                text,
                ..
            } => assistant(vec![json!({"type":"text","text":text})]),
            EventKind::Message {
                role: Role::User,
                text,
                ..
            } => json!({"role":"user","content":text}),
            EventKind::Message {
                role: Role::Developer,
                text,
                ..
            } => {
                developer += 1;
                json!({"role":"user","content":format!("[developer context]\n{text}")})
            }
            EventKind::Reasoning { text } => {
                reasoning += 1;
                assistant(vec![
                    json!({"type":"text","text":format!("[reasoning]\n{text}")}),
                ])
            }
            EventKind::Compaction {
                text: Some(text), ..
            } => {
                summaries += 1;
                json!({"role":"user","content":format!("[compacted context]\n{text}")})
            }
            EventKind::ToolCall { .. } => {
                if i > 0 && matches!(active[i - 1].kind, EventKind::ToolCall { .. }) {
                    continue;
                }
                // A provider can issue several calls in one assistant message.
                // Splitting the calls makes some clients synthesize missing results.
                let mut blocks = vec![];
                for next in &active[i..] {
                    let EventKind::ToolCall {
                        call_id,
                        name,
                        arguments,
                    } = &next.kind
                    else {
                        break;
                    };
                    let args: Value =
                        serde_json::from_str(arguments).context("invalid Pi tool arguments")?;
                    ensure!(
                        args.is_object()
                            && !call_id.is_empty()
                            && !name.is_empty()
                            && pending.insert(call_id, name).is_none(),
                        "invalid or duplicate Pi tool call at event {}",
                        i + blocks.len()
                    );
                    blocks
                        .push(json!({"type":"toolCall","id":call_id,"name":name,"arguments":args}));
                }
                assistant(blocks)
            }
            EventKind::ToolResult { call_id, text } => {
                let name = pending
                    .remove(call_id)
                    .context("Pi tool result without a matching call")?;
                json!({"role":"toolResult","toolCallId":call_id,"toolName":name,"isError":false,"content":[{"type":"text","text":text}]})
            }
            _ => {
                archive_only += 1;
                continue;
            }
        };
        m["timestamp"] = json!(ms);
        append(json!({"type":"message","message":m}), ms)?;
    }
    ensure!(pending.is_empty(), "Pi tool call without a result");
    ensure!(archive_only < active.len(), "no resumable Pi messages");
    append(
        json!({"type":"custom","customType":ARCHIVE,"data":{"events":s.events}}),
        s.updated_ms,
    )?;
    if !omp && !title.is_empty() {
        append(json!({"type":"session_info","name":title}), s.updated_ms)?
    }
    if path.try_exists()? {
        ensure!(
            fs::read(&path)? == bytes,
            "destination Pi session changed. Refusing to overwrite {}",
            path.display()
        );
    } else if !opts.dry_run {
        fs::create_dir_all(&dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(&bytes)?;
        file.persist_noclobber(&path)?;
    }
    Ok(WriteOutcome {
        provider: p.name.into(),
        native_id: id,
        location: path.display().to_string(),
        extra: json!({"events":s.events.len(),"resume_events":active.len(),"entries":seq,"dry_run":opts.dry_run,
        "conversion":{"resume_archive_only":archive_only,"reasoning_as_text":reasoning,"developer_as_user":developer,"summary_as_user":summaries,"title_truncated":truncated}}),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn journal() -> Vec<Value> {
        let mut records = vec![
            json!({"type":"session","version":3,"id":"source","cwd":"/src"}),
            json!({"type":"message","id":"a","parentId":null,"message":{"role":"user","content":"old"}}),
            json!({"type":"message","id":"b","parentId":"a","message":{"role":"user","content":"wrong branch"}}),
            json!({"type":"message","id":"c","parentId":"a","message":{"role":"user","content":"kept"}}),
            json!({"type":"compaction","id":"d","parentId":"c","summary":"summary","firstKeptEntryId":"c","tokensBefore":42}),
            json!({"type":"message","id":"e","parentId":"d","message":{"role":"assistant","content":[{"type":"text","text":"new"}]}}),
        ];
        for e in &mut records {
            e["timestamp"] = json!(iso_ms(1234567890000))
        }
        records
    }
    #[test]
    fn branch_and_compaction() {
        let mut r = journal();
        let s = parse("pi", &r).unwrap();
        assert_eq!(s.events.len(), 4);
        assert_eq!(s.first_user_text().unwrap(), "old");
        let a = s.resume_events.unwrap();
        assert_eq!(a.len(), 3);
        assert!(matches!(a[0].kind, EventKind::Compaction { .. }));
        assert!(matches!(&a[1].kind,EventKind::Message{text,..} if text=="kept"));
        r[4]["firstKeptEntryId"] = json!("b");
        assert!(parse("omp", &r).is_err());
        r[4]["firstKeptEntryId"] = json!("d");
        assert_eq!(parse("omp", &r).unwrap().resume_events.unwrap().len(), 2);
        r[3]["parentId"] = json!("e");
        assert!(parse("pi", &r).is_err());
    }
    #[test]
    fn parallel_calls_stay_together_and_require_results() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = provider("pi", Some(dir.path().to_owned()));
        let mut s = parse("pi", &journal())?;
        let active = s.resume_events.as_mut().unwrap();
        for id in ["a", "b"] {
            active.push(Event::at(
                None,
                EventKind::ToolCall {
                    call_id: id.into(),
                    name: "list".into(),
                    arguments: "{}".into(),
                },
            ));
        }
        assert!(p.write(&s, &WriteOpts::default()).is_err());
        assert!(!dir.path().join("sessions").exists());
        for id in ["b", "a"] {
            s.resume_events.as_mut().unwrap().push(Event::at(
                None,
                EventKind::ToolResult {
                    call_id: id.into(),
                    text: format!("output {id}"),
                },
            ));
        }
        let target = p.write(&s, &WriteOpts::default())?;
        let records = rows(Path::new(&target.location))?;
        let call = &records[4]["message"];
        assert_eq!(call["stopReason"], "toolUse");
        assert_eq!(call["content"][1]["id"], "b");
        assert_eq!(records[5]["message"]["toolCallId"], "b");
        assert_eq!(parse("pi", &records)?.resume_events.unwrap().len(), 7);
        Ok(())
    }

    #[test]
    fn isolated_native_journals_preserve_archive_and_later_turns() -> Result<()> {
        for name in ["pi", "omp"] {
            let dir = tempfile::tempdir()?;
            let p = provider(name, Some(dir.path().to_owned()));
            let mut s = parse("pi", &journal())?;
            s.title = Some("🚀".repeat(200));
            let mut opts = WriteOpts {
                dry_run: true,
                ..Default::default()
            };
            let preview = p.write(&s, &opts)?;
            assert!(!dir.path().join("sessions").exists());
            opts.dry_run = false;
            let target = p.write(&s, &opts)?;
            assert_eq!(preview.native_id, target.native_id);
            assert_eq!(p.write(&s, &opts)?.location, target.location);
            opts.cwd = Some("/another".into());
            opts.dry_run = true;
            assert_ne!(p.write(&s, &opts)?.native_id, target.native_id);
            let r = p.discover()?.pop().unwrap();
            assert!(r.migrated);
            let path = Path::new(&target.location);
            let records = rows(path)?;
            if name == "omp" {
                assert_eq!(fs::read(path)?.iter().position(|c| *c == 10), Some(255));
                assert_eq!(records[0]["title"], records[1]["title"]);
            }
            let mut appended = journal()[1].clone();
            appended["parentId"] = records.last().unwrap()["id"].clone();
            appended["message"]["content"] = json!("after import");
            let mut f = fs::OpenOptions::new().append(true).open(path)?;
            writeln!(&mut f, "{appended}")?;
            drop(f);
            let loaded = p.read(&r)?;
            assert_eq!(loaded.events.len(), 5);
            let active = loaded.resume_events.unwrap();
            assert_eq!(active.len(), 4);
            assert!(matches!(&active[3].kind,EventKind::Message{text,..} if text=="after import"));
            assert!(p.write(&s, &WriteOpts::default()).is_err());
        }
        Ok(())
    }
}
