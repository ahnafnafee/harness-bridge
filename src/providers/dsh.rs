//! DeepSeek Harness (dsh) provider.
//!
//! Reads `~/.dsh/sessions/<project>/<uuid>/session.v4.jsonl[.zstd]` event
//! transcripts and writes native v4 logs in the destination store's encoding.

use crate::ir::{EventKind, Session, SessionRef, WriteOpts, WriteOutcome};
use crate::util::{read_maybe_zstd, uuid7};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

mod context;
#[cfg(test)]
mod tests;
mod writer;

use context::{decode_events, replay_surface};

pub struct DshProvider {
    pub dsh_home: PathBuf,
    child_index: std::sync::OnceLock<std::collections::HashMap<String, Vec<SessionRef>>>,
}

/// dsh source kinds that represent genuine user-channel input.
const REAL_USER_SOURCES: &[&str] = &["user", "user-approval"];

fn is_real_user(kind: Option<&str>) -> bool {
    match kind {
        None => true,
        Some(k) => REAL_USER_SOURCES.contains(&k),
    }
}

fn canonical_session_id(id: &str) -> &str {
    id.strip_prefix("session-").unwrap_or(id)
}

fn read_session_header(path: &Path) -> anyhow::Result<Option<Value>> {
    use std::io::{BufRead, BufReader};
    let mut input = BufReader::new(std::fs::File::open(path)?);
    let compressed = input.fill_buf()?.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    let mut input: Box<dyn BufRead> = if compressed {
        Box::new(BufReader::new(zstd::stream::read::Decoder::with_buffer(
            input,
        )?))
    } else {
        Box::new(input)
    };
    let mut header = String::new();
    input.read_line(&mut header)?;
    Ok(serde_json::from_str(&header).ok())
}

impl DshProvider {
    pub fn new(dsh_home: PathBuf) -> Self {
        DshProvider {
            dsh_home,
            child_index: std::sync::OnceLock::new(),
        }
    }

    fn projcache_title(cache: &Path, dsh_id: &str) -> Option<String> {
        for name in [format!("{dsh_id}.json"), format!("session-{dsh_id}.json")] {
            let p = cache.join(name);
            if let Ok(txt) = std::fs::read_to_string(&p) {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    if let Some(t) = v.pointer("/record/rows/title/val").and_then(|t| t.as_str()) {
                        if !t.trim().is_empty() {
                            return Some(t.trim().to_string());
                        }
                    }
                }
            }
        }
        None
    }

    /// Port a dsh conversation to a different agent preset: copy the raw
    /// transcript (full event fidelity — telemetry, seeds, everything), rewrite
    /// the header's id + agentPreset, and clone the session's projcache entry
    /// with the preset row patched so the desktop list shows it under the
    /// target preset. Idempotent: same source + preset -> same new session id.
    pub fn port_preset(
        &self,
        src: &SessionRef,
        target_preset: &str,
        opts: &WriteOpts,
    ) -> anyhow::Result<WriteOutcome> {
        if !self
            .dsh_home
            .join(".agent-presets")
            .join(target_preset)
            .is_dir()
        {
            anyhow::bail!(
                "preset '{target_preset}' is not installed as a directory preset under {}. \
                 Directory presets are what the dsh CLI reads; install it (or run its sync.mjs for the desktop app) first.",
                self.dsh_home.join(".agent-presets").display()
            );
        }
        let text = read_maybe_zstd(Path::new(&src.locator))?;
        let mut lines = text.lines();
        let mut header: Value = serde_json::from_str(
            lines
                .next()
                .ok_or_else(|| anyhow::anyhow!("empty dsh transcript"))?,
        )?;
        if header.get("type").and_then(|t| t.as_str()) != Some("session") {
            anyhow::bail!("unexpected dsh transcript header");
        }
        let created_ms = header
            .get("createdAt")
            .and_then(|t| t.as_i64())
            .unwrap_or(0);
        let body = lines.collect::<Vec<_>>();

        // deterministic per (source session, target preset)
        let new_id = uuid7(
            created_ms,
            &format!("dsh-port|{}|{}", src.id, target_preset),
        );

        header["id"] = json!(new_id);
        header["agentPreset"] = json!(target_preset);
        let mut out = vec![header.to_string()];
        out.extend(body.iter().map(|s| s.to_string()));

        if !opts.dry_run {
            // transcript: same project dir as the source, compressed like dsh writes
            // locator = <home>/sessions/<project-slug>/<session-id>/session.v4.jsonl[.zstd]
            let project_dir = Path::new(&src.locator)
                .parent()
                .and_then(|p| p.parent())
                .ok_or_else(|| anyhow::anyhow!("bad locator"))?;
            let dst_dir = project_dir.join(&new_id);
            std::fs::create_dir_all(&dst_dir)?;
            let dst = dst_dir.join("session.v4.jsonl.zstd");
            let compressed = zstd::stream::encode_all(out.join("\n").as_bytes(), 3)?;
            std::fs::write(&dst, &compressed)?;

            // projcache: clone the source's entry with the preset row patched
            let proj_dir = self
                .dsh_home
                .join("storages")
                .join("session_projcache")
                .join("sessions");
            for name in [
                format!("{}.json", src.id),
                format!("session-{}.json", src.id),
            ] {
                let p = proj_dir.join(&name);
                if let Ok(txt) = std::fs::read_to_string(&p) {
                    if let Ok(mut v) = serde_json::from_str::<Value>(&txt) {
                        if let Some(val) = v.pointer_mut("/record/rows/agentPreset/val") {
                            *val = json!(target_preset);
                        }
                        if let Some(name) = &opts.name {
                            if let Some(val) = v.pointer_mut("/record/rows/title/val") {
                                *val = json!(name);
                            }
                        }
                        let dst_proj = proj_dir.join(format!("{new_id}.json"));
                        std::fs::write(&dst_proj, serde_json::to_string_pretty(&v)?)?;
                        break;
                    }
                }
            }

            // desktop wrapper: the desktop app's sidebar lists only `session-<uuid>`
            // registry sessions (workspace.json tables.workspaces[].sessionIds + a
            // prefixed projcache + a transcript dir of the same name). Create all
            // three so the port shows up without hand-editing. The wrapper's
            // transcript header is rewritten to native desktop shape (top-level,
            // no parent linkage).
            let desktop_uuid = uuid7(
                created_ms,
                &format!("dsh-port-desktop|{}|{}", src.id, target_preset),
            );
            let desktop_id = format!("session-{desktop_uuid}");
            let mut desktop_header = header.clone();
            desktop_header["id"] = json!(desktop_id);
            desktop_header["isSeeded"] = json!(false);
            desktop_header["delegationDepth"] = json!(0);
            if let Some(obj) = desktop_header.as_object_mut() {
                obj.remove("parentSession");
                obj.remove("origin");
            }
            let mut desktop_out = vec![desktop_header.to_string()];
            desktop_out.extend(out.iter().skip(1).cloned());
            let dst_desktop_dir = project_dir.join(&desktop_id);
            std::fs::create_dir_all(&dst_desktop_dir)?;
            let desktop_compressed =
                zstd::stream::encode_all(desktop_out.join("\n").as_bytes(), 3)?;
            std::fs::write(
                dst_desktop_dir.join("session.v4.jsonl.zstd"),
                &desktop_compressed,
            )?;
            for name in [
                format!("{}.json", src.id),
                format!("session-{}.json", src.id),
            ] {
                let p = proj_dir.join(&name);
                if let Ok(txt) = std::fs::read_to_string(&p) {
                    if let Ok(mut v) = serde_json::from_str::<Value>(&txt) {
                        if let Some(val) = v.pointer_mut("/record/rows/agentPreset/val") {
                            *val = json!(target_preset);
                        }
                        if let Some(name) = &opts.name {
                            if let Some(val) = v.pointer_mut("/record/rows/title/val") {
                                *val = json!(name);
                            }
                        }
                        // surface the port at the top of the recency-sorted sidebar:
                        // its original lastPromptAt is days old and buries it
                        if let Some(val) = v.pointer_mut("/record/rows/sessionListMetadata/val") {
                            val["lastPromptAt"] = json!(std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0));
                        }
                        // subagent-born transcripts carry isSeeded/inheritedEventCount;
                        // the desktop hides subagent-classified sessions from the sidebar,
                        // so the wrapper must present as top-level
                        if let Some(identity) = v.pointer_mut("/record/identity") {
                            identity["isSeeded"] = json!(false);
                            identity["inheritedEventCount"] = json!(0);
                        }
                        let dst_proj = proj_dir.join(format!("{desktop_id}.json"));
                        std::fs::write(&dst_proj, serde_json::to_string_pretty(&v)?)?;
                        break;
                    }
                }
            }
            let ws_path = self.dsh_home.join("storages").join("workspace.json");
            let mut registered_ws = false;
            if let Ok(txt) = std::fs::read_to_string(&ws_path) {
                if let Ok(mut ws) = serde_json::from_str::<Value>(&txt) {
                    let cwd_str = header
                        .get("cwd")
                        .and_then(|c| c.as_str())
                        .unwrap_or_default();
                    let ws_list = ws
                        .pointer_mut("/tables/workspaces")
                        .and_then(|w| w.as_object_mut());
                    if let Some(workspaces) = ws_list {
                        let entry = workspaces
                            .values_mut()
                            .find(|v| v.get("path").and_then(|p| p.as_str()) == Some(cwd_str));
                        if let Some(entry) = entry {
                            if let Some(ids) =
                                entry.get_mut("sessionIds").and_then(|s| s.as_array_mut())
                            {
                                if !ids.iter().any(|i| i.as_str() == Some(desktop_id.as_str())) {
                                    ids.push(json!(desktop_id));
                                }
                                registered_ws = true;
                            }
                        }
                    }
                    if registered_ws {
                        let bak = ws_path.with_extension("json.bak-harness-bridge");
                        if !bak.exists() {
                            let _ = std::fs::copy(&ws_path, &bak);
                        }
                        let _ = std::fs::write(&ws_path, serde_json::to_string(&ws)?);
                    }
                }
            }

            Ok(WriteOutcome {
                provider: "dsh".into(),
                location: dst.to_string_lossy().to_string(),
                native_id: new_id,
                extra: json!({
                    "preset": target_preset,
                    "events": out.len(),
                    "desktop_session_id": desktop_id,
                    "registered_in_desktop": registered_ws,
                    "note": "raw transcript copy with header agentPreset rewritten; projcache cloned; desktop wrapper registered in workspace.json (restart the dsh desktop to see it)",
                }),
            })
        } else {
            Ok(WriteOutcome {
                provider: "dsh".into(),
                location: "(dry run)".into(),
                native_id: new_id,
                extra: json!({"preset": target_preset, "events": out.len(), "dry_run": true}),
            })
        }
    }
}

impl super::Provider for DshProvider {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn name(&self) -> &'static str {
        "dsh"
    }

    fn discover(&self) -> anyhow::Result<Vec<SessionRef>> {
        let mut out = Vec::new();
        self.discover_stream(&mut |session| {
            out.push(session);
            true
        })?;
        // Keep project/session directory order for callers collecting the full list.
        out.sort_by(|a, b| Path::new(&a.locator).cmp(Path::new(&b.locator)));
        Ok(out)
    }

    fn discover_stream(&self, emit: &mut dyn FnMut(SessionRef) -> bool) -> anyhow::Result<()> {
        let root = self.dsh_home.join("sessions");
        let cache = self.dsh_home.join("storages/session_projcache/sessions");
        let cache = cache.is_dir().then_some(cache);
        for proj in std::fs::read_dir(root)?.flatten() {
            if !proj.path().is_dir() {
                continue;
            }
            for s in std::fs::read_dir(proj.path())?.flatten() {
                let folder_name = s.file_name().to_string_lossy().to_string();
                let dsh_id = canonical_session_id(&folder_name);
                if dsh_id.len() != 36 || dsh_id.chars().filter(|c| *c == '-').count() != 4 {
                    continue;
                }
                let directory = s.path();
                let transcript = [
                    "session.v4.jsonl.zstd",
                    "session.v4.jsonl",
                    "session.v3.jsonl.zstd",
                    "session.v3.jsonl",
                    "session.jsonl.zstd",
                    "session.jsonl",
                ]
                .iter()
                .map(|f| directory.join(f))
                .find(|p| p.exists());
                let Some(transcript) = transcript else {
                    continue;
                };
                let title = cache
                    .as_deref()
                    .and_then(|p| Self::projcache_title(p, dsh_id));
                if !emit(SessionRef {
                    provider: "dsh".into(),
                    id: dsh_id.to_owned(),
                    title,
                    cwd: None,
                    created_ms: None,
                    updated_ms: None,
                    locator: transcript.to_string_lossy().to_string(),
                    migrated: false,
                }) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn read(&self, r: &SessionRef) -> anyhow::Result<Session> {
        let text = read_maybe_zstd(Path::new(&r.locator))?;
        let mut lines = text.lines();
        let header: Value = serde_json::from_str(
            lines
                .next()
                .ok_or_else(|| anyhow::anyhow!("empty dsh transcript"))?,
        )?;
        if header.get("type").and_then(|t| t.as_str()) != Some("session") {
            anyhow::bail!("unexpected dsh transcript header");
        }

        let mut events: Vec<(i64, Value)> = Vec::new();
        for ln in lines {
            if let Ok(v) = serde_json::from_str::<Value>(ln) {
                let t = v.get("time").and_then(|t| t.as_i64()).unwrap_or(0);
                events.push((t, v));
            }
        }
        let created_ms = events.iter().map(|(t, _)| *t).min().unwrap_or(0);
        let updated_ms = events.iter().map(|(t, _)| *t).max().unwrap_or(0);

        let (evs, title) = decode_events(&events);
        let resume_events = replay_surface(&events)?.map(|surface| decode_events(&surface).0);
        anyhow::ensure!(resume_events.is_some() || !evs.iter().any(|e| matches!(e.kind, EventKind::Compaction { .. })),
            "compacted DSH transcript has no authoritative surface operations; refusing to replay superseded history");

        Ok(Session {
            source: "dsh".into(),
            id: r.id.clone(),
            title: title.or_else(|| r.title.clone()),
            cwd: header
                .get("cwd")
                .and_then(|c| c.as_str())
                .map(str::to_string),
            agent_preset: header
                .get("agentPreset")
                .and_then(|c| c.as_str())
                .map(str::to_string),
            parent_session: header
                .get("parentSession")
                .and_then(|c| c.as_str())
                .map(|id| canonical_session_id(id).to_string()),
            origin: header
                .get("origin")
                .and_then(|c| c.as_str())
                .map(str::to_string),
            created_ms,
            updated_ms,
            events: evs,
            resume_events,
            resume_context_unavailable: None,
        })
    }

    fn children(&self, parent: &SessionRef) -> anyhow::Result<Vec<SessionRef>> {
        // Cache parent links for one CLI conversion instead of scanning every
        // transcript again for each member of the saved family.
        if self.child_index.get().is_none() {
            let mut index: std::collections::HashMap<String, Vec<SessionRef>> =
                std::collections::HashMap::new();
            for reference in self.discover()? {
                if let Some(header) = read_session_header(Path::new(&reference.locator))? {
                    if let Some(parent_id) = header.get("parentSession").and_then(Value::as_str) {
                        index
                            .entry(canonical_session_id(parent_id).to_string())
                            .or_default()
                            .push(reference);
                    }
                }
            }
            let _ = self.child_index.set(index);
        }
        Ok(self
            .child_index
            .get()
            .and_then(|index| index.get(parent.id.as_str()))
            .cloned()
            .unwrap_or_default())
    }

    fn write(&self, s: &Session, opts: &WriteOpts) -> anyhow::Result<WriteOutcome> {
        writer::write(&self.dsh_home, s, opts)
    }
}
