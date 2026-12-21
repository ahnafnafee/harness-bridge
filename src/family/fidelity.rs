//! Normalized writer inputs and known native conversions. The two streams
//! need not be subsets of one another (e.g. a replacement checkpoint).
use crate::ir::{Event, EventKind, Role, Session};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn counts(events: &[Event]) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for event in events {
        let kind = match &event.kind {
            EventKind::Message { role, .. } => match role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Developer => "developer",
            },
            EventKind::Reasoning { .. } => "reasoning",
            EventKind::ToolCall { .. } => "tool_call",
            EventKind::ToolResult { .. } => "tool_result",
            EventKind::Compaction { .. } => "compaction",
            EventKind::TurnStart => "turn_start",
            EventKind::TurnEnd { .. } => "turn_end",
            EventKind::Meta { .. } => "meta",
        };
        *counts.entry(kind).or_default() += 1;
    }
    counts
}

// Describe the retained stream only. A writer may separately preserve
// original events in its archive or display history.
fn change(target: &str, event: &EventKind) -> Option<&'static str> {
    use EventKind::*;
    match event {
        Message {
            role: Role::Developer,
            ..
        } => match target {
            "opencode" => Some("developer_as_system"),
            "dsh" => Some("developer_as_context"),
            "claude" => Some("developer_omitted"),
            "qoder" | "pi" | "omp" | "qwen" => Some("developer_as_user_text"),
            "zcode" => Some("developer_as_timeline"),
            "agy" | "agy-ide" => Some("developer_archive_only"),
            _ => None,
        },
        Reasoning { .. } => match target {
            "opencode" | "claude" | "qoder" | "codex" | "pi" | "omp" | "qwen" => {
                Some("reasoning_as_assistant_text")
            }
            "agy" | "agy-ide" => Some("reasoning_archive_only"),
            _ => None,
        },
        Compaction { text: Some(_), .. } => match target {
            "dsh" => Some("summary_as_context"),
            "opencode" | "claude" | "qoder" | "codex" | "agy" | "agy-ide" | "pi" | "omp"
            | "qwen" => Some("summary_as_user_text"),
            _ => None,
        },
        Compaction { text: None, .. }
            if matches!(
                target,
                "opencode" | "claude" | "qoder" | "pi" | "omp" | "qwen" | "agy" | "agy-ide"
            ) =>
        {
            Some("empty_checkpoint_omitted_from_messages")
        }
        Meta { kind, .. } => match (target, kind.as_str()) {
            ("dsh", "goal" | "tool-registry") => Some("meta_as_context"),
            ("codex", "goal" | "tool-registry") => Some("meta_as_developer_text"),
            (
                "claude" | "qoder" | "zcode" | "codex" | "agy" | "agy-ide" | "pi" | "omp" | "qwen"
                | "opencode",
                _,
            ) => Some("meta_omitted_from_messages"),
            _ => None,
        },
        Message { text, .. } if matches!(target, "agy" | "agy-ide") && text.trim().is_empty() => {
            Some("blank_message_archive_only")
        }
        ToolCall { .. } if matches!(target, "agy" | "agy-ide") => Some("tool_call_as_mcp"),
        _ => None,
    }
}

pub(super) fn report(session: &Session, target: &str) -> Value {
    let retained = session.resume_events.as_deref().unwrap_or(&session.events);
    let mut changes = BTreeMap::<_, Vec<usize>>::new();
    for (index, event) in retained.iter().enumerate() {
        if let Some(key) = change(target, &event.kind) {
            changes.entry(key).or_default().push(index);
        }
    }
    json!({"archive": counts(&session.events), "retained": counts(retained),
        "known_changes": changes})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{SessionRef, WriteOpts, WriteOutcome};
    use crate::providers::Provider;

    struct Fixture;
    impl Provider for Fixture {
        fn name(&self) -> &'static str {
            "fixture"
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn discover(&self) -> anyhow::Result<Vec<SessionRef>> {
            Ok(vec![reference("root")])
        }
        fn children(&self, parent: &SessionRef) -> anyhow::Result<Vec<SessionRef>> {
            Ok(if parent.id == "root" {
                vec![reference("child")]
            } else {
                vec![]
            })
        }
        fn read(&self, r: &SessionRef) -> anyhow::Result<Session> {
            Ok(Session {
                source: self.name().into(),
                id: r.id.clone(),
                title: None,
                cwd: None,
                parent_session: None,
                agent_preset: None,
                origin: None,
                created_ms: 0,
                updated_ms: 0,
                events: vec![Event::at(None, EventKind::TurnStart)],
                resume_context_unavailable: None,
                resume_events: Some(vec![
                    Event::at(
                        None,
                        EventKind::Message {
                            role: Role::Developer,
                            text: "sensitive".into(),
                            source_kind: None,
                        },
                    ),
                    Event::at(
                        None,
                        EventKind::Reasoning {
                            text: "private".into(),
                        },
                    ),
                ]),
            })
        }
        fn write(&self, s: &Session, _: &WriteOpts) -> anyhow::Result<WriteOutcome> {
            Ok(WriteOutcome {
                provider: "claude".into(),
                location: String::new(),
                native_id: s.id.clone(),
                extra: json!({}),
            })
        }
    }
    fn reference(id: &str) -> SessionRef {
        SessionRef {
            provider: "fixture".into(),
            id: id.into(),
            title: None,
            cwd: None,
            created_ms: None,
            updated_ms: None,
            locator: String::new(),
            migrated: false,
        }
    }
    #[test]
    fn preview_and_write_account_for_each_members_own_retained_context() {
        let run = |dry_run| {
            crate::family::migrate(
                &Fixture,
                &Fixture,
                reference("root"),
                &WriteOpts {
                    dry_run,
                    ..Default::default()
                },
                true,
                4096,
                Default::default(),
            )
            .unwrap()
            .extra
        };
        let report = run(true);
        assert_eq!(report, run(false));
        let root = &report["fidelity"];
        let child = &report["child_sessions"][0]["extra"]["fidelity"];
        assert_eq!(root["archive"], json!({"turn_start":1,"user":1}));
        assert_eq!(child["archive"], json!({"turn_start":1,"meta":1}));
        for member in [root, child] {
            assert_eq!(member["retained"], json!({"developer":1,"reasoning":1}));
            assert_eq!(
                member["known_changes"],
                json!({"developer_omitted":[0],"reasoning_as_assistant_text":[1]})
            );
        }
    }
}
