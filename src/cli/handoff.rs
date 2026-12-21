//! A bounded view of retained conversation data, independent of the native writers.
use crate::ir::{EventKind, Role, Session};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{io::Write, path::Path};

#[derive(Serialize)]
struct Handoff {
    source: String,
    id: String,
    cwd: Option<String>,
    preset: String,
    summary: Option<String>,
    messages: Vec<Message>,
    tools: Vec<Tool>,
    omitted: Omitted,
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    text: String,
}

#[derive(Serialize)]
struct Tool {
    name: String,
    path: Option<String>,
}

#[derive(Default, Serialize)]
struct Omitted {
    messages: usize,
    tools: usize,
}

fn excerpt(text: &str, limit: usize) -> String {
    let mut chars = text
        .chars()
        .filter(|&c| !c.is_control() || matches!(c, '\n' | '\t'));
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

fn path_hint(arguments: &str) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let path = ["file_path", "filePath", "path"]
        .iter()
        .find_map(|k| args[*k].as_str())?;
    if path.trim().is_empty()
        || path.contains("://")
        || path.contains('?')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    Some(excerpt(path, 512))
}

fn inspect(session: &Session, preset: &str) -> Result<Handoff> {
    if let Some(reason) = &session.resume_context_unavailable {
        bail!("retained context unavailable for handoff: {reason}");
    }
    let (message_limit, tool_limit, chars) = match preset {
        "minimal" => (3, 0, 1000),
        "standard" => (10, 5, 2000),
        "verbose" => (20, 10, 4000),
        "full" => (50, 50, 8000),
        _ => bail!("unknown handoff preset {preset:?}"),
    };
    let mut report = Handoff {
        source: excerpt(&session.source, 100),
        id: excerpt(&session.id, 512),
        cwd: session.cwd.as_deref().map(|p| excerpt(p, 1024)),
        preset: preset.into(),
        summary: None,
        messages: vec![],
        tools: vec![],
        omitted: Omitted::default(),
    };
    let events = session.resume_events.as_deref().unwrap_or(&session.events);
    for event in events.iter().rev() {
        match &event.kind {
            EventKind::Compaction {
                text: Some(text), ..
            } if !text.trim().is_empty() => {
                report.summary.get_or_insert_with(|| excerpt(text, chars));
            }
            EventKind::Message {
                role,
                text,
                source_kind,
            } => {
                let text = text.trim();
                // Native imports can encode non-dialogue events as labeled messages.
                if *role == Role::Developer
                    || text.is_empty()
                    || [
                        "[Imported reasoning]",
                        "[reasoning]",
                        "[Imported harness context]",
                        "[developer context]",
                        "[tool call ",
                        "[tool result ",
                    ]
                    .iter()
                    .any(|prefix| text.starts_with(prefix))
                {
                    continue;
                }
                if *role == Role::User {
                    let summary = text
                        .strip_prefix("[compacted context]")
                        .or_else(|| text.strip_prefix("[Compacted context]"))
                        .or_else(|| {
                            (source_kind.as_deref() == Some("compact-checkpoint")).then_some(text)
                        });
                    if let Some(summary) = summary {
                        report
                            .summary
                            .get_or_insert_with(|| excerpt(summary.trim(), chars));
                        continue;
                    }
                }
                if report.messages.len() == message_limit {
                    report.omitted.messages += 1;
                } else {
                    report.messages.push(Message {
                        role: if *role == Role::User {
                            "user"
                        } else {
                            "assistant"
                        },
                        text: excerpt(text, chars),
                    });
                }
            }
            EventKind::ToolCall {
                name, arguments, ..
            } => {
                if report.tools.len() == tool_limit {
                    report.omitted.tools += 1;
                } else {
                    report.tools.push(Tool {
                        name: excerpt(name, 128),
                        path: path_hint(arguments),
                    });
                }
            }
            _ => {}
        }
    }
    report.messages.reverse();
    report.tools.reverse();
    Ok(report)
}

fn markdown(report: &Handoff) -> String {
    // Indent untrusted content so Markdown readers treat it as literal text.
    fn block(text: &str) -> String {
        format!("    {}\n\n", text.replace('\n', "\n    "))
    }
    let mut out = String::from("# Session handoff\n\n");
    out.push_str(&block(&format!("{}  {}", report.source, report.id)));
    if let Some(cwd) = &report.cwd {
        out.push_str(&block(cwd));
    }
    if let Some(summary) = &report.summary {
        out.push_str("## Compaction summary\n\n");
        out.push_str(&block(summary));
    }
    out.push_str("## Recent messages\n\n");
    if report.messages.is_empty() {
        out.push_str("No retained dialogue.\n\n");
    }
    for message in &report.messages {
        out.push_str(if message.role == "user" {
            "### User\n\n"
        } else {
            "### Assistant\n\n"
        });
        out.push_str(&block(&message.text));
    }
    if !report.tools.is_empty() {
        out.push_str("## Recent tool calls and referenced paths\n\n");
        for tool in &report.tools {
            let mut line = tool.name.clone();
            if let Some(path) = &tool.path {
                line.push_str("  ");
                line.push_str(path);
            }
            out.push_str(&block(&line));
        }
    }
    out.push_str(&format!(
        "The {} preset omitted {} earlier messages and {} tool calls.\n",
        report.preset, report.omitted.messages, report.omitted.tools
    ));
    out
}

pub(super) fn run(
    session: &Session,
    preset: &str,
    write_md: Option<&Path>,
    json: bool,
) -> Result<()> {
    let report = inspect(session, preset)?;
    let md = markdown(&report);
    if let Some(path) = write_md {
        let mut file = std::fs::File::create_new(path)
            .with_context(|| format!("cannot create new handoff file {}", path.display()))?;
        file.write_all(md.as_bytes())?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{md}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Event;

    fn session() -> Session {
        let message = |text: &str| {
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
            source: "pi".into(),
            id: "example".into(),
            title: Some("superseded".into()),
            cwd: None,
            agent_preset: None,
            parent_session: None,
            origin: None,
            created_ms: 0,
            updated_ms: 0,
            events: vec![message("superseded")],
            resume_context_unavailable: None,
            resume_events: Some(vec![
                message("[compacted context]\nsummary"),
                message("first"),
                message("second"),
                message("third"),
                message("last"),
                Event::at(
                    None,
                    EventKind::ToolCall {
                        name: "read".into(),
                        call_id: "1".into(),
                        arguments: r#"{"path":"file.rs","command":"secret"}"#.into(),
                    },
                ),
                Event::at(
                    None,
                    EventKind::ToolResult {
                        call_id: "1".into(),
                        text: "secret".into(),
                    },
                ),
                Event::at(
                    None,
                    EventKind::Reasoning {
                        text: "secret".into(),
                    },
                ),
            ]),
        }
    }

    #[test]
    fn presets_select_recent_retained_dialogue() {
        let s = session();
        let minimal = inspect(&s, "minimal").unwrap();
        assert_eq!(minimal.summary.as_deref(), Some("summary"));
        assert_eq!(minimal.messages.len(), 3);
        assert_eq!(minimal.messages[0].text, "second");
        assert_eq!(minimal.messages[2].text, "last");
        assert_eq!(minimal.omitted.messages, 1);
        assert_eq!(minimal.omitted.tools, 1);
        assert!(minimal.tools.is_empty());
        for preset in ["standard", "verbose", "full"] {
            let report = inspect(&s, preset).unwrap();
            assert_eq!(report.tools[0].path.as_deref(), Some("file.rs"));
            for rendered in [markdown(&report), serde_json::to_string(&report).unwrap()] {
                assert!(!rendered.contains("secret"));
                assert!(!rendered.contains("superseded"));
            }
        }
        assert_eq!(excerpt("π😊abc", 3), "π😊…");
    }

    #[test]
    fn empty_or_unavailable_context_never_falls_back_to_archive() {
        let mut s = session();
        s.resume_events = Some(vec![]);
        assert!(inspect(&s, "full").unwrap().messages.is_empty());
        s.resume_context_unavailable = Some("missing checkpoint".into());
        assert!(inspect(&s, "standard").is_err());
    }
}
