//! OpenCode v2. The SQLite layer handles storage and validation. Keep only
//! the prepared context in model-visible messages, with the complete source
//! transcript in session metadata for subsequent migrations.
mod db;

use crate::{ir::*, providers::Provider};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf};

struct OpenCode(PathBuf);
pub fn provider(_: &'static str, home: Option<PathBuf>) -> Box<dyn Provider> {
    Box::new(OpenCode(home.unwrap_or_else(|| {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::util::home().join(".local/share"))
            .join("opencode")
    })))
}
impl Provider for OpenCode {
    fn name(&self) -> &'static str {
        "opencode"
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn discover(&self) -> Result<Vec<SessionRef>> {
        db::discover(&self.0)
    }
    fn discover_stream(&self, emit: &mut dyn FnMut(SessionRef) -> bool) -> Result<()> {
        db::stream(&self.0, None, emit)
    }
    fn children(&self, parent: &SessionRef) -> Result<Vec<SessionRef>> {
        db::children(&self.0, &parent.id)
    }
    fn read(&self, r: &SessionRef) -> Result<Session> {
        decode(&db::read(&self.0, &r.id)?)
    }
    fn write(&self, s: &Session, opts: &WriteOpts) -> Result<WriteOutcome> {
        let (data, extra) = encode(s, opts)?;
        let id = field(&data["info"], "id")?;
        db::write(&self.0, &data, opts.dry_run)?;
        Ok(WriteOutcome {
            provider: self.name().into(),
            native_id: id.into(),
            location: format!("{}#{id}", self.0.join("opencode.db").display()),
            extra,
        })
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .with_context(|| format!("OpenCode: missing or invalid {key}"))
}

fn decode(bundle: &Value) -> Result<Session> {
    let info = &bundle["info"];
    let time = &info["time"];
    let messages = bundle["messages"]
        .as_array()
        .context("missing OpenCode messages")?;
    let mut events = Vec::new();
    let mut resume = None;
    let mut start = 0;
    if let Some(archive) = info["metadata"].get("harness_bridge") {
        let n = archive["message_count"]
            .as_u64()
            .context("missing OpenCode archive count")?;
        start = usize::try_from(n)?;
        ensure!(
            start <= messages.len(),
            "OpenCode imported messages removed"
        );
        ensure!(
            fingerprint(&messages[..start])? == field(archive, "fingerprint")?,
            "OpenCode imported messages differ from archived context"
        );
        events = serde_json::from_value(archive["events"].clone())?;
        resume = serde_json::from_value::<Option<Vec<Event>>>(archive["resume_events"].clone())?;
    }
    for m in &messages[start..] {
        let batch = decode_message(m)?;
        if field(m, "type")? == "compaction" {
            resume = Some(Vec::new());
        }
        if let Some(active) = &mut resume {
            active.extend_from_slice(&batch);
        }
        events.extend(batch);
    }
    Ok(Session {
        source: "opencode".into(),
        id: field(info, "id")?.into(),
        title: info["title"].as_str().map(String::from),
        cwd: Some(field(&info["location"], "directory")?.into()),
        parent_session: info["parentID"].as_str().map(String::from),
        agent_preset: None,
        origin: None,
        created_ms: time["created"]
            .as_i64()
            .context("missing OpenCode creation time")?,
        updated_ms: time["updated"]
            .as_i64()
            .context("missing OpenCode update time")?,
        events,
        resume_events: resume,
        resume_context_unavailable: None,
    })
}

// Hash the semantic projection so that native envelopes can be reserialized
// without letting edits to an imported turn silently revive stale context.
fn fingerprint(messages: &[Value]) -> Result<String> {
    let mut hash = Sha256::new();
    for m in messages {
        hash.update(serde_json::to_vec(&decode_message(m)?)?);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn decode_message(m: &Value) -> Result<Vec<Event>> {
    let at = m["time"]["created"]
        .as_i64()
        .context("missing OpenCode message time")?;
    let mut out = Vec::new();
    let mut push = |kind| out.push(Event::at(Some(at), kind));
    let metadata = |kind: &str, data: &Value| EventKind::Meta {
        kind: format!("opencode-{kind}"),
        data: data.clone(),
    };
    let message = |role, text: String| EventKind::Message {
        role,
        text,
        source_kind: None,
    };
    match field(m, "type")? {
        kind @ ("user" | "system" | "synthetic" | "skill") => {
            let role = if kind == "user" {
                Role::User
            } else {
                Role::Developer
            };
            push(message(role, field(m, "text")?.into()));
            for key in ["files", "skills", "agents"] {
                if let Some(value) = m.get(key) {
                    push(metadata(key, value));
                }
            }
        }
        "assistant" => {
            for part in m["content"]
                .as_array()
                .context("invalid OpenCode assistant content")?
            {
                match field(part, "type")? {
                    "text" => push(message(Role::Assistant, field(part, "text")?.into())),
                    "reasoning" => push(EventKind::Reasoning {
                        text: field(part, "text")?.into(),
                    }),
                    "tool" => {
                        let state = &part["state"];
                        let call_id = field(part, "id")?.to_string();
                        ensure!(state["input"].is_object(), "invalid OpenCode tool input");
                        push(EventKind::ToolCall {
                            call_id: call_id.clone(),
                            name: field(part, "name")?.into(),
                            arguments: state["input"].to_string(),
                        });
                        let text = match field(state, "status")? {
                            "completed" => {
                                let mut chunks = Vec::new();
                                for block in state["content"]
                                    .as_array()
                                    .context("missing OpenCode tool result")?
                                {
                                    match field(block, "type")? {
                                        "text" => chunks.push(field(block, "text")?),
                                        "file" => {
                                            push(metadata("tool-file", block));
                                            chunks.push("[file in archive]");
                                        }
                                        other => bail!("unsupported OpenCode tool result {other}"),
                                    }
                                }
                                chunks.join("\n")
                            }
                            "error" => format!("[error] {}", field(&state["error"], "message")?),
                            other => bail!("incomplete or unsupported OpenCode tool state {other}"),
                        };
                        push(EventKind::ToolResult { call_id, text });
                    }
                    other => bail!("unsupported OpenCode content {other}"),
                }
            }
            if let Some(error) = m.get("error") {
                push(metadata("error", error));
            }
        }
        "compaction" => {
            ensure!(m["status"] == "completed", "incomplete OpenCode compaction");
            let text = [field(m, "summary")?, field(m, "recent")?]
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            ensure!(!text.is_empty(), "empty OpenCode compaction");
            push(EventKind::Compaction {
                id: Some(field(m, "id")?.into()),
                text: Some(text),
            });
        }
        "shell" => push(message(
            Role::User,
            format!(
                "[shell] {}\n{}",
                field(m, "command")?,
                m["output"]["output"].as_str().unwrap_or_default()
            ),
        )),
        kind @ ("idle" | "model-switched" | "agent-switched" | "location-switched") => {
            push(metadata(kind, m))
        }
        other => bail!("unsupported OpenCode message {other}"),
    }
    Ok(out)
}

fn encode(s: &Session, opts: &WriteOpts) -> Result<(Value, Value)> {
    ensure!(
        s.resume_context_unavailable.is_none(),
        "OpenCode requires available resume context"
    );
    let cwd = opts
        .cwd
        .as_ref()
        .or(s.cwd.as_ref())
        .filter(|s| !s.trim().is_empty())
        .context("OpenCode requires a project directory; pass --cwd")?;
    let title = opts
        .name
        .clone()
        .or_else(|| s.title.clone())
        .or_else(|| s.first_user_text().map(|t| t.chars().take(80).collect()))
        .unwrap_or_else(|| "Imported session".into());
    let seed = serde_json::to_vec(&(&s.source, &s.id))?;
    let digest = format!("{:x}", Sha256::digest(seed));
    let id = format!("ses_{}", &digest[..26]);
    let tokens = json!({"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}});
    let context = s.resume_events.as_deref().unwrap_or(&s.events);
    let mut messages = Vec::new();
    let mut archive_only = 0;
    let mut text_tools = 0;
    let mut native_tools = 0;
    let mut reasoning = 0;
    let mut summaries = 0;
    let mut results = HashMap::new();
    for (i, e) in context.iter().enumerate() {
        if let EventKind::ToolResult { call_id, text } = &e.kind {
            ensure!(
                results.insert(call_id, (i, text)).is_none(),
                "duplicate OpenCode result id {call_id}"
            );
        }
    }
    let mut paired = std::collections::HashSet::new();
    for (i, e) in context.iter().enumerate() {
        let at = s.event_ms(e, i as i64);
        let assistant = |content: Value, finish: &str| json!({"type":"assistant","agent":"build","model":{"id":"unknown","providerID":"unknown"},"tokens":tokens,"cost":0,"time":{"created":at,"completed":at},"content":[content],"finish":finish});
        let say = |text: &str| assistant(json!({"type":"text","text":text}), "stop");
        let mut m = match &e.kind {
            EventKind::Message { role, text, .. } => match role {
                Role::User => json!({"type":"user","text":text}),
                Role::Developer => json!({"type":"system","text":text}),
                Role::Assistant => say(text),
            },
            EventKind::Reasoning { text } => {
                reasoning += 1;
                say(&format!("[reasoning] {text}"))
            }
            EventKind::Compaction {
                text: Some(text), ..
            } => {
                summaries += 1;
                json!({"type":"user","text":format!("[compacted context] {text}")})
            }
            EventKind::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                let input = serde_json::from_str::<Value>(arguments)
                    .ok()
                    .filter(Value::is_object);
                let result = results.get(call_id).filter(|(j, _)| *j > i);
                if let (Some(input), Some((j, text))) = (input, result) {
                    ensure!(
                        paired.insert(call_id),
                        "duplicate OpenCode tool id {call_id}"
                    );
                    native_tools += 1;
                    let completed = s.event_ms(&context[*j], *j as i64).max(at);
                    assistant(
                        json!({"type":"tool","name":name,"id":call_id,"time":{"created":at,"completed":completed},
                        "state":{"status":"completed","input":input,"content":[{"type":"text","text":text}]}}),
                        "tool-calls",
                    )
                } else {
                    text_tools += 1;
                    say(&format!("[tool call {call_id}] {name} {arguments}"))
                }
            }
            EventKind::ToolResult { call_id, text } => {
                if paired.contains(call_id) {
                    continue;
                }
                text_tools += 1;
                say(&format!("[tool result {call_id}] {text}"))
            }
            _ => {
                archive_only += 1;
                continue;
            }
        };
        m["id"] = json!(format!("msg_{i:012x}{}", &digest[..14]));
        m["time"]["created"] = json!(at);
        messages.push(m);
    }
    ensure!(!messages.is_empty(), "no readable context for OpenCode");
    let extra = json!({"dry_run":opts.dry_run,"cwd":cwd,"messages":messages.len(),"archive_events":s.events.len(),
        "context_events":context.len(),"archive_only_context_events":archive_only,"tool_pairs":native_tools,
        "tool_events_as_text":text_tools,"reasoning_as_text":reasoning,"summaries_as_user":summaries,
        "resume_command":format!("opencode --session {id}")});
    let mut info = json!({"id":id,"location":{"directory":cwd},"title":title,"agent":"build","projectID":"global","tokens":tokens,"cost":0,
        "time":{"created":s.created_ms,"updated":s.updated_ms},
        "metadata":{"harness_bridge":{"events":s.events,"resume_events":s.resume_events,"fingerprint":fingerprint(&messages)?,"message_count":messages.len()}}});
    if let Some(parent) = &s.parent_session {
        info["parentID"] = json!(parent);
    }
    Ok((json!({"info":info,"messages":messages}), extra))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn native() -> Value {
        json!({"info":{"id":"ses_one","location":{"directory":"/work"},"time":{"created":1,"updated":3}},
            "messages":[{"type":"user","text":"old prompt","time":{"created":1}},
                {"id":"msg_compact","type":"compaction","status":"completed","summary":"retained","recent":"","time":{"created":2}},
                {"type":"assistant","content":[{"type":"tool","id":"call","name":"read","state":{"status":"completed","input":{"path":"a"},"content":[{"type":"text","text":"done"}]}}],"time":{"created":3}}]})
    }
    #[test]
    fn checkpoint_archive_and_append() {
        let src = decode(&native()).unwrap();
        assert_eq!(src.events.len(), 4);
        assert_eq!(src.resume_events.as_ref().unwrap().len(), 3);
        let (mut data, report) = encode(&src, &WriteOpts::default()).unwrap();
        assert_eq!(report["tool_pairs"], 1);
        assert!(!data["messages"].to_string().contains("old prompt"));
        assert_eq!(
            data["messages"][1]["content"][0]["state"]["input"]["path"],
            "a"
        );
        data["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"user","text":"after","time":{"created":4}}));
        let restored = decode(&data).unwrap();
        assert_eq!(restored.events.len(), 5);
        assert_eq!(restored.resume_events.as_ref().unwrap().len(), 4);
        assert_eq!(restored.first_user_text().unwrap(), "old prompt");
        data["messages"][0]["text"] = json!("changed");
        assert!(decode(&data).is_err());
    }
    #[test]
    fn rejects_ambiguous_native_context() {
        let mut data = native();
        data["messages"][1]["summary"] = json!("");
        assert!(decode(&data).is_err());
        data["messages"][1]["summary"] = json!("ok");
        data["messages"][2]["content"][0]["state"]["status"] = json!("running");
        assert!(decode(&data).is_err());
    }
}
