use crate::ir::{Event, EventKind, Role};
use serde_json::Value;
use std::ops::Range;

pub(super) fn resume_events(
    records: &[(Value, Value)],
    ranges: &[Range<usize>],
    events: &[Event],
) -> anyhow::Result<Option<Vec<Event>>> {
    let Some(boundary) = records.iter().rposition(|(_, p)| p["type"] == "compaction") else {
        if records.iter().any(|(m, _)| {
            m.pointer("/semantics/providerVisibility")
                .and_then(Value::as_str)
                == Some("hidden")
        }) {
            return Ok(Some(
                records
                    .iter()
                    .enumerate()
                    .filter(|(_, (m, _))| {
                        m.pointer("/semantics/providerVisibility")
                            .and_then(Value::as_str)
                            != Some("hidden")
                    })
                    .flat_map(|(i, _)| events[ranges[i].clone()].iter().cloned())
                    .collect(),
            ));
        }
        return Ok(None);
    };
    let part = &records[boundary].1;
    let mut context = Vec::new();
    let mut start = boundary + 1;
    if let Some(text) = part["summary"].as_str().filter(|s| !s.trim().is_empty()) {
        context.push(Event::at(
            None,
            EventKind::Message {
                role: Role::User,
                text: text.into(),
                source_kind: Some("compact-summary".into()),
            },
        ));
    } else {
        // Older stores keep the summary as a separate message *after* the
        // boundary with a plain `summary: true`. Current ZCode writes it as a
        // text part of the boundary's own compact-summary message, *before*
        // the boundary part, and flags the message with a summary object.
        // Search after the boundary first, then the boundary's own message,
        // so an in-flight compaction still asks for a retry instead of
        // picking up an earlier compaction's summary.
        let is_summary = |m: &Value, p: &Value| {
            p["type"] == "text" && m["summary"] != Value::Null && m["summary"] != Value::Bool(false)
        };
        let summary = records
            .iter()
            .enumerate()
            .skip(boundary + 1)
            .find(|(_, (m, p))| is_summary(m, p))
            .map(|(i, _)| i)
            .or_else(|| {
                let boundary_message = &records[boundary].0;
                records
                    .iter()
                    .enumerate()
                    .take(boundary)
                    .rev()
                    .find(|(_, (m, p))| m == boundary_message && is_summary(m, p))
                    .map(|(i, _)| i)
            })
            .ok_or_else(|| anyhow::anyhow!("latest ZCode compaction has no persisted summary; retry after source compaction completes"))?;
        context.extend_from_slice(&events[ranges[summary].clone()]);
        start = boundary.max(summary) + 1;
    }
    for i in start..records.len() {
        let (message, _) = &records[i];
        if message
            .pointer("/semantics/providerVisibility")
            .and_then(Value::as_str)
            != Some("hidden")
        {
            context.extend_from_slice(&events[ranges[i].clone()]);
        }
    }
    Ok(Some(context))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn native_summary_message_and_inline_summary_both_replace_the_archive() {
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
        let events = vec![
            message("old"),
            Event::at(
                None,
                EventKind::Compaction {
                    id: None,
                    text: None,
                },
            ),
            message("summary"),
            message("new"),
        ];
        let ranges = vec![0..1, 1..2, 2..3, 3..4];
        let mut records = vec![
            (json!({}), json!({"type":"text"})),
            (json!({}), json!({"type":"compaction"})),
            (json!({"summary":true}), json!({"type":"text"})),
            (json!({}), json!({"type":"text"})),
        ];
        let text =
            serde_json::to_string(&resume_events(&records, &ranges, &events).unwrap()).unwrap();
        assert!(!text.contains("old"));
        assert!(text.contains("summary"));
        assert!(text.contains("new"));
        records[1].1["summary"] = json!("inline checkpoint");
        assert!(
            serde_json::to_string(&resume_events(&records, &ranges, &events).unwrap())
                .unwrap()
                .contains("inline checkpoint")
        );
        records[1].1["summary"] = Value::Null;
        records[2].0["summary"] = json!(false);
        assert!(resume_events(&records, &ranges, &events).is_err());
    }

    #[test]
    fn the_summary_message_precedes_the_visible_boundary_and_uses_an_object_flag() {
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
        let events = vec![
            message("old"),
            // hidden compaction marker that only references the summary
            Event::at(
                None,
                EventKind::Compaction {
                    id: Some("compact_1".into()),
                    text: None,
                },
            ),
            message("summary"),
            // visible boundary part on the compact-summary message
            Event::at(
                None,
                EventKind::Compaction { id: None, text: None },
            ),
            message("new"),
        ];
        let ranges = vec![0..1, 1..2, 2..3, 3..4, 4..5];
        let summary_message = json!({"summary": {"title": "Compact summary", "body": "summary"}});
        let mut records = vec![
            (json!({}), json!({"type":"text"})),
            (
                json!({"semantics": {"providerVisibility": "hidden"}}),
                json!({"type":"compaction","summaryMessageId":"msg_x"}),
            ),
            (summary_message.clone(), json!({"type":"text","text":"summary"})),
            (summary_message, json!({"type":"compaction"})),
            (json!({}), json!({"type":"text"})),
        ];
        let context = resume_events(&records, &ranges, &events).unwrap().unwrap();
        let text = serde_json::to_string(&context).unwrap();
        assert!(!text.contains("old"));
        assert!(text.contains("summary"));
        assert!(text.contains("new"));
        // an in-flight compaction without any summary still asks for a retry
        records[2].0["summary"] = json!(null);
        assert!(resume_events(&records, &ranges, &events).is_err());
    }

    #[test]
    fn legacy_multi_compaction_keeps_the_latest_summary_and_retries_when_pending() {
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
        let compaction = || {
            Event::at(
                None,
                EventKind::Compaction {
                    id: None,
                    text: None,
                },
            )
        };
        let events = vec![
            message("old"),
            compaction(),
            message("s1"),
            compaction(),
            message("s2"),
            message("new"),
        ];
        let ranges = vec![0..1, 1..2, 2..3, 3..4, 4..5, 5..6];
        let summary_message = json!({"summary": true});
        // [b1, s1, b2, s2, tail]: the legacy layout keeps each summary after
        // its boundary as a separate message with a plain `summary: true`
        let records = vec![
            (json!({}), json!({"type":"text"})),
            (json!({}), json!({"type":"compaction"})),
            (summary_message.clone(), json!({"type":"text"})),
            (json!({}), json!({"type":"compaction"})),
            (summary_message, json!({"type":"text"})),
            (json!({}), json!({"type":"text"})),
        ];
        let context = resume_events(&records, &ranges, &events).unwrap().unwrap();
        let text = serde_json::to_string(&context).unwrap();
        assert!(text.contains("s2") && text.contains("new"));
        assert!(!text.contains("s1") && !text.contains("old"));
        // b2 written but s2 pending: an earlier summary must not stand in
        let mut pending = records.clone();
        pending[4].0["summary"] = json!(false);
        assert!(resume_events(&pending, &ranges, &events).is_err());
    }
}
