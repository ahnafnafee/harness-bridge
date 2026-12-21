//! agy (Google Antigravity) provider for the `agy` CLI and the Antigravity IDE.
//!
//! Both applications keep the same layout under `~/.gemini/`:
//! `antigravity-cli/` for the CLI and `antigravity/` for the IDE. A store has
//! `conversation_summaries.db` (the index), `conversations/<id>.db` (one
//! trajectory of protobuf `gemini_coder.Step` rows) and
//! `brain/<id>/.system_generated/logs/transcript(_full)?.jsonl` (plain JSON
//! history). Reading prefers the transcripts and falls back to a heuristic
//! protobuf decode when they are missing.
//!
//! Writing builds each step from the schemas embedded in `agy.exe` (checked
//! against Antigravity CLI 1.5.26): user input (type 14), planner response (15)
//! and generic tool steps (132). No template conversation is needed. Tool calls
//! are stored as imported external (`call_mcp_tool`) calls. A source harness's
//! thought signatures cannot be carried over, so none is written. Reasoning
//! stays in the migration archive only.

use crate::ir::{Event, EventKind, Role, Session, SessionRef, WriteOpts, WriteOutcome};
use crate::util::uuid7;
use rusqlite::types::Value as SqlValue;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::PathBuf;

// CortexStepType
const STEP_USER_INPUT: i64 = 14;
const STEP_PLANNER_RESPONSE: i64 = 15;
const STEP_GENERIC: i64 = 132;
// CortexStepStatus
const STATUS_PENDING: u64 = 1;
const STATUS_RUNNING: u64 = 2;
const STATUS_DONE: u64 = 3;
const STATUS_GENERATING: u64 = 8;
// CortexStepSource
const SOURCE_MODEL: u64 = 2;
const SOURCE_USER_EXPLICIT: u64 = 4;
// CortexComponentSource
const TOOL_SOURCE_CUSTOMIZATION: u64 = 2;
// CortexTrajectoryType / CortexTrajectorySource
const TRAJECTORY_TYPE_CASCADE: i64 = 4;
const TRAJECTORY_SOURCE_CASCADE_CLIENT: i64 = 1;
const TRAJECTORY_SOURCE_CLI: i64 = 17;
const INTERACTION_MODE_INTERACTIVE: u64 = 1;
const STOP_REASON_STOP_PATTERN: u64 = 2;
/// The function Antigravity defines for every external (MCP) tool.
const IMPORT_TOOL_NAME: &str = "call_mcp_tool";
const MCP_TOOL_TYPE: &str = "type.googleapis.com/exa.cortex.core.tools.McpTool";
/// Tool outputs above this size keep a preview in the step and a full copy on disk.
const INLINE_OUTPUT_CHARS: usize = 16_384;
const PREVIEW_HEAD_CHARS: usize = 6_000;
const PREVIEW_TAIL_CHARS: usize = 2_000;

const CONVERSATION_SCHEMA: &str = "
create table if not exists `trajectory_meta` (`trajectory_id` text,`cascade_id` text,`trajectory_type` integer,`source` integer,primary key (`trajectory_id`));
create table if not exists `steps` (`idx` integer,`step_type` integer not null default 0,`status` integer not null default 0,`has_subtrajectory` numeric not null default false,`metadata` blob,`error_details` blob,`permissions` blob,`task_details` blob,`render_info` blob,`step_payload` blob,`step_format` integer not null default 0,primary key (`idx`));
create index if not exists `idx_steps_status` on `steps`(`status`);
create index if not exists `idx_steps_step_type` on `steps`(`step_type`);
create table if not exists `gen_metadata` (`idx` integer,`data` blob,`size` integer not null default 0,primary key (`idx`));
create table if not exists `executor_metadata` (`idx` integer,`data` blob,primary key (`idx`));
create table if not exists `parent_references` (`idx` integer,`data` blob,primary key (`idx`));
create table if not exists `trajectory_metadata_blob` (`id` text default \"main\",`data` blob,primary key (`id`));
create table if not exists `battle_mode_infos` (`idx` integer,`data` blob,primary key (`idx`));";

const SUMMARIES_SCHEMA: &str = "
create table if not exists `conversation_summaries` (`conversation_id` text,`title` text not null default \"\",`preview` text not null default \"\",`step_count` integer not null default 0,`last_modified_time` datetime not null,`workspace_uris` text not null,`status` text not null default \"\",`source` text not null default \"\",`project_id` text not null default \"\",`agent_name` text not null default \"\",`parent_conversation_id` text not null default \"\",`nesting_depth` integer not null default 0,`battle_id` text not null default \"\",`winning_conversation_id` text not null default \"\",`not_fully_idle` numeric not null default false,`killed` numeric not null default false,`last_user_input_time` datetime not null,`last_user_input_step_index` integer not null default -1,`app_data_dir` text not null default \"\",`raw_summary` blob,`group_id` text not null default \"\",primary key (`conversation_id`));
create table if not exists `conversation_parents` (conversation_id text primary key, parent_id text not null) without rowid;";

/// Which Antigravity application owns the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// `~/.gemini/antigravity-cli`: conversations of the `agy` CLI.
    Cli,
    /// `~/.gemini/antigravity`: conversations that the Antigravity IDE lists.
    Ide,
}

pub struct AgyProvider {
    pub agy_dir: PathBuf,
    pub flavor: Flavor,
}

impl AgyProvider {
    pub fn new(agy_dir: PathBuf) -> Self {
        AgyProvider {
            agy_dir,
            flavor: Flavor::Cli,
        }
    }

    pub fn ide(agy_dir: PathBuf) -> Self {
        AgyProvider {
            agy_dir,
            flavor: Flavor::Ide,
        }
    }

    fn summaries_db(&self) -> PathBuf {
        self.agy_dir.join("conversation_summaries.db")
    }

    fn provider_name(&self) -> &'static str {
        match self.flavor {
            Flavor::Cli => "agy",
            Flavor::Ide => "agy-ide",
        }
    }

    fn brain_ts(ms: i64) -> String {
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
            .unwrap_or_else(chrono::Utc::now)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }
}

fn parse_agy_ts(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.timestamp_millis())
}

/// SQLite datetime text in the form Antigravity writes (Go time, UTC).
fn sql_ts(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y-%m-%d %H:%M:%S%.6f+00:00")
        .to_string()
}

/// 32 hex characters, the shape of Antigravity's content ids.
fn hex_id(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let mut out = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// `file:///` URI for a local path. `:` stays literal, as in the CLI's rows.
fn file_uri(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    // one leading slash belongs to the URI: `/home/u` and `/C:/x` both lose it
    let trimmed = normalized.strip_prefix('/').unwrap_or(&normalized);
    let mut out = String::from("file:///");
    for byte in trimmed.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Bytes of text with its `%XX` sequences decoded.
fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let escaped = bytes[i + 1..i + 3]
                .is_ascii()
                .then(|| String::from_utf8_lossy(&bytes[i + 1..i + 3]).to_string())
                .and_then(|pair| u8::from_str_radix(&pair, 16).ok());
            if let Some(value) = escaped {
                decoded.push(value);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    decoded
}

/// Local path of a workspace URI, in the form the other harnesses record.
/// The index keeps `file:///D:/work`; the desktop app also writes an encoded
/// drive letter (`file:///d%3A/work`) and `%20` for spaces.
fn workspace_path(uri: &str) -> String {
    let trimmed = uri.strip_prefix("file:").unwrap_or(uri);
    // `//` opens the authority; an empty authority means a local path, and
    // `file://server/share` names a network share
    let (rest, share) = match trimmed.strip_prefix("//") {
        Some(rest) => (rest, !rest.starts_with('/')),
        None => (trimmed, false),
    };
    let mut path = String::from_utf8_lossy(&percent_decode(rest)).replace('\\', "/");
    let drive = |p: &str| {
        p.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic())
            && p.as_bytes().get(1) == Some(&b':')
    };
    // `/C:/x` is the URI form of the drive path `C:/x`
    if let Some(rest) = path.strip_prefix('/').filter(|rest| drive(rest)) {
        path = rest.to_string();
    }
    if drive(&path) {
        path = format!(
            "{}{}",
            (path.as_bytes()[0] as char).to_ascii_uppercase(),
            &path[1..]
        );
    }
    // only a drive path or a share has Windows separators; a POSIX path keeps
    // its own form on every platform
    if !cfg!(windows) || (!share && !drive(&path)) {
        return path;
    }
    if share {
        format!("\\\\{}", path.replace('/', "\\"))
    } else {
        path.replace('/', "\\")
    }
}

/// Lowercase, decoded path of a workspace URI, for tolerant comparisons.
fn normalize_uri(uri: &str) -> String {
    let lower = uri.trim().to_lowercase();
    let rest = ["file:///", "file://", "file:"]
        .iter()
        .find_map(|prefix| lower.strip_prefix(prefix))
        .unwrap_or(&lower);
    let path = String::from_utf8_lossy(&percent_decode(rest)).replace('\\', "/");
    let path = path
        .strip_prefix('/')
        .filter(|p| p.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(&path);
    path.trim_end_matches('/').to_string()
}

// ---------------------------------------------------------------------------
// protobuf wire format
// ---------------------------------------------------------------------------

fn read_varint(buf: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0;
    loop {
        let b = *buf.get(i)?;
        i += 1;
        result |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some((result, i));
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn enc_varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

/// Generic protobuf wire-format walker (no schema): returns (field, wire, value).
/// Only length-delimited values are returned.
fn wire_fields(buf: &[u8]) -> Vec<(u64, u64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < buf.len() {
        let (tag, ni) = match read_varint(buf, i) {
            Some(v) => v,
            None => break,
        };
        i = ni;
        let field = tag >> 3;
        let wire = tag & 7;
        match wire {
            0 => match read_varint(buf, i) {
                Some((_, ni)) => i = ni,
                None => break,
            },
            1 => i += 8,
            5 => i += 4,
            2 => {
                let (len, ni) = match read_varint(buf, i) {
                    Some(v) => v,
                    None => break,
                };
                i = ni;
                let end = (i + len as usize).min(buf.len());
                out.push((field, wire, buf[i..end].to_vec()));
                i = end;
            }
            _ => break,
        }
        if field == 0 {
            break;
        }
    }
    out
}

fn sub(buf: &[u8], field: u64) -> Vec<Vec<u8>> {
    wire_fields(buf)
        .into_iter()
        .filter(|(f, w, _)| *f == field && *w == 2)
        .map(|(_, _, v)| v)
        .collect()
}

fn str_field(buf: &[u8], field: u64) -> Option<String> {
    sub(buf, field)
        .into_iter()
        .find_map(|v| String::from_utf8(v).ok())
}

/// The first varint stored under `field`.
#[cfg(test)]
fn uint_field(buf: &[u8], field: u64) -> Option<u64> {
    let mut i = 0usize;
    while i < buf.len() {
        let (tag, ni) = read_varint(buf, i)?;
        i = ni;
        let found = tag >> 3;
        match tag & 7 {
            0 => {
                let (value, ni) = read_varint(buf, i)?;
                i = ni;
                if found == field {
                    return Some(value);
                }
            }
            1 => i += 8,
            5 => i += 4,
            2 => {
                let (len, ni) = read_varint(buf, i)?;
                i = ni + len as usize;
            }
            _ => return None,
        }
    }
    None
}

fn enc_key(field: u64, wire: u64) -> Vec<u8> {
    enc_varint((field << 3) | wire)
}

/// Length-delimited field: a string, bytes or a nested message.
fn enc_bytes(field: u64, value: &[u8]) -> Vec<u8> {
    let mut out = enc_key(field, 2);
    out.extend(enc_varint(value.len() as u64));
    out.extend_from_slice(value);
    out
}

fn enc_str(field: u64, value: &str) -> Vec<u8> {
    enc_bytes(field, value.as_bytes())
}

fn enc_uint(field: u64, value: u64) -> Vec<u8> {
    let mut out = enc_key(field, 0);
    out.extend(enc_varint(value));
    out
}

/// `google.protobuf.Timestamp` from unix milliseconds. Zero values are omitted.
fn enc_ts(ms: i64) -> Vec<u8> {
    let seconds = ms.div_euclid(1000);
    let mut out = Vec::new();
    if seconds != 0 {
        out.extend(enc_uint(1, seconds as u64));
    }
    let nanos = ms.rem_euclid(1000) * 1_000_000;
    if nanos != 0 {
        out.extend(enc_uint(2, nanos as u64));
    }
    out
}

// ---------------------------------------------------------------------------
// writing
// ---------------------------------------------------------------------------

/// One tool call of the source session, stored as an external call.
#[derive(Debug, Clone)]
struct Call {
    id: String,
    name: String,
    input: Value,
}

impl Call {
    fn from_ir(call_id: &str, name: &str, arguments: &str, fallback_index: usize) -> Self {
        let input = serde_json::from_str::<Value>(arguments)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({ "input": arguments }));
        Call {
            id: if call_id.trim().is_empty() {
                format!("call_import_{fallback_index}")
            } else {
                call_id.to_string()
            },
            name: if name.trim().is_empty() {
                "unknown_tool".into()
            } else {
                name.to_string()
            },
            input,
        }
    }

    /// `ChatToolCall`: the import function with the source tool named inside.
    fn wire(&self, server: &str) -> Vec<u8> {
        let mut out = enc_str(1, &self.id);
        out.extend(enc_str(2, IMPORT_TOOL_NAME));
        let arguments = json!({
            "Arguments": self.input,
            "ServerName": server,
            "ToolName": self.name,
        });
        out.extend(enc_str(3, &arguments.to_string()));
        out
    }
}

/// One protobuf step with the pieces the store needs outside the payload.
struct StepRow {
    step_type: i64,
    /// `CortexStepMetadata`: stored in the payload and in the `metadata` column.
    metadata: Vec<u8>,
    payload: Vec<u8>,
    transcript: Value,
    /// Complete tool output when the stored result is only a preview.
    output: Option<String>,
}

struct Import {
    id: String,
    trajectory: String,
    title: String,
    workspace_uris: Vec<String>,
    project_id: String,
    steps: Vec<StepRow>,
    tool_steps: usize,
    last_user: Option<(usize, i64)>,
    trajectory_metadata: Vec<u8>,
    raw_summary: Vec<u8>,
}

/// Shorten a long tool output; the full text then goes to `steps/<idx>/output.txt`.
fn preview(output: &str) -> (String, Option<String>) {
    let count = output.chars().count();
    if count <= INLINE_OUTPUT_CHARS {
        return (output.to_string(), None);
    }
    let head: String = output.chars().take(PREVIEW_HEAD_CHARS).collect();
    let tail: String = output.chars().skip(count - PREVIEW_TAIL_CHARS).collect();
    let note = "[harness-bridge: this tool output was shortened for migration; the complete output is in the output.txt file of this step]";
    (
        format!("{head}\n\n{note}\n\n{tail}"),
        Some(output.to_string()),
    )
}

/// The event before `index` that is not reasoning.
fn previous_event(events: &[Event], index: usize) -> Option<&Event> {
    events[..index]
        .iter()
        .rev()
        .find(|e| !matches!(e.kind, EventKind::Reasoning { .. }))
}

/// Whether the first non-reasoning event after `index` is a tool call.
fn followed_by_tool_call(events: &[Event], index: usize) -> bool {
    events[index + 1..]
        .iter()
        .find(|e| !matches!(e.kind, EventKind::Reasoning { .. }))
        .is_some_and(|e| matches!(e.kind, EventKind::ToolCall { .. }))
}

fn is_message(event: &Event) -> bool {
    matches!(
        event.kind,
        EventKind::Message { ref text, .. } if !text.trim().is_empty()
    )
}

/// Builds the native rows of one conversation from the retained resume context.
struct Builder<'a> {
    session: &'a Session,
    id: &'a str,
    trajectory: &'a str,
    server: String,
    steps: Vec<StepRow>,
    /// One execution id per user turn, as Antigravity records it.
    execution: String,
    clock: i64,
    pending: VecDeque<Call>,
    last_user: Option<(usize, i64)>,
    tool_steps: usize,
}

impl<'a> Builder<'a> {
    fn new(session: &'a Session, id: &'a str, trajectory: &'a str) -> Self {
        Builder {
            session,
            id,
            trajectory,
            server: session.source.clone(),
            steps: Vec::new(),
            execution: uuid7(
                session.created_ms,
                &format!("agy-execution|{}|start", session.id),
            ),
            clock: 0,
            pending: VecDeque::new(),
            last_user: None,
            tool_steps: 0,
        }
    }

    /// Step times must not go backwards, even when source timestamps tie.
    fn tick(&mut self, ms: i64) -> i64 {
        self.clock = self.clock.max(ms);
        let out = self.clock;
        self.clock += 1;
        out
    }

    fn content_id(&self) -> String {
        hex_id(&format!(
            "agy-content|{}|{}",
            self.session.id,
            self.steps.len()
        ))
    }

    /// `SourceTrajectoryStepInfo`: which trajectory and step this record came from.
    fn source_info(&self) -> Vec<u8> {
        let mut out = enc_str(1, self.trajectory);
        if !self.steps.is_empty() {
            out.extend(enc_uint(2, self.steps.len() as u64));
        }
        out.extend(enc_str(4, self.id));
        out
    }

    /// `CortexStepMetadata` with the fields a finished imported step can know.
    fn metadata(
        &self,
        ms: i64,
        source: u64,
        transitions: &[(u64, i64)],
        model_timing: bool,
        tool_call: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut out = enc_bytes(1, &enc_ts(ms));
        out.extend(enc_uint(3, source));
        if let Some(call) = tool_call {
            out.extend(enc_bytes(4, call));
        }
        if model_timing {
            // viewable_at, finished_generating_at and completed_at
            out.extend(enc_bytes(6, &enc_ts(ms)));
            out.extend(enc_bytes(7, &enc_ts(ms)));
            out.extend(enc_bytes(8, &enc_ts(ms)));
        }
        out.extend(enc_str(12, &self.execution));
        out.extend(enc_bytes(20, &self.source_info()));
        let mut internal = Vec::new();
        for (status, at) in transitions {
            let mut transition = enc_uint(1, *status);
            transition.extend(enc_bytes(2, &enc_ts(*at)));
            internal.extend(enc_bytes(1, &transition));
        }
        out.extend(enc_bytes(26, &internal));
        if model_timing {
            // started_at
            out.extend(enc_bytes(32, &enc_ts(ms)));
        }
        out.extend(enc_str(35, &self.content_id()));
        if tool_call.is_some() {
            out.extend(enc_uint(38, TOOL_SOURCE_CUSTOMIZATION));
        }
        out
    }

    fn push(
        &mut self,
        step_type: i64,
        metadata: Vec<u8>,
        body_field: u64,
        body: &[u8],
        transcript: Value,
        output: Option<String>,
    ) {
        let mut payload = enc_uint(1, step_type as u64);
        payload.extend(enc_uint(4, STATUS_DONE));
        payload.extend(enc_bytes(5, &metadata));
        payload.extend(enc_bytes(body_field, body));
        self.steps.push(StepRow {
            step_type,
            metadata,
            payload,
            transcript,
            output,
        });
    }

    fn user(&mut self, text: &str, ms: i64) {
        self.flush_unanswered();
        let ms = self.tick(ms);
        let index = self.steps.len();
        self.execution = uuid7(ms, &format!("agy-execution|{}|{index}", self.session.id));
        let metadata = self.metadata(ms, SOURCE_USER_EXPLICIT, &[(STATUS_DONE, ms)], false, None);
        let mut body = enc_str(2, text);
        body.extend(enc_bytes(3, &enc_str(1, text)));
        let transcript = json!({
            "step_index": index,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": AgyProvider::brain_ts(ms),
            "content": format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>"),
        });
        self.last_user = Some((index, ms));
        self.push(STEP_USER_INPUT, metadata, 19, &body, transcript, None);
    }

    /// A planner response holds text, tool calls, or both.
    fn planner(&mut self, text: Option<&str>, calls: &[Call], ms: i64) {
        let text = text.filter(|t| !t.trim().is_empty());
        if calls.is_empty() && text.is_none() {
            return;
        }
        self.flush_unanswered();
        let ms = self.tick(ms);
        let index = self.steps.len();
        let mut wire_calls = Vec::new();
        let mut transcript_calls = Vec::new();
        for call in calls {
            wire_calls.extend(enc_bytes(7, &call.wire(&self.server)));
            transcript_calls.push(json!({ "name": call.name, "args": call.input }));
            self.pending.push_back(call.clone());
        }
        let content = self.content_id();
        let metadata = self.metadata(
            ms,
            SOURCE_MODEL,
            &[(STATUS_GENERATING, ms), (STATUS_DONE, ms)],
            true,
            None,
        );
        let mut body = Vec::new();
        if let Some(text) = text {
            body.extend(enc_str(1, text));
        }
        body.extend(enc_str(6, &content));
        body.extend(wire_calls);
        body.extend(enc_uint(12, STOP_REASON_STOP_PATTERN));
        body.extend(enc_str(15, &content));
        let mut transcript = json!({
            "step_index": index,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": AgyProvider::brain_ts(ms),
        });
        if let Some(text) = text {
            transcript["content"] = json!(text);
        }
        if !transcript_calls.is_empty() {
            transcript["tool_calls"] = json!(transcript_calls);
        }
        self.push(STEP_PLANNER_RESPONSE, metadata, 20, &body, transcript, None);
    }

    fn tool(&mut self, call: &Call, output: &str, ms: i64, brain_uri: &str) {
        let ms = self.tick(ms);
        let index = self.steps.len();
        let wire = call.wire(&self.server);
        let metadata = self.metadata(
            ms,
            SOURCE_MODEL,
            &[
                (STATUS_PENDING, ms),
                (STATUS_RUNNING, ms),
                (STATUS_DONE, ms),
            ],
            true,
            Some(&wire),
        );
        let (result, full) = preview(output);
        let mut mcp = enc_str(1, &self.server);
        mcp.extend(enc_bytes(2, &wire));
        mcp.extend(enc_str(3, &result));
        let mut payload = enc_str(1, MCP_TOOL_TYPE);
        payload.extend(enc_bytes(2, &mcp));
        let mut res = enc_str(1, &result);
        res.extend(enc_bytes(6, &payload));
        let output_file = full;
        if output_file.is_some() {
            res.extend(enc_str(7, &format!("{brain_uri}/steps/{index}/output.txt")));
        }
        // the arguments map, in the key order Antigravity writes
        let mut args = enc_str(1, "Arguments");
        args.extend(enc_str(2, &call.input.to_string()));
        let mut body = enc_bytes(1, &args);
        for (key, value) in [("ServerName", &self.server), ("ToolName", &call.name)] {
            let mut entry = enc_str(1, key);
            entry.extend(enc_str(2, value));
            body.extend(enc_bytes(1, &entry));
        }
        body.extend(enc_bytes(2, &res));
        let transcript = json!({
            "step_index": index,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "DONE",
            "created_at": AgyProvider::brain_ts(ms),
            "content": result,
        });
        self.tool_steps += 1;
        self.push(STEP_GENERIC, metadata, 140, &body, transcript, output_file);
    }

    /// A call without a recorded result still needs a result step: a function
    /// call without a result is not a valid model history.
    fn flush_unanswered(&mut self) {
        while let Some(call) = self.pending.pop_front() {
            let ms = self.clock;
            let note = "[harness-bridge: the source session recorded no result for this tool call]";
            self.tool(&call, note, ms, "");
        }
    }
}

fn workspace(uri: &str) -> Vec<u8> {
    let mut out = enc_str(1, uri);
    out.extend(enc_bytes(3, &[]));
    out
}

fn build_import(
    provider: &AgyProvider,
    s: &Session,
    name: &str,
    cwd: Option<&str>,
) -> anyhow::Result<Import> {
    let id = uuid7(
        s.created_ms,
        &format!("harness-bridge/v1|{}|{}", s.source, s.id),
    );
    let trajectory = uuid7(
        s.created_ms + 1,
        &format!("harness-bridge-traj|{}|{}", s.source, s.id),
    );
    let events = s.resume_events.as_ref().unwrap_or(&s.events);
    let brain_uri = file_uri(
        &provider
            .agy_dir
            .join("brain")
            .join(&id)
            .join(".system_generated")
            .to_string_lossy(),
    );
    let mut b = Builder::new(s, &id, &trajectory);
    // calls that an earlier step already collected
    let mut skip = 0usize;

    for (index, e) in events.iter().enumerate() {
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let ms = s.event_ms(e, index as i64);
        match &e.kind {
            EventKind::Message {
                role: Role::User,
                text,
                ..
            } if !text.trim().is_empty() => b.user(text, ms),
            EventKind::Message {
                role: Role::Assistant,
                text,
                ..
            } if !text.trim().is_empty() && !followed_by_tool_call(events, index) => {
                // Text shares its step with the tool calls of the same message.
                b.planner(Some(text), &[], ms);
            }
            EventKind::ToolCall {
                call_id,
                name: tool,
                arguments,
            } => {
                // consecutive calls form one planner response
                let mut calls = vec![Call::from_ir(call_id, tool, arguments, index)];
                let mut next = index + 1;
                while let Some(EventKind::ToolCall {
                    call_id,
                    name: tool,
                    arguments,
                }) = events.get(next).map(|event| &event.kind)
                {
                    calls.push(Call::from_ir(call_id, tool, arguments, next));
                    next += 1;
                }
                skip = calls.len() - 1;
                let text = previous_event(events, index).and_then(|event| match &event.kind {
                    EventKind::Message {
                        role: Role::Assistant,
                        text,
                        ..
                    } if !text.trim().is_empty() => Some((text.as_str(), event.time_ms)),
                    _ => None,
                });
                b.planner(
                    text.map(|(text, _)| text),
                    &calls,
                    text.and_then(|(_, at)| at).unwrap_or(ms),
                );
            }
            EventKind::ToolResult { call_id, text } => {
                // results name their call; an unnamed result takes the oldest call
                let position = b
                    .pending
                    .iter()
                    .position(|call| call.id == *call_id)
                    .unwrap_or(0);
                let call = b
                    .pending
                    .remove(position)
                    .unwrap_or_else(|| Call::from_ir(call_id, "unknown_tool", "{}", index));
                b.tool(&call, text, ms, &brain_uri);
            }
            EventKind::Compaction {
                text: Some(text), ..
            } => b.user(&format!("[compacted context]\n\n{text}"), ms),
            // Reasoning, markers and harness records stay in the migration archive.
            _ => {}
        }
    }
    b.flush_unanswered();
    anyhow::ensure!(
        !b.steps.is_empty(),
        "session has no user, assistant or tool turns to write natively"
    );

    let workspace_uris: Vec<String> = cwd.map(|cwd| vec![file_uri(cwd)]).unwrap_or_default();
    let project_id = provider.project_id(cwd);
    // the root of a family is its own root; a child points at its translated parent
    let root = s.parent_session.clone().unwrap_or_else(|| id.clone());
    let mut trajectory_metadata = Vec::new();
    for uri in &workspace_uris {
        trajectory_metadata.extend(enc_bytes(1, &workspace(uri)));
    }
    trajectory_metadata.extend(enc_bytes(2, &enc_ts(s.created_ms)));
    trajectory_metadata.extend(enc_str(
        3,
        &uuid7(s.created_ms, &format!("agy-init|{}|{}", s.source, s.id)),
    ));
    trajectory_metadata.extend(enc_str(6, &root));
    for uri in &workspace_uris {
        trajectory_metadata.extend(enc_str(7, uri));
    }
    trajectory_metadata.extend(enc_str(18, &project_id));
    trajectory_metadata.extend(enc_uint(25, INTERACTION_MODE_INTERACTIVE));

    // take the rows before the ids move into the result
    let tool_steps = b.tool_steps;
    let last_user = b.last_user;
    let step_count = b.steps.len();
    let steps = std::mem::take(&mut b.steps);
    drop(b);
    let (last_index, last_ms) = last_user.unwrap_or((0, s.created_ms));
    let mut raw_summary = enc_str(1, name);
    raw_summary.extend(enc_uint(2, step_count as u64));
    raw_summary.extend(enc_bytes(3, &enc_ts(s.updated_ms)));
    raw_summary.extend(enc_str(4, &trajectory));
    raw_summary.extend(enc_uint(5, 1)); // CASCADE_RUN_STATUS_IDLE
    raw_summary.extend(enc_bytes(7, &enc_ts(s.created_ms)));
    for uri in &workspace_uris {
        raw_summary.extend(enc_bytes(9, &workspace(uri)));
    }
    raw_summary.extend(enc_bytes(10, &enc_ts(last_ms)));
    raw_summary.extend(enc_bytes(15, &enc_str(1, name)));
    raw_summary.extend(enc_uint(16, last_index as u64));
    raw_summary.extend(enc_bytes(17, &trajectory_metadata));
    raw_summary.extend(enc_uint(22, TRAJECTORY_TYPE_CASCADE as u64));

    Ok(Import {
        id,
        trajectory,
        title: name.to_string(),
        workspace_uris,
        project_id,
        steps,
        tool_steps,
        last_user,
        trajectory_metadata,
        raw_summary,
    })
}

impl AgyProvider {
    /// The project a workspace belongs to. The CLI files every conversation
    /// under its own project; the IDE uses the project that owns the folder.
    fn project_id(&self, cwd: Option<&str>) -> String {
        if self.flavor == Flavor::Cli {
            return "default-cli-project".into();
        }
        let Some(cwd) = cwd else {
            return "outside-of-project".into();
        };
        let want = normalize_uri(&file_uri(cwd));
        let projects = self
            .agy_dir
            .parent()
            .map(|gemini| gemini.join("config").join("projects"));
        let Some(projects) = projects else {
            return "outside-of-project".into();
        };
        let Ok(entries) = std::fs::read_dir(&projects) else {
            return "outside-of-project".into();
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(project) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let owns = project
                .pointer("/projectResources/resources")
                .and_then(Value::as_array)
                .is_some_and(|resources| {
                    resources.iter().any(|resource| {
                        // desktop app 2.39 keeps the folder of a git workspace under gitFolder
                        let folder = resource["folderUri"].as_str().or_else(|| {
                            resource
                                .pointer("/gitFolder/folderUri")
                                .and_then(Value::as_str)
                        });
                        folder.is_some_and(|uri| normalize_uri(uri) == want)
                    })
                });
            if owns {
                if let Some(id) = project["id"].as_str() {
                    return id.to_string();
                }
            }
        }
        "outside-of-project".into()
    }

    /// Whether this store holds the conversation file or a transcript of `id`.
    fn has_data(&self, id: &str) -> bool {
        let logs = self
            .agy_dir
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        self.agy_dir
            .join("conversations")
            .join(format!("{id}.db"))
            .exists()
            || ["transcript.jsonl", "transcript_full.jsonl"]
                .iter()
                .any(|name| logs.join(name).exists())
    }

    /// Conversations whose index row names `id` as the parent.
    fn index_children(&self, id: &str) -> anyhow::Result<Vec<String>> {
        let db = self.summaries_db();
        if !db.exists() {
            return Ok(Vec::new());
        }
        let con =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut stmt = con.prepare(
            "select conversation_id from conversation_summaries
             where parent_conversation_id = ?1 order by conversation_id",
        )?;
        let rows = stmt.query_map([id], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Steps that Antigravity added after an earlier import of this conversation,
    /// when the store still holds it.
    fn steps_added_since_import(&self, id: &str) -> anyhow::Result<Option<u64>> {
        let db = self.agy_dir.join("conversations").join(format!("{id}.db"));
        if !db.exists() {
            return Ok(None);
        }
        let imported = imported_steps(
            &self
                .agy_dir
                .join("brain")
                .join(id)
                .join("migration-archive.json"),
        )?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Antigravity conversation {id} already exists and has no harness-bridge archive, so \
                 harness-bridge does not replace it. Move its files out of {}, then migrate again",
                self.agy_dir.display()
            )
        })?;
        let con =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let steps: u64 = con.query_row("select count(*) from steps", [], |row| row.get(0))?;
        Ok((steps > imported).then_some(steps - imported))
    }

    fn write_store(&self, s: &Session, import: &Import) -> anyhow::Result<()> {
        let conversations = self.agy_dir.join("conversations");
        std::fs::create_dir_all(&conversations)?;
        let db = conversations.join(format!("{}.db", import.id));
        // A re-run replaces the conversation that the same source produced.
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
        }
        let con = rusqlite::Connection::open(&db)?;
        con.busy_timeout(std::time::Duration::from_secs(10))?;
        // The layout of the files that Antigravity itself writes, which refuses
        // a conversation whose user_version is not 1 (it reports "not found").
        // The page size must be set before anything creates the file header.
        con.execute_batch("pragma page_size = 32768; pragma auto_vacuum = incremental")?;
        let _: String = con.query_row("pragma journal_mode = wal", [], |row| row.get(0))?;
        con.execute_batch(CONVERSATION_SCHEMA)?;
        con.execute_batch("pragma user_version = 1")?;
        con.execute(
            "insert into trajectory_meta (trajectory_id, cascade_id, trajectory_type, source)
             values (?1, ?2, ?3, ?4)",
            rusqlite::params![
                import.trajectory,
                import.id,
                TRAJECTORY_TYPE_CASCADE,
                if self.flavor == Flavor::Cli {
                    TRAJECTORY_SOURCE_CLI
                } else {
                    TRAJECTORY_SOURCE_CASCADE_CLIENT
                }
            ],
        )?;
        for (idx, step) in import.steps.iter().enumerate() {
            con.execute(
                "insert into steps (idx, step_type, status, has_subtrajectory, metadata, step_payload, step_format)
                 values (?1, ?2, ?3, 0, ?4, ?5, 0)",
                rusqlite::params![
                    idx as i64,
                    step.step_type,
                    STATUS_DONE as i64,
                    step.metadata,
                    step.payload
                ],
            )?;
        }
        con.execute(
            "insert into trajectory_metadata_blob (id, data) values ('main', ?1)",
            rusqlite::params![import.trajectory_metadata],
        )?;
        con.close()
            .map_err(|(_, error)| anyhow::anyhow!("cannot close {}: {error}", db.display()))?;

        // index row: only the columns that the installed schema knows
        let index = self.summaries_db();
        let scon = rusqlite::Connection::open(&index)?;
        scon.busy_timeout(std::time::Duration::from_secs(10))?;
        scon.execute_batch(SUMMARIES_SCHEMA)?;
        let columns: Vec<String> = {
            let mut stmt = scon.prepare("pragma table_info(conversation_summaries)")?;
            let known = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(|row| row.ok())
                .collect();
            known
        };
        let app_data_dir = self
            .agy_dir
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| match self.flavor {
                Flavor::Cli => "antigravity-cli".into(),
                Flavor::Ide => "antigravity".into(),
            });
        let (last_index, last_ms) = import.last_user.unwrap_or((0, s.created_ms));
        let parent = s.parent_session.clone().unwrap_or_default();
        let mut names: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        fn add(
            columns: &[String],
            names: &mut Vec<String>,
            values: &mut Vec<SqlValue>,
            column: &str,
            value: SqlValue,
        ) {
            if columns.iter().any(|known| known == column) {
                names.push(column.to_string());
                values.push(value);
            }
        }
        add(
            &columns,
            &mut names,
            &mut values,
            "conversation_id",
            SqlValue::Text(import.id.clone()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "title",
            SqlValue::Text(import.title.clone()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "preview",
            SqlValue::Text(import.title.chars().take(200).collect()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "step_count",
            SqlValue::Integer(import.steps.len() as i64),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "last_modified_time",
            SqlValue::Text(sql_ts(s.updated_ms)),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "workspace_uris",
            SqlValue::Text(json!(import.workspace_uris).to_string()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "status",
            SqlValue::Text("CASCADE_RUN_STATUS_IDLE".into()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "source",
            SqlValue::Text(String::new()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "project_id",
            SqlValue::Text(import.project_id.clone()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "agent_name",
            SqlValue::Text(String::new()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "parent_conversation_id",
            SqlValue::Text(parent.clone()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "nesting_depth",
            SqlValue::Integer(if parent.is_empty() { 0 } else { 1 }),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "last_user_input_time",
            SqlValue::Text(sql_ts(last_ms)),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "last_user_input_step_index",
            SqlValue::Integer(last_index as i64),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "app_data_dir",
            SqlValue::Text(app_data_dir),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "raw_summary",
            SqlValue::Blob(import.raw_summary.clone()),
        );
        add(
            &columns,
            &mut names,
            &mut values,
            "group_id",
            SqlValue::Text(String::new()),
        );
        anyhow::ensure!(
            names.iter().any(|name| name == "conversation_id"),
            "unsupported conversation index schema at {}",
            index.display()
        );
        let placeholders = (1..=names.len())
            .map(|n| format!("?{n}"))
            .collect::<Vec<_>>()
            .join(",");
        scon.execute(
            &format!(
                "insert or replace into conversation_summaries ({}) values ({placeholders})",
                names.join(",")
            ),
            rusqlite::params_from_iter(values),
        )?;
        if !parent.is_empty() {
            scon.execute(
                "insert or replace into conversation_parents (conversation_id, parent_id) values (?1, ?2)",
                rusqlite::params![import.id, parent],
            )?;
        }
        scon.close()
            .map_err(|(_, error)| anyhow::anyhow!("cannot close {}: {error}", index.display()))?;

        // brain transcripts and complete tool outputs
        let system = self
            .agy_dir
            .join("brain")
            .join(&import.id)
            .join(".system_generated");
        let logs = system.join("logs");
        std::fs::create_dir_all(logs.join("chunks").join("transcript"))?;
        std::fs::create_dir_all(logs.join("chunks").join("transcript_full"))?;
        let lines = import
            .steps
            .iter()
            .map(|step| step.transcript.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(logs.join("transcript.jsonl"), format!("{lines}\n"))?;
        std::fs::write(logs.join("transcript_full.jsonl"), format!("{lines}\n"))?;
        for (idx, step) in import.steps.iter().enumerate() {
            if let Some(output) = &step.output {
                let folder = system.join("steps").join(idx.to_string());
                std::fs::create_dir_all(&folder)?;
                std::fs::write(folder.join("output.txt"), output)?;
            }
        }
        // The complete source session, plus the number of imported steps so a
        // later read can separate them from turns added in Antigravity.
        let mut value = serde_json::to_value(s)?;
        if let Value::Object(map) = &mut value {
            map.insert(
                "harnessBridgeImportedSteps".into(),
                json!(import.steps.len()),
            );
        }
        std::fs::write(
            self.agy_dir
                .join("brain")
                .join(&import.id)
                .join("migration-archive.json"),
            serde_json::to_string(&value)?,
        )?;

        let annotations = self.agy_dir.join("annotations");
        std::fs::create_dir_all(&annotations)?;
        let escaped = import.title.replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::write(
            annotations.join(format!("{}.pbtxt", import.id)),
            format!("title:\"{escaped}\"\n"),
        )?;
        Ok(())
    }
}

/// `ChatToolCall` records stored under `field` of `buf`.
fn calls_under(buf: &[u8], field: u64) -> Vec<(String, EventKind)> {
    sub(buf, field)
        .into_iter()
        .filter_map(|call| {
            let call_id = str_field(&call, 1).filter(|id| !id.is_empty())?;
            let name = str_field(&call, 2)?;
            let arguments = str_field(&call, 3).unwrap_or_default();
            Some((
                call_id.clone(),
                EventKind::ToolCall {
                    call_id,
                    name,
                    arguments,
                },
            ))
        })
        .collect()
}

/// Decode a `steps.step_payload` blob into IR events. Used only when the plain
/// transcripts are missing.
///
/// Step types from the schemas embedded in `agy.exe`: 14 = user input (text at
/// 19/2), 15 = planner response (text at 20/1, tool calls at 20/7),
/// 5/7/8/9/21/38/132 = tool calls with `{1: call_id, 2: name, 3: args JSON}`
/// under 5/4, the result of a generic (132) step at 140/2/1, and the summary of
/// a checkpoint (23, at 30/5) or a conversation-history (98, at 111/1) step.
fn decode_step(step_type: i64, payload: &[u8]) -> Vec<EventKind> {
    let mut out = Vec::new();
    let text_of =
        |bytes: &[u8], field: u64| str_field(bytes, field).filter(|text| !text.trim().is_empty());
    match step_type {
        14 => {
            let user = sub(payload, 19).first().cloned().unwrap_or_default();
            if let Some(text) = text_of(&user, 2) {
                out.push(EventKind::Message {
                    role: Role::User,
                    text,
                    source_kind: None,
                });
            }
        }
        15 => {
            let planner = sub(payload, 20).first().cloned().unwrap_or_default();
            if let Some(text) = text_of(&planner, 1).or_else(|| text_of(&planner, 8)) {
                out.push(EventKind::Message {
                    role: Role::Assistant,
                    text,
                    source_kind: None,
                });
            }
            out.extend(calls_under(&planner, 7).into_iter().map(|(_, call)| call));
        }
        5 | 7 | 8 | 9 | 21 | 38 | 132 => {
            let metadata = sub(payload, 5).first().cloned().unwrap_or_default();
            let mut calls = calls_under(&metadata, 4);
            if calls.is_empty() {
                // some builds store the call record at the root of the payload
                calls = calls_under(&enc_bytes(1, payload), 1);
            }
            let call_id = calls.first().map(|(id, _)| id.clone()).unwrap_or_default();
            out.extend(calls.into_iter().map(|(_, call)| call));
            let generic = sub(payload, 140).first().cloned().unwrap_or_default();
            let result = sub(&generic, 2).first().cloned().unwrap_or_default();
            if let Some(text) = text_of(&result, 1) {
                out.push(EventKind::ToolResult { call_id, text });
            }
            // run_command results of older builds land under 28/21/1
            if step_type == 21 {
                for twenty_eight in sub(payload, 28) {
                    for twenty_one in sub(&twenty_eight, 21) {
                        if let Some(text) = text_of(&twenty_one, 1) {
                            out.push(EventKind::ToolResult {
                                call_id: String::new(),
                                text,
                            });
                        }
                    }
                }
            }
        }
        23 => {
            let checkpoint = sub(payload, 30).first().cloned().unwrap_or_default();
            if let Some(text) = text_of(&checkpoint, 5) {
                out.push(EventKind::Compaction {
                    id: None,
                    text: Some(text),
                });
            }
        }
        98 => {
            if let Some(text) = sub(payload, 111).first().and_then(|n| str_field(n, 1)) {
                if !text.trim().is_empty() {
                    out.push(EventKind::Compaction {
                        id: None,
                        text: Some(text),
                    });
                }
            }
        }
        _ => {} // 17 error message, 101 system message, ... notices, not turns
    }
    out
}

/// `session_summary` of the checkpoint step at `index`, when the store still holds it.
fn checkpoint_summary(db: &std::path::Path, index: u64) -> Option<String> {
    let con = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()?;
    let payload = con
        .query_row(
            "select step_payload from steps where idx = ?1 and step_type = 23",
            [index],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .ok()??;
    let checkpoint = sub(&payload, 30);
    str_field(checkpoint.first()?, 5)
}

/// What a compacted conversation still holds in model context: the last
/// checkpoint that kept its summary, and the events after it. Antigravity can
/// place a checkpoint between tool calls and their results. Those calls stay in
/// front of the summary, so that every result keeps its call. `None` when there
/// is no such checkpoint.
fn retained_context(events: &[Event]) -> Option<Vec<Event>> {
    let last = events.iter().rposition(|event| {
        matches!(&event.kind, EventKind::Compaction { text: Some(text), .. } if !text.trim().is_empty())
    })?;
    let answered_later: std::collections::HashSet<&str> = events[last + 1..]
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    // the first call before the checkpoint that is answered after it
    let mut start = events[..last]
        .iter()
        .position(|event| {
            matches!(&event.kind, EventKind::ToolCall { call_id, .. }
                if answered_later.contains(call_id.as_str()))
        })
        .unwrap_or(last);
    // with the planner text that announced those calls
    if start < last
        && matches!(
            events[start - 1].kind,
            EventKind::Message {
                role: Role::Assistant,
                ..
            }
        )
    {
        start -= 1;
    }
    let mut context = Vec::with_capacity(events.len() - start);
    context.push(events[last].clone());
    context.extend_from_slice(&events[start..last]);
    context.extend_from_slice(&events[last + 1..]);
    Some(context)
}

/// The tool calls that the conversation db stores with each step. Transcript
/// records carry no call id, and parallel tools write their results in
/// completion order. The db holds the exact pairing.
#[derive(Default)]
struct StepCalls {
    /// planner step index -> ids of the calls that it announces
    announced: std::collections::HashMap<u64, Vec<String>>,
    /// result step index -> the call that it answers: id, name, arguments JSON
    answered: std::collections::HashMap<u64, (String, String, String)>,
}

impl StepCalls {
    fn load(db: &std::path::Path) -> StepCalls {
        let mut out = StepCalls::default();
        let Ok(con) =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        else {
            return out;
        };
        let Ok(mut stmt) =
            con.prepare("select idx, step_type, metadata, step_payload from steps order by idx")
        else {
            return out;
        };
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<Vec<u8>>>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
            ))
        });
        let Ok(rows) = rows else {
            return out;
        };
        for row in rows.flatten() {
            let (idx, step_type, metadata, payload) = row;
            let idx = u64::try_from(idx).unwrap_or(u64::MAX);
            let payload = payload.unwrap_or_default();
            if step_type == STEP_PLANNER_RESPONSE {
                let ids: Vec<String> = sub(&payload, 20)
                    .first()
                    .map(|planner| {
                        calls_under(planner, 7)
                            .into_iter()
                            .map(|(id, _)| id)
                            .collect()
                    })
                    .unwrap_or_default();
                if !ids.is_empty() {
                    out.announced.insert(idx, ids);
                }
            } else if step_type != STEP_USER_INPUT {
                let metadata = metadata
                    .or_else(|| sub(&payload, 5).first().cloned())
                    .unwrap_or_default();
                if let Some(call) = sub(&metadata, 4).first() {
                    if let Some(id) = str_field(call, 1).filter(|id| !id.is_empty()) {
                        out.answered.insert(
                            idx,
                            (
                                id,
                                str_field(call, 2).unwrap_or_default(),
                                str_field(call, 3).unwrap_or_default(),
                            ),
                        );
                    }
                }
            }
        }
        out
    }
}

/// Steps that an earlier import wrote: the count that the archive records, or
/// the text turns of an archive from harness-bridge 0.5.2 and earlier.
/// `None` when the conversation has no archive.
fn imported_steps(archive: &std::path::Path) -> anyhow::Result<Option<u64>> {
    let Ok(text) = std::fs::read_to_string(archive) else {
        return Ok(None);
    };
    let value: Value = serde_json::from_str(&text)?;
    if let Some(count) = value
        .get("harnessBridgeImportedSteps")
        .and_then(Value::as_u64)
    {
        return Ok(Some(count));
    }
    let archived: Session = serde_json::from_value(value)?;
    Ok(Some(
        archived
            .resume_events
            .as_ref()
            .unwrap_or(&archived.events)
            .iter()
            .filter(|event| is_message(event))
            .count() as u64,
    ))
}

/// The text inside `<USER_REQUEST>...</USER_REQUEST>`, or the whole content.
fn user_text(content: &str) -> String {
    content
        .split_once("<USER_REQUEST>")
        .and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"))
        .map(|(inner, _)| inner.trim_matches('\n').to_string())
        .unwrap_or_else(|| content.to_string())
}

fn push_event(native: &mut Vec<(u64, Event)>, step_index: u64, ts: Option<i64>, kind: EventKind) {
    native.push((step_index, Event::at(ts, kind)));
}

/// Where imported steps end and turns added in Antigravity begin.
#[derive(Clone, Copy)]
enum Boundary {
    Steps(u64),
    Events(usize),
}

impl super::Provider for AgyProvider {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn name(&self) -> &'static str {
        self.provider_name()
    }

    fn discover(&self) -> anyhow::Result<Vec<SessionRef>> {
        let mut out = Vec::new();
        self.discover_stream(&mut |reference| {
            out.push(reference);
            true
        })?;
        Ok(out)
    }

    fn discover_stream(&self, emit: &mut dyn FnMut(SessionRef) -> bool) -> anyhow::Result<()> {
        let db = self.summaries_db();
        if !db.exists() {
            anyhow::bail!("no Antigravity conversation index at {}", db.display());
        }
        let con =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut stmt = con.prepare(
            "select conversation_id, title, preview, last_modified_time, workspace_uris, step_count
             from conversation_summaries order by last_modified_time desc",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (id, title, preview, modified, workspaces, steps) = row?;
            // an index row without data cannot be read: the desktop app copies
            // the CLI index, and old rows can outlive their conversation files
            if !self.has_data(&id) {
                continue;
            }
            let cwd = serde_json::from_str::<Value>(&workspaces)
                .ok()
                .and_then(|v| {
                    v.as_array()
                        .and_then(|a| a.first())
                        .and_then(|w| w.as_str())
                        .map(workspace_path)
                })
                // a conversation of the desktop app can have no workspace
                .filter(|path| !path.trim().is_empty());
            // only the modified time is indexed
            let created_ms = parse_agy_ts(&modified);
            if !emit(SessionRef {
                provider: self.provider_name().into(),
                id,
                // many CLI rows keep the first prompt only in the preview
                title: Some(if title.trim().is_empty() {
                    preview.chars().take(100).collect()
                } else {
                    title
                }),
                cwd,
                created_ms,
                updated_ms: created_ms,
                locator: format!("steps={steps}"),
                migrated: false,
            }) {
                break;
            }
        }
        Ok(())
    }

    fn read(&self, r: &SessionRef) -> anyhow::Result<Session> {
        let brain = self
            .agy_dir
            .join("brain")
            .join(&r.id)
            .join(".system_generated")
            .join("logs");
        // (step index, event): the index separates imported steps from later turns
        let mut native: Vec<(u64, Event)> = Vec::new();
        let mut created_ms = r.created_ms.filter(|ms| *ms > 0);
        let mut updated_ms = r.updated_ms.unwrap_or(0);
        // positions in `native` of the checkpoint records
        let mut checkpoints: Vec<usize> = Vec::new();
        let step_calls = StepCalls::load(
            &self
                .agy_dir
                .join("conversations")
                .join(format!("{}.db", r.id)),
        );
        for name in ["transcript_full.jsonl", "transcript.jsonl"] {
            let Ok(text) = std::fs::read_to_string(brain.join(name)) else {
                continue;
            };
            // Each call waits here for its result: (position in `native`, id that
            // the db announces when it has one). Transcript records carry no call id.
            let mut waiting: VecDeque<(usize, Option<String>)> = VecDeque::new();
            for line in text.lines() {
                let Ok(o) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let step_index = o
                    .get("step_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(native.len() as u64);
                let ts = o
                    .get("created_at")
                    .and_then(Value::as_str)
                    .and_then(parse_agy_ts);
                if let Some(t) = ts {
                    created_ms = Some(created_ms.map_or(t, |known| known.min(t)));
                    updated_ms = updated_ms.max(t);
                }
                let typ = o.get("type").and_then(Value::as_str).unwrap_or("");
                let source = o.get("source").and_then(Value::as_str).unwrap_or("");
                let content = o
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .filter(|text| !text.trim().is_empty());
                match typ {
                    "USER_INPUT" => {
                        waiting.clear();
                        if let Some(text) = content {
                            push_event(
                                &mut native,
                                step_index,
                                ts,
                                EventKind::Message {
                                    role: Role::User,
                                    text: user_text(&text),
                                    source_kind: Some("agy-user".into()),
                                },
                            );
                        }
                    }
                    "PLANNER_RESPONSE" => {
                        // the transcript keeps the thought text of the response;
                        // a response can hold thought text and no message text
                        if let Some(thought) = o
                            .get("thinking")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .filter(|text| !text.trim().is_empty())
                        {
                            push_event(
                                &mut native,
                                step_index,
                                ts,
                                EventKind::Reasoning { text: thought },
                            );
                        }
                        // the text comes first; the tool calls of the same response follow
                        if let Some(text) = content {
                            push_event(
                                &mut native,
                                step_index,
                                ts,
                                EventKind::Message {
                                    role: Role::Assistant,
                                    text,
                                    source_kind: None,
                                },
                            );
                        }
                        let calls = o
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let announced = step_calls
                            .announced
                            .get(&step_index)
                            .filter(|ids| ids.len() == calls.len());
                        for (position, call) in calls.iter().enumerate() {
                            let stored = announced.and_then(|ids| ids.get(position).cloned());
                            let call_id = stored
                                .clone()
                                .unwrap_or_else(|| format!("agy-{}-{}", r.id, native.len()));
                            waiting.push_back((native.len(), stored));
                            push_event(
                                &mut native,
                                step_index,
                                ts,
                                EventKind::ToolCall {
                                    call_id,
                                    name: call
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or("unknown")
                                        .to_string(),
                                    arguments: serde_json::to_string(
                                        call.get("args").unwrap_or(&json!({})),
                                    )?,
                                },
                            );
                        }
                    }
                    // a generic record is the result of the oldest unanswered call;
                    // builds before September 2026 stored that result under the tool's own type
                    "GENERIC" | "FINISH" | "CODE_ACTION" | "GREP_SEARCH" | "VIEW_FILE"
                    | "LIST_DIRECTORY" | "RUN_COMMAND" | "SEARCH_WEB"
                        if source == "MODEL" =>
                    {
                        // the db names the call that this result answers
                        let call = match step_calls.answered.get(&step_index) {
                            Some((id, name, arguments)) => waiting
                                .iter()
                                .position(|(_, stored)| stored.as_deref() == Some(id.as_str()))
                                .or_else(|| {
                                    let shape = serde_json::from_str::<Value>(arguments).ok();
                                    waiting.iter().position(|(at, stored)| {
                                        stored.is_none()
                                            && matches!(
                                                &native[*at].1.kind,
                                                EventKind::ToolCall {
                                                    name: called,
                                                    arguments: sent,
                                                    ..
                                                } if called == name
                                                    && serde_json::from_str::<Value>(sent).ok() == shape
                                            )
                                    })
                                })
                                .or_else(|| waiting.iter().position(|(_, stored)| stored.is_none()))
                                .map(|at| waiting.remove(at).unwrap()),
                            // no db: results answer calls in order
                            None => waiting.pop_front(),
                        };
                        let kind = match (call, content) {
                            (Some((at, stored)), text) => {
                                let named = step_calls.answered.get(&step_index);
                                let call_id = match (&mut native[at].1.kind, stored) {
                                    (EventKind::ToolCall { call_id, .. }, Some(id)) => {
                                        *call_id = id;
                                        call_id.clone()
                                    }
                                    (EventKind::ToolCall { call_id, .. }, None) => {
                                        // the result gives the call its stored id
                                        if let Some((id, _, _)) = named {
                                            *call_id = id.clone();
                                        }
                                        call_id.clone()
                                    }
                                    _ => String::new(),
                                };
                                EventKind::ToolResult {
                                    call_id,
                                    text: text.unwrap_or_default(),
                                }
                            }
                            (None, Some(text)) => EventKind::Message {
                                role: Role::Assistant,
                                text,
                                source_kind: Some("agy-generic".into()),
                            },
                            (None, None) => continue,
                        };
                        push_event(&mut native, step_index, ts, kind);
                    }
                    // a checkpoint starts the context that the model resumed from
                    "CHECKPOINT" => {
                        checkpoints.push(native.len());
                        push_event(
                            &mut native,
                            step_index,
                            ts,
                            EventKind::Compaction {
                                id: None,
                                text: content,
                            },
                        );
                    }
                    _ => {}
                }
            }
            if !native.is_empty() {
                break;
            }
        }
        // the transcript keeps the first 4,000 characters of a checkpoint; the
        // complete summary stays in the step payload while the store retains it
        let db = self
            .agy_dir
            .join("conversations")
            .join(format!("{}.db", r.id));
        for position in checkpoints.into_iter().rev() {
            let (index, event) = &mut native[position];
            let text = match &mut event.kind {
                EventKind::Compaction { text, .. } => text,
                _ => continue,
            };
            let summary =
                checkpoint_summary(&db, *index).filter(|summary| !summary.trim().is_empty());
            // older builds wrote a marker where the summary belongs
            let recorded = text
                .take()
                .filter(|recorded| !recorded.trim().starts_with("{{ CHECKPOINT"));
            match summary.or(recorded) {
                // a checkpoint without a summary is a marker only: it marks no
                // context boundary and would make a ZCode import unreadable
                Some(found) => *text = Some(found),
                None => {
                    native.remove(position);
                }
            }
        }

        if native.is_empty() {
            // fallback: heuristic protobuf decode from the per-conversation sqlite
            let db = self
                .agy_dir
                .join("conversations")
                .join(format!("{}.db", r.id));
            if !db.exists() {
                anyhow::bail!(
                    "no Antigravity transcript or conversation db found for {}",
                    r.id
                );
            }
            let con = rusqlite::Connection::open_with_flags(
                &db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let mut stmt = con.prepare("select step_type, step_payload from steps order by idx")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<Vec<u8>>>(1)?))
            })?;
            for row in rows {
                let (step_type, payload) = row?;
                if let Some(payload) = payload {
                    for kind in decode_step(step_type, &payload) {
                        let index = native.len() as u64;
                        push_event(&mut native, index, None, kind);
                    }
                }
            }
            if native.iter().all(|(_, event)| event.time_ms.is_none()) {
                let at = r.created_ms.unwrap_or(0);
                for (_, event) in native.iter_mut() {
                    event.time_ms = Some(at);
                }
            }
        }
        let created_ms = created_ms.unwrap_or(updated_ms);

        let archive = self
            .agy_dir
            .join("brain")
            .join(&r.id)
            .join("migration-archive.json");
        let mut parent_session = None;
        let (events, resume_events) = match std::fs::read_to_string(&archive) {
            Ok(text) => {
                let value: Value = serde_json::from_str(&text)?;
                let imported_steps = value
                    .get("harnessBridgeImportedSteps")
                    .and_then(Value::as_u64);
                let archived: Session = serde_json::from_value(value)?;
                parent_session = archived.parent_session.clone();
                if native.is_empty() {
                    (archived.events, archived.resume_events)
                } else {
                    // the archive is the complete transcript; the native store
                    // holds the retained context and every turn added since
                    let native_events: Vec<Event> =
                        native.iter().map(|(_, event)| event.clone()).collect();
                    // a compaction made in Antigravity supersedes the imported context
                    let active = retained_context(&native_events).unwrap_or(native_events);
                    let boundary = match imported_steps {
                        Some(count) => Boundary::Steps(count),
                        // archives of older builds stored text turns only
                        None => Boundary::Events(
                            archived
                                .resume_events
                                .as_ref()
                                .unwrap_or(&archived.events)
                                .iter()
                                .filter(|event| is_message(event))
                                .count(),
                        ),
                    };
                    let continued = native
                        .iter()
                        .enumerate()
                        .filter(|(position, (index, _))| match boundary {
                            Boundary::Steps(count) => *index >= count,
                            Boundary::Events(count) => *position >= count,
                        })
                        .map(|(_, (_, event))| event.clone());
                    let mut events = archived.events;
                    events.extend(continued);
                    (events, Some(active))
                }
            }
            Err(_) => {
                let events: Vec<Event> = native.into_iter().map(|(_, event)| event).collect();
                let context = retained_context(&events);
                (events, context)
            }
        };
        Ok(Session {
            source: "agy".into(),
            id: r.id.clone(),
            title: r.title.clone(),
            cwd: r.cwd.clone(),
            agent_preset: None,
            parent_session,
            origin: Some("agy".into()),
            created_ms,
            updated_ms: updated_ms.max(created_ms),
            events,
            resume_events,
            resume_context_unavailable: None,
        })
    }

    fn children(&self, parent: &SessionRef) -> anyhow::Result<Vec<SessionRef>> {
        let listed = self.discover()?;
        // a sub-conversation made in Antigravity names its parent in the index
        let linked = self.index_children(&parent.id)?;
        let mut out: Vec<SessionRef> = listed
            .iter()
            .filter(|r| linked.contains(&r.id))
            .cloned()
            .collect();
        // a child of an earlier import keeps the link in its archive
        out.extend(listed.into_iter().filter(|r| {
            let archive = std::fs::read_to_string(
                self.agy_dir
                    .join("brain")
                    .join(&r.id)
                    .join("migration-archive.json"),
            )
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            !linked.contains(&r.id)
                && archive.is_some_and(|o| {
                    o.get("parent_session").and_then(Value::as_str) == Some(parent.id.as_str())
                })
        }));
        Ok(out)
    }

    fn write(&self, s: &Session, opts: &WriteOpts) -> anyhow::Result<WriteOutcome> {
        let cwd = opts
            .cwd
            .clone()
            .or_else(|| s.cwd.clone())
            .filter(|cwd| !cwd.trim().is_empty());
        let name = opts
            .name
            .clone()
            .or_else(|| s.title.clone())
            .unwrap_or_else(|| {
                s.first_user_text()
                    .map(|t| t.lines().next().unwrap_or_default().to_string())
                    .unwrap_or_default()
            });
        let import = build_import(self, s, &name, cwd.as_deref())?;
        let location = self
            .agy_dir
            .join("conversations")
            .join(format!("{}.db", import.id));
        let archive = self
            .agy_dir
            .join("brain")
            .join(&import.id)
            .join("migration-archive.json");
        if let Some(added) = self.steps_added_since_import(&import.id)? {
            anyhow::bail!(
                "Antigravity conversation {} holds {added} step(s) added after its import. Migrating again \
                 would discard them. Continue it in Antigravity, or move its files out of {}, then migrate again",
                import.id,
                self.agy_dir.display()
            );
        }
        if !opts.dry_run {
            self.write_store(s, &import)?;
        }
        let ide = self.flavor == Flavor::Ide;
        Ok(WriteOutcome {
            provider: self.provider_name().into(),
            location: location.to_string_lossy().to_string(),
            native_id: import.id.clone(),
            extra: json!({
                "steps": import.steps.len(),
                "tool_steps": import.tool_steps,
                "target": if ide { "antigravity-ide" } else { "antigravity-cli" },
                "project_id": import.project_id.clone(),
                "archive": archive.to_string_lossy(),
                "resume_with": if ide {
                    format!("Antigravity IDE conversation {}", import.id)
                } else {
                    format!("agy --conversation {}", import.id)
                },
                "note": "Native steps built from the source transcript: user prompts, assistant text and \
                         tool calls with results. Imported tools are stored as external calls without \
                         thought signatures; reasoning is kept only in the migration archive.",
                "dry_run": opts.dry_run,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Provider;
    use std::path::Path;

    const BASE: i64 = 1_791_417_600_000;

    fn temp_store(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "hb-agy-{tag}-{}",
            uuid7(chrono::Utc::now().timestamp_millis(), tag)
        ))
    }

    fn field(buf: &[u8], number: u64) -> Vec<u8> {
        sub(buf, number).into_iter().next().unwrap_or_default()
    }

    fn text(buf: &[u8], number: u64) -> String {
        str_field(buf, number).unwrap_or_default()
    }

    fn message(role: Role, text: &str, ms: i64) -> Event {
        Event::at(
            Some(ms),
            EventKind::Message {
                role,
                text: text.into(),
                source_kind: None,
            },
        )
    }

    fn tool_use(id: &str, name: &str, input: Value, ms: i64) -> Event {
        Event::at(
            Some(ms),
            EventKind::ToolCall {
                call_id: id.into(),
                name: name.into(),
                arguments: input.to_string(),
            },
        )
    }

    fn tool_result(id: &str, text: &str, ms: i64) -> Event {
        Event::at(
            Some(ms),
            EventKind::ToolResult {
                call_id: id.into(),
                text: text.into(),
            },
        )
    }

    fn session(events: Vec<Event>) -> Session {
        Session {
            source: "claude".into(),
            id: "source".into(),
            title: Some("Imported title".into()),
            cwd: Some("C:\\work\\demo repo".into()),
            agent_preset: None,
            parent_session: None,
            origin: None,
            created_ms: BASE,
            updated_ms: BASE + 50_000,
            events: events.clone(),
            resume_events: None,
            resume_context_unavailable: None,
        }
    }

    fn reference(id: &str) -> SessionRef {
        SessionRef {
            provider: "agy".into(),
            id: id.into(),
            title: None,
            cwd: None,
            created_ms: None,
            updated_ms: None,
            locator: String::new(),
            migrated: false,
        }
    }

    fn rows(location: &str) -> Vec<(i64, Vec<u8>, Vec<u8>)> {
        let con = rusqlite::Connection::open(location).unwrap();
        let mut stmt = con
            .prepare("select step_type, metadata, step_payload from steps order by idx")
            .unwrap();
        let found: Vec<(i64, Vec<u8>, Vec<u8>)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        found
    }

    fn index_row(home: &Path, id: &str) -> Vec<(String, SqlValue)> {
        let con = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
        let mut stmt = con
            .prepare("pragma table_info(conversation_summaries)")
            .unwrap();
        let columns: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        let names = columns.join(",");
        let values: Vec<SqlValue> = con
            .query_row(
                &format!("select {names} from conversation_summaries where conversation_id = ?1"),
                [id],
                |row| {
                    (0..columns.len())
                        .map(|i| row.get::<_, SqlValue>(i))
                        .collect()
                },
            )
            .unwrap();
        columns.into_iter().zip(values).collect()
    }

    fn sample() -> Session {
        session(vec![
            message(Role::User, "list the folder", BASE),
            message(Role::Assistant, "Listing now.", BASE + 1_000),
            tool_use("toolu_1", "Bash", json!({"command": "ls"}), BASE + 1_000),
            tool_result("toolu_1", &"line\n".repeat(10_000), BASE + 4_000),
            message(Role::Assistant, "It holds one file.", BASE + 5_000),
            message(Role::User, "thanks", BASE + 9_000),
            message(Role::Assistant, "You are welcome.", BASE + 9_500),
        ])
    }

    #[test]
    fn writes_native_user_planner_and_tool_steps() {
        let home = temp_store("steps");
        let provider = AgyProvider::new(home.clone());
        let s = sample();
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        assert_eq!(outcome.provider, "agy");
        assert_eq!(outcome.extra["steps"], 6);
        assert_eq!(outcome.extra["tool_steps"], 1);
        assert_eq!(outcome.extra["target"], "antigravity-cli");
        assert_eq!(outcome.extra["project_id"], "default-cli-project");
        let id = &outcome.native_id;

        let rows = rows(&outcome.location);
        // Antigravity opens only a conversation that carries its store version
        let con = rusqlite::Connection::open(&outcome.location).unwrap();
        let version: i64 = con
            .query_row("pragma user_version", [], |row| row.get(0))
            .unwrap();
        con.close().unwrap();
        assert_eq!(version, 1);
        let types: Vec<i64> = rows.iter().map(|(t, _, _)| *t).collect();
        assert_eq!(types, [14, 15, 132, 15, 14, 15]);
        for (row, (_, metadata, payload)) in rows.iter().enumerate() {
            // the metadata column repeats the metadata inside the payload
            assert_eq!(field(payload, 5), *metadata);
            assert_eq!(uint_field(payload, 4), Some(STATUS_DONE));
            let info = field(metadata, 20);
            assert_eq!(text(&info, 4), *id);
            // the first step has no earlier index to point at
            assert_eq!(uint_field(&info, 2), (row > 0).then_some(row as u64));
        }
        // one execution per user turn
        let execution = |row: usize| text(&field(&rows[row].2, 5), 12);
        assert_eq!(execution(0), execution(1));
        assert_eq!(execution(1), execution(3));
        assert_ne!(execution(3), execution(4));
        assert_eq!(
            uint_field(&field(&rows[0].2, 5), 3),
            Some(SOURCE_USER_EXPLICIT)
        );
        assert_eq!(uint_field(&field(&rows[1].2, 5), 3), Some(SOURCE_MODEL));
        // step times never go backwards
        let created = |row: usize| uint_field(&field(&field(&rows[row].2, 5), 1), 1).unwrap();
        let times: Vec<u64> = (0..rows.len()).map(created).collect();
        assert!(times.windows(2).all(|pair| pair[0] <= pair[1]));

        let user = field(&rows[0].2, 19);
        assert_eq!(text(&user, 2), "list the folder");
        assert_eq!(text(&field(&user, 3), 1), "list the folder");

        let planner = field(&rows[1].2, 20);
        assert_eq!(text(&planner, 1), "Listing now.");
        let calls = sub(&planner, 7);
        assert_eq!(calls.len(), 1);
        assert_eq!(text(&calls[0], 1), "toolu_1");
        assert_eq!(text(&calls[0], 2), "call_mcp_tool");
        let arguments: Value = serde_json::from_str(&text(&calls[0], 3)).unwrap();
        assert_eq!(arguments["ToolName"], "Bash");
        assert_eq!(arguments["ServerName"], "claude");
        assert_eq!(arguments["Arguments"]["command"], "ls");

        let generic = field(&rows[2].2, 140);
        let entries: Vec<(String, String)> = sub(&generic, 1)
            .iter()
            .map(|entry| (text(entry, 1), text(entry, 2)))
            .collect();
        assert_eq!(entries[0].0, "Arguments");
        assert_eq!(entries[1], ("ServerName".into(), "claude".into()));
        assert_eq!(entries[2], ("ToolName".into(), "Bash".into()));
        let result = field(&generic, 2);
        let stored = text(&result, 1);
        assert!(stored.starts_with("line\nline\n"));
        assert!(stored.contains("shortened for migration"));
        assert_eq!(
            uint_field(&field(&rows[2].2, 5), 38),
            Some(TOOL_SOURCE_CUSTOMIZATION)
        );
        // the complete output lives next to the step
        let output = home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("steps")
            .join("2")
            .join("output.txt");
        assert_eq!(
            std::fs::read_to_string(&output).unwrap(),
            "line\n".repeat(10_000)
        );
        let uri = text(&result, 7);
        assert!(
            uri.starts_with("file:///") && uri.ends_with("/steps/2/output.txt"),
            "{uri}"
        );
        let payload_any = field(&result, 6);
        assert_eq!(text(&payload_any, 1), MCP_TOOL_TYPE);
        assert_eq!(text(&field(&payload_any, 2), 1), "claude");

        // the plain transcript keeps the source tool name and arguments
        let transcript = std::fs::read_to_string(
            home.join("brain")
                .join(id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl"),
        )
        .unwrap();
        let records: Vec<Value> = transcript
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 6);
        assert_eq!(records[0]["type"], "USER_INPUT");
        assert_eq!(records[1]["tool_calls"][0]["name"], "Bash");
        assert_eq!(records[1]["tool_calls"][0]["args"]["command"], "ls");
        assert_eq!(records[1]["content"], "Listing now.");
        assert_eq!(records[2]["type"], "GENERIC");

        let index = index_row(&home, id);
        let value = |column: &str| {
            index
                .iter()
                .find(|(name, _)| name == column)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        assert_eq!(value("title"), SqlValue::Text("Imported title".into()));
        assert_eq!(value("step_count"), SqlValue::Integer(6));
        assert_eq!(
            value("status"),
            SqlValue::Text("CASCADE_RUN_STATUS_IDLE".into())
        );
        assert_eq!(
            value("project_id"),
            SqlValue::Text("default-cli-project".into())
        );
        assert_eq!(
            value("app_data_dir"),
            SqlValue::Text(home.file_name().unwrap().to_string_lossy().to_string())
        );
        assert_eq!(
            value("workspace_uris"),
            SqlValue::Text("[\"file:///C:/work/demo%20repo\"]".into())
        );
        assert_eq!(value("last_user_input_step_index"), SqlValue::Integer(4));
        assert!(matches!(value("raw_summary"), SqlValue::Blob(_)));
        let annotation =
            std::fs::read_to_string(home.join("annotations").join(format!("{id}.pbtxt"))).unwrap();
        assert_eq!(annotation, "title:\"Imported title\"\n");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reading_pairs_tool_results_with_calls() {
        let home = temp_store("read");
        let provider = AgyProvider::new(home.clone());
        let s = sample();
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        let read = provider.read(&reference(&outcome.native_id)).unwrap();
        let kinds: Vec<&str> = read
            .events
            .iter()
            .map(|event| match &event.kind {
                EventKind::Message { role, .. } => {
                    if *role == Role::User {
                        "user"
                    } else {
                        "assistant"
                    }
                }
                EventKind::ToolCall { .. } => "call",
                EventKind::ToolResult { .. } => "result",
                _ => "other",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "user",
                "assistant",
                "call",
                "result",
                "assistant",
                "user",
                "assistant"
            ]
        );
        match (&read.events[2].kind, &read.events[3].kind) {
            (
                EventKind::ToolCall {
                    call_id,
                    name,
                    arguments,
                },
                EventKind::ToolResult { call_id: id, text },
            ) => {
                assert_eq!(call_id, id);
                assert_eq!(name, "Bash");
                assert_eq!(arguments, "{\"command\":\"ls\"}");
                assert!(text.starts_with("line\nline\n"));
            }
            _ => panic!("expected a call and its result"),
        }
        // nothing was added in Antigravity: archive and context hold the same
        // turns. Only call ids are synthetic, and a long tool output is a
        // preview in the native store.
        let context = read.resume_events.as_ref().unwrap();
        let summary = |events: &[Event]| -> Vec<(String, String)> {
            events
                .iter()
                .map(|event| match &event.kind {
                    EventKind::Message { role, text, .. } => (format!("{role:?}"), text.clone()),
                    EventKind::ToolCall {
                        name, arguments, ..
                    } => ("call".into(), format!("{name}{arguments}")),
                    EventKind::ToolResult { text, .. } => {
                        ("result".into(), text.chars().take(100).collect())
                    }
                    _ => ("other".into(), String::new()),
                })
                .collect()
        };
        assert_eq!(summary(&read.events), summary(context));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reading_keeps_checkpoint_summaries_and_builtin_tool_results() {
        let home = temp_store("native");
        let id = "11111111-2222-4333-8444-555555555555";
        let logs = home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        // record shapes as a CLI transcript of 2026 holds them: the result of a
        // built-in tool is typed with the tool's name, a checkpoint is cut short
        let record = |index: u64, typ: &str, source: &str, extra: Value| {
            let mut o = json!({"step_index": index, "type": typ, "source": source,
                               "status": "DONE", "created_at": "2026-10-08T12:00:00Z"});
            o.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            o
        };
        let records = [
            record(
                0,
                "USER_INPUT",
                "USER_EXPLICIT",
                json!({"content": "<USER_REQUEST>\nshow the file\n</USER_REQUEST>"}),
            ),
            record(
                1,
                "PLANNER_RESPONSE",
                "MODEL",
                json!({"tool_calls": [{"name": "view_file", "args": {"Path": "a.txt"}}]}),
            ),
            record(2, "VIEW_FILE", "MODEL", json!({"content": "file body"})),
            record(
                3,
                "CHECKPOINT",
                "SYSTEM",
                json!({"content": "# Resuming from a compaction\nshort",
                       "truncated_fields": ["content"]}),
            ),
            record(
                4,
                "USER_INPUT",
                "USER_EXPLICIT",
                json!({"content": "<USER_REQUEST>\ncontinue\n</USER_REQUEST>"}),
            ),
        ];
        let mut transcript = String::new();
        for r in &records {
            transcript.push_str(&r.to_string());
            transcript.push('\n');
        }
        std::fs::write(logs.join("transcript.jsonl"), transcript).unwrap();

        // Step.checkpoint (30) keeps session_summary (5) complete
        let summary = "<summary>\ncomplete text past the 4,000th character";
        let mut payload = enc_uint(1, 23);
        payload.extend(enc_bytes(30, &enc_str(5, summary)));
        let db = home.join("conversations").join(format!("{id}.db"));
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "create table steps (idx integer primary key, step_type integer not null default 0,
             status integer not null default 0, metadata blob, step_payload blob)",
        )
        .unwrap();
        con.execute(
            "insert into steps (idx, step_type, status, step_payload) values (3, 23, 3, ?1)",
            [&payload[..]],
        )
        .unwrap();
        con.close().unwrap();

        let read = AgyProvider::new(home.clone()).read(&reference(id)).unwrap();
        let texts = |events: &[Event]| -> Vec<String> {
            events
                .iter()
                .map(|event| match &event.kind {
                    EventKind::Message { role, text, .. } => format!("{role:?}: {text}"),
                    EventKind::ToolCall {
                        name, arguments, ..
                    } => {
                        format!("call {name}{arguments}")
                    }
                    EventKind::ToolResult { call_id, text } => format!("result {call_id}: {text}"),
                    EventKind::Compaction { text, .. } => {
                        format!("checkpoint {:?}", text.as_deref())
                    }
                    _ => "other".into(),
                })
                .collect()
        };
        let events = texts(&read.events);
        assert_eq!(
            events,
            [
                "User: show the file".to_string(),
                "call view_file{\"Path\":\"a.txt\"}".to_string(),
                format!("result agy-{id}-1: file body"),
                format!("checkpoint Some({summary:?})"),
                "User: continue".to_string(),
            ]
        );
        // only the checkpoint and what followed it is still in model context
        assert_eq!(texts(read.resume_events.as_ref().unwrap()), events[3..]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn rerun_refuses_to_discard_turns_added_in_antigravity() {
        let home = temp_store("rerun");
        let provider = AgyProvider::new(home.clone());
        let s = sample();
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        // the same source can be written again
        provider.write(&s, &WriteOpts::default()).unwrap();
        // Antigravity appends a step of its own
        let con = rusqlite::Connection::open(&outcome.location).unwrap();
        con.execute(
            "insert into steps (idx, step_type, status) values (6, 15, 3)",
            [],
        )
        .unwrap();
        con.close().unwrap();
        let err = provider
            .write(&s, &WriteOpts::default())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("holds 1 step(s) added after its import"),
            "{err}"
        );
        let dry = WriteOpts {
            dry_run: true,
            ..Default::default()
        };
        assert!(provider
            .write(&s, &dry)
            .unwrap_err()
            .to_string()
            .contains("added after its import"));
        // the conversation still holds every step
        let con = rusqlite::Connection::open(&outcome.location).unwrap();
        let steps: u64 = con
            .query_row("select count(*) from steps", [], |row| row.get(0))
            .unwrap();
        con.close().unwrap();
        assert_eq!(steps, 7);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn rerun_accepts_a_conversation_imported_by_older_versions() {
        let home = temp_store("older");
        let provider = AgyProvider::new(home.clone());
        let s = sample();
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        // an import by harness-bridge 0.5.2: one step per text turn, no count in the archive
        let archive = home
            .join("brain")
            .join(&outcome.native_id)
            .join("migration-archive.json");
        let mut value: Value =
            serde_json::from_str(&std::fs::read_to_string(&archive).unwrap()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("harnessBridgeImportedSteps");
        std::fs::write(&archive, value.to_string()).unwrap();
        let con = rusqlite::Connection::open(&outcome.location).unwrap();
        con.execute_batch(
            "delete from steps where idx >= 1;
             insert into steps (idx, step_type, status) values (1, 15, 3), (2, 14, 3), (3, 15, 3), (4, 14, 3)",
        )
        .unwrap();
        con.close().unwrap();
        // sample() holds five text turns, so the new import replaces them with tool steps
        let again = provider.write(&s, &WriteOpts::default()).unwrap();
        assert_eq!(again.native_id, outcome.native_id);
        assert_eq!(again.extra["tool_steps"], 1);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn results_answer_the_call_that_the_database_names() {
        let home = temp_store("pairs");
        let id = "11111111-2222-4333-8444-555555555555";
        let logs = home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let record = |index: u64, typ: &str, extra: Value| {
            let mut o = json!({"step_index": index, "type": typ,
                               "source": if typ == "USER_INPUT" { "USER_EXPLICIT" } else { "MODEL" },
                               "status": "DONE", "created_at": "2026-10-08T12:00:00Z"});
            o.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            o
        };
        // two parallel tools: the result of the second one is written first
        let records = [
            record(
                0,
                "USER_INPUT",
                json!({"content": "<USER_REQUEST>\ngo\n</USER_REQUEST>"}),
            ),
            record(
                1,
                "PLANNER_RESPONSE",
                json!({"content": "Running.", "tool_calls": [
                {"name": "run_command", "args": {"CommandLine": "a"}},
                {"name": "run_command", "args": {"CommandLine": "b"}}]}),
            ),
            record(2, "GENERIC", json!({"content": "result of b"})),
            record(3, "GENERIC", json!({"content": "result of a"})),
            // an older build: the planner step stores no call list
            record(
                4,
                "USER_INPUT",
                json!({"content": "<USER_REQUEST>\nagain\n</USER_REQUEST>"}),
            ),
            record(
                5,
                "PLANNER_RESPONSE",
                json!({"tool_calls": [{"name": "view_file", "args": {"Path": "x"}}]}),
            ),
            record(6, "GENERIC", json!({"content": "file x"})),
        ];
        let mut transcript = String::new();
        for r in &records {
            transcript.push_str(&r.to_string());
            transcript.push('\n');
        }
        std::fs::write(logs.join("transcript.jsonl"), transcript).unwrap();

        let tool_call = |call_id: &str, name: &str, arguments: &str| {
            let mut out = enc_str(1, call_id);
            out.extend(enc_str(2, name));
            out.extend(enc_str(3, arguments));
            out
        };
        let result = |text: &str, meta: &[u8]| {
            let mut payload = enc_uint(1, STEP_GENERIC as u64);
            payload.extend(enc_bytes(5, meta));
            payload.extend(enc_bytes(140, &enc_bytes(2, &enc_str(1, text))));
            payload
        };
        let db = home.join("conversations").join(format!("{id}.db"));
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "create table steps (idx integer primary key, step_type integer not null default 0,
             status integer not null default 0, metadata blob, step_payload blob)",
        )
        .unwrap();
        let mut planner = enc_str(1, "Running.");
        planner.extend(enc_bytes(
            7,
            &tool_call("id_a", "run_command", "{\"CommandLine\":\"a\"}"),
        ));
        planner.extend(enc_bytes(
            7,
            &tool_call("id_b", "run_command", "{\"CommandLine\":\"b\"}"),
        ));
        let mut payload = enc_uint(1, STEP_PLANNER_RESPONSE as u64);
        payload.extend(enc_bytes(20, &planner));
        con.execute(
            "insert into steps (idx, step_type, status, step_payload) values (1, ?1, 3, ?2)",
            rusqlite::params![STEP_PLANNER_RESPONSE, &payload[..]],
        )
        .unwrap();
        let meta_a = enc_bytes(
            4,
            &tool_call("id_a", "run_command", "{\"CommandLine\":\"a\"}"),
        );
        let meta_b = enc_bytes(
            4,
            &tool_call("id_b", "run_command", "{\"CommandLine\":\"b\"}"),
        );
        let meta_x = enc_bytes(4, &tool_call("call_x", "view_file", "{\"Path\":\"x\"}"));
        for (idx, text, meta) in [
            (2i64, "result of b", &meta_b),
            (3, "result of a", &meta_a),
            (6, "file x", &meta_x),
        ] {
            let payload = result(text, meta);
            con.execute(
                "insert into steps (idx, step_type, status, metadata, step_payload) values (?1, ?2, 3, ?3, ?4)",
                rusqlite::params![idx, STEP_GENERIC, &meta[..], &payload[..]],
            )
            .unwrap();
        }
        con.execute(
            "insert into steps (idx, step_type, status, step_payload) values (5, ?1, 3, ?2)",
            rusqlite::params![
                STEP_PLANNER_RESPONSE,
                &enc_uint(1, STEP_PLANNER_RESPONSE as u64)[..]
            ],
        )
        .unwrap();
        con.close().unwrap();

        let read = AgyProvider::new(home.clone()).read(&reference(id)).unwrap();
        let outline: Vec<String> = read
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => Some(format!("call {call_id} {name} {arguments}")),
                EventKind::ToolResult { call_id, text } => Some(format!("result {call_id} {text}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            outline,
            [
                "call id_a run_command {\"CommandLine\":\"a\"}".to_string(),
                "call id_b run_command {\"CommandLine\":\"b\"}".to_string(),
                "result id_b result of b".to_string(),
                "result id_a result of a".to_string(),
                "call call_x view_file {\"Path\":\"x\"}".to_string(),
                "result call_x file x".to_string(),
            ]
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_checkpoint_without_a_summary_leaves_no_marker() {
        let home = temp_store("marker");
        let id = "11111111-2222-4333-8444-555555555555";
        let logs = home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        // an older build wrote this text where the summary belongs
        let transcript = [
            json!({"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "status": "DONE",
                   "created_at": "2026-08-31T19:42:00Z", "content": "<USER_REQUEST>\nlook\n</USER_REQUEST>"}),
            json!({"step_index": 1, "type": "CHECKPOINT", "source": "SYSTEM", "status": "DONE",
                   "created_at": "2026-08-31T19:42:05Z",
                   "content": "{{ CHECKPOINT 0 }}\n **The earlier parts of this conversation have been summarized above.**"}),
            json!({"step_index": 2, "type": "USER_INPUT", "source": "USER_EXPLICIT", "status": "DONE",
                   "created_at": "2026-08-31T19:42:10Z", "content": "<USER_REQUEST>\nnext\n</USER_REQUEST>"}),
        ]
        .map(|record| record.to_string())
        .join("\n");
        std::fs::write(logs.join("transcript.jsonl"), format!("{transcript}\n")).unwrap();
        let read = AgyProvider::new(home.clone()).read(&reference(id)).unwrap();
        assert_eq!(read.events.len(), 2);
        assert!(read
            .events
            .iter()
            .all(|event| matches!(event.kind, EventKind::Message { .. })));
        assert!(read.resume_events.is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reading_keeps_the_thought_text_of_a_response() {
        let home = temp_store("thinking");
        let id = "11111111-2222-4333-8444-555555555555";
        let logs = home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        // a response can hold thought text and a tool call without message text
        let transcript = [
            json!({"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "status": "DONE",
                   "created_at": "2026-10-08T12:00:00Z", "content": "<USER_REQUEST>\nlook\n</USER_REQUEST>"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
                   "created_at": "2026-10-08T12:00:05Z",
                   "thinking": "**Reading the file**\n\nThe task needs the file.",
                   "tool_calls": [{"name": "view_file", "args": {"Path": "a.txt"}}]}),
            json!({"step_index": 2, "type": "VIEW_FILE", "source": "MODEL", "status": "DONE",
                   "created_at": "2026-10-08T12:00:06Z", "content": "file body"}),
            json!({"step_index": 3, "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
                   "created_at": "2026-10-08T12:00:07Z", "thinking": "  ", "content": "Done."}),
        ]
        .map(|record| record.to_string())
        .join("\n");
        std::fs::write(logs.join("transcript.jsonl"), format!("{transcript}\n")).unwrap();
        let read = AgyProvider::new(home.clone()).read(&reference(id)).unwrap();
        let kinds: Vec<&str> = read
            .events
            .iter()
            .map(|event| match &event.kind {
                EventKind::Message {
                    role: Role::User, ..
                } => "user",
                EventKind::Reasoning { .. } => "reasoning",
                EventKind::Message {
                    role: Role::Assistant,
                    ..
                } => "assistant",
                EventKind::ToolCall { .. } => "call",
                EventKind::ToolResult { .. } => "result",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["user", "reasoning", "call", "result", "assistant"]);
        assert!(matches!(
            &read.events[1].kind,
            EventKind::Reasoning { text } if text.starts_with("**Reading the file**")
        ));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn resume_context_keeps_a_call_with_a_result_across_a_checkpoint() {
        let home = temp_store("across");
        let id = "11111111-2222-4333-8444-555555555555";
        let logs = home
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let record = |index: u64, typ: &str, source: &str, extra: Value| {
            let mut o = json!({"step_index": index, "type": typ, "source": source,
                               "status": "DONE", "created_at": "2026-10-08T12:00:00Z"});
            o.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            o
        };
        // Antigravity placed the checkpoint between two calls and their results
        let records = [
            record(
                0,
                "USER_INPUT",
                "USER_EXPLICIT",
                json!({"content": "<USER_REQUEST>\ncheck\n</USER_REQUEST>"}),
            ),
            record(
                1,
                "PLANNER_RESPONSE",
                "MODEL",
                json!({"content": "Checking both.", "tool_calls": [
                {"name": "run_command", "args": {"CommandLine": "a"}}, {"name": "run_command", "args": {"CommandLine": "b"}}]}),
            ),
            record(
                2,
                "CHECKPOINT",
                "SYSTEM",
                json!({"content": "# Resuming from a compaction\nsummary"}),
            ),
            record(3, "GENERIC", "MODEL", json!({"content": "result a"})),
            record(4, "GENERIC", "MODEL", json!({"content": "result b"})),
            record(
                5,
                "USER_INPUT",
                "USER_EXPLICIT",
                json!({"content": "<USER_REQUEST>\nnext\n</USER_REQUEST>"}),
            ),
        ];
        let mut transcript = String::new();
        for r in &records {
            transcript.push_str(&r.to_string());
            transcript.push('\n');
        }
        std::fs::write(logs.join("transcript.jsonl"), transcript).unwrap();

        let read = AgyProvider::new(home.clone()).read(&reference(id)).unwrap();
        let outline = |events: &[Event]| -> Vec<String> {
            events
                .iter()
                .map(|event| match &event.kind {
                    EventKind::Message { role, text, .. } => format!("{role:?} {text}"),
                    EventKind::ToolCall { arguments, .. } => format!("call {arguments}"),
                    EventKind::ToolResult { text, .. } => format!("result {text}"),
                    EventKind::Compaction { text, .. } => {
                        format!("checkpoint {}", text.as_deref().unwrap_or(""))
                    }
                    _ => "other".into(),
                })
                .collect()
        };
        // the transcript keeps the stored order
        assert_eq!(
            outline(&read.events),
            [
                "User check".to_string(),
                "Assistant Checking both.".to_string(),
                "call {\"CommandLine\":\"a\"}".to_string(),
                "call {\"CommandLine\":\"b\"}".to_string(),
                "checkpoint # Resuming from a compaction\nsummary".to_string(),
                "result result a".to_string(),
                "result result b".to_string(),
                "User next".to_string(),
            ]
        );
        // the context starts with the summary, then keeps each call in front of its result
        assert_eq!(
            outline(read.resume_events.as_ref().unwrap()),
            [
                "checkpoint # Resuming from a compaction\nsummary".to_string(),
                "Assistant Checking both.".to_string(),
                "call {\"CommandLine\":\"a\"}".to_string(),
                "call {\"CommandLine\":\"b\"}".to_string(),
                "result result a".to_string(),
                "result result b".to_string(),
                "User next".to_string(),
            ]
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn children_come_from_the_index_and_rows_without_data_are_not_listed() {
        let home = temp_store("links");
        let provider = AgyProvider::new(home.clone());
        let root = provider.write(&sample(), &WriteOpts::default()).unwrap();
        let child = provider
            .write(
                &Session {
                    id: "child".into(),
                    parent_session: Some(root.native_id.clone()),
                    ..sample()
                },
                &WriteOpts::default(),
            )
            .unwrap();
        let listed = |id: &str| provider.discover().unwrap().iter().any(|r| r.id == id);
        assert!(listed(&root.native_id) && listed(&child.native_id));
        let kids = provider.children(&reference(&root.native_id)).unwrap();
        assert_eq!(
            kids.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [child.native_id.as_str()]
        );

        // a sub-conversation made in Antigravity: an index row and a file, no archive
        let native = "22222222-2222-4333-8444-555555555555";
        let index = provider.summaries_db();
        let con = rusqlite::Connection::open(&index).unwrap();
        con.execute(
            "insert into conversation_summaries (conversation_id, title, preview, step_count,
             last_modified_time, workspace_uris, last_user_input_time, parent_conversation_id,
             nesting_depth, app_data_dir)
             values (?1, 'native child', '', 3, '2026-10-08 12:00:00+00:00', '[]',
                     '2026-10-08 12:00:00+00:00', ?2, 1, 'antigravity-cli')",
            rusqlite::params![native, root.native_id],
        )
        .unwrap();
        con.close().unwrap();
        let file = home.join("conversations").join(format!("{native}.db"));
        std::fs::write(&file, []).unwrap();
        let mut ids = provider
            .children(&reference(&root.native_id))
            .unwrap()
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>();
        ids.sort();
        let mut expected = [child.native_id.clone(), native.to_string()];
        expected.sort();
        assert_eq!(ids, expected);
        assert!(listed(native));

        // the file is gone: the row alone cannot be read or migrated
        std::fs::remove_file(&file).unwrap();
        assert!(!listed(native));
        assert_eq!(
            provider
                .children(&reference(&root.native_id))
                .unwrap()
                .len(),
            1
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn fallback_decode_reads_checkpoints_and_leaves_error_steps_alone() {
        // 17 is an error message in the step schema, not a tool call
        let mut call = enc_str(1, "call_1");
        call.extend(enc_str(2, "view_file"));
        call.extend(enc_str(3, "{}"));
        let metadata = enc_bytes(4, &call);
        let mut error = enc_uint(1, 17);
        error.extend(enc_bytes(5, &metadata));
        assert!(decode_step(17, &error).is_empty());

        let mut tool = enc_uint(1, 8);
        tool.extend(enc_bytes(5, &metadata));
        assert_eq!(decode_step(8, &tool).len(), 1);

        let mut checkpoint = enc_uint(1, 23);
        checkpoint.extend(enc_bytes(30, &enc_str(5, "summary")));
        assert!(matches!(
            decode_step(23, &checkpoint).as_slice(),
            [EventKind::Compaction { text: Some(text), .. }] if text == "summary"
        ));

        let mut history = enc_uint(1, 98);
        history.extend(enc_bytes(111, &enc_str(1, "earlier summary")));
        assert!(matches!(
            decode_step(98, &history).as_slice(),
            [EventKind::Compaction { text: Some(text), .. }] if text == "earlier summary"
        ));
    }

    #[test]
    fn turns_added_in_antigravity_join_the_archived_transcript() {
        let home = temp_store("continued");
        let provider = AgyProvider::new(home.clone());
        let mut s = session(vec![
            message(Role::User, "superseded request", BASE),
            message(Role::Assistant, "superseded answer", BASE + 1),
        ]);
        s.events
            .push(message(Role::User, "current task", BASE + 60_000));
        s.resume_events = Some(vec![message(Role::User, "current task", BASE + 60_000)]);
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        // Antigravity appends a native answer to the transcript
        let logs = home
            .join("brain")
            .join(&outcome.native_id)
            .join(".system_generated")
            .join("logs");
        for name in ["transcript.jsonl", "transcript_full.jsonl"] {
            let mut lines = std::fs::read_to_string(logs.join(name)).unwrap();
            lines.push_str(
                &json!({"step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE",
                        "status": "DONE", "created_at": "2026-10-08T12:01:00Z",
                        "content": "native answer"})
                .to_string(),
            );
            lines.push('\n');
            std::fs::write(logs.join(name), lines).unwrap();
        }
        let read = provider.read(&reference(&outcome.native_id)).unwrap();
        let texts: Vec<&str> = read
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::Message { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            [
                "superseded request",
                "superseded answer",
                "current task",
                "native answer"
            ]
        );
        let context = serde_json::to_string(read.resume_events.as_ref().unwrap()).unwrap();
        assert!(context.contains("current task") && context.contains("native answer"));
        assert!(!context.contains("superseded"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn unanswered_calls_and_missing_results_still_form_valid_history() {
        let home = temp_store("pending");
        let provider = AgyProvider::new(home.clone());
        let s = session(vec![
            message(Role::User, "go", BASE),
            tool_use("a", "Read", json!({"file_path": "x"}), BASE + 1),
            tool_use("b", "Write", json!({"file_path": "y"}), BASE + 1),
            tool_result("b", "written", BASE + 2),
            message(Role::Assistant, "done", BASE + 3),
            tool_result("", "orphan output", BASE + 4),
        ]);
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        let rows = rows(&outcome.location);
        let types: Vec<i64> = rows.iter().map(|(t, _, _)| *t).collect();
        // planner(2 calls), result of b, placeholder result of a, answer, orphan result
        assert_eq!(types, [14, 15, 132, 132, 15, 132]);
        let planner = field(&rows[1].2, 20);
        assert_eq!(sub(&planner, 7).len(), 2);
        let stored = |row: usize| {
            let generic = field(&rows[row].2, 140);
            let tool = sub(&generic, 1)
                .iter()
                .find(|entry| text(entry, 1) == "ToolName")
                .map(|entry| text(entry, 2))
                .unwrap_or_default();
            (tool, text(&field(&generic, 2), 1))
        };
        // the result that names b answers b; a then gets its placeholder
        assert_eq!(stored(2), ("Write".into(), "written".into()));
        assert_eq!(stored(3).0, "Read");
        assert!(stored(3).1.contains("recorded no result"));
        // a result without any call is kept as a result of an unknown tool
        assert_eq!(stored(5).0, "unknown_tool");
        assert!(stored(5).1.contains("orphan output"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn dry_run_builds_the_steps_without_writing() {
        let home = temp_store("dry");
        let provider = AgyProvider::new(home.clone());
        let outcome = provider
            .write(
                &sample(),
                &WriteOpts {
                    dry_run: true,
                    ..WriteOpts::default()
                },
            )
            .unwrap();
        assert_eq!(outcome.extra["dry_run"], true);
        assert_eq!(outcome.extra["steps"], 6);
        assert!(!home.exists());
    }

    #[test]
    fn ide_flavor_uses_the_project_that_owns_the_workspace() {
        let gemini = temp_store("ide");
        let ide = gemini.join("antigravity");
        let projects = gemini.join("config").join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join("proj-1.json"),
            json!({"id": "proj-1", "name": "Demo",
                   "projectResources": {"resources": [{"folderUri": "file:///c%3A/work/demo%20repo"}]}})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            projects.join("proj-2.json"),
            // desktop app 2.39 stores the folder of a git workspace under gitFolder
            json!({"id": "proj-2", "name": "Main",
                   "projectResources": {"resources": [{"gitFolder": {
                       "folderUri": "file:///d%3A/GitHub/main", "defaultBranch": "main"}}]}})
            .to_string(),
        )
        .unwrap();
        let provider = AgyProvider::ide(ide.clone());
        let outcome = provider.write(&sample(), &WriteOpts::default()).unwrap();
        assert_eq!(outcome.provider, "agy-ide");
        assert_eq!(outcome.extra["target"], "antigravity-ide");
        assert_eq!(outcome.extra["project_id"], "proj-1");
        let con = rusqlite::Connection::open(&outcome.location).unwrap();
        let source: i64 = con
            .query_row("select source from trajectory_meta", [], |row| row.get(0))
            .unwrap();
        assert_eq!(source, TRAJECTORY_SOURCE_CASCADE_CLIENT);
        let blob: Vec<u8> = con
            .query_row("select data from trajectory_metadata_blob", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(text(&blob, 18), "proj-1");
        con.close().unwrap();
        let index = index_row(&ide, &outcome.native_id);
        let value = |column: &str| {
            index
                .iter()
                .find(|(name, _)| name == column)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        assert_eq!(value("project_id"), SqlValue::Text("proj-1".into()));
        assert_eq!(value("app_data_dir"), SqlValue::Text("antigravity".into()));
        assert_eq!(value("source"), SqlValue::Text(String::new()));
        assert_eq!(
            value("parent_conversation_id"),
            SqlValue::Text(String::new())
        );
        assert_eq!(value("nesting_depth"), SqlValue::Integer(0));

        let git = Session {
            cwd: Some("D:\\GitHub\\main".into()),
            ..sample()
        };
        let outcome = provider.write(&git, &WriteOpts::default()).unwrap();
        assert_eq!(outcome.extra["project_id"], "proj-2");

        // a folder outside every project, and a session without a folder
        let elsewhere = Session {
            cwd: Some("D:\\elsewhere".into()),
            ..sample()
        };
        let outcome = provider.write(&elsewhere, &WriteOpts::default()).unwrap();
        assert_eq!(outcome.extra["project_id"], "outside-of-project");
        let nowhere = Session {
            cwd: None,
            ..sample()
        };
        let outcome = provider.write(&nowhere, &WriteOpts::default()).unwrap();
        assert_eq!(outcome.extra["project_id"], "outside-of-project");
        std::fs::remove_dir_all(gemini).unwrap();
    }

    #[test]
    fn children_link_to_the_translated_parent() {
        let home = temp_store("family");
        let provider = AgyProvider::new(home.clone());
        let root = provider.write(&sample(), &WriteOpts::default()).unwrap();
        let mut child = session(vec![
            message(Role::User, "child task", BASE),
            message(Role::Assistant, "child answer", BASE + 1),
        ]);
        child.id = "child".into();
        child.parent_session = Some(root.native_id.clone());
        let kid = provider.write(&child, &WriteOpts::default()).unwrap();
        let index = index_row(&home, &kid.native_id);
        let value = |column: &str| {
            index
                .iter()
                .find(|(name, _)| name == column)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        assert_eq!(
            value("parent_conversation_id"),
            SqlValue::Text(root.native_id.clone())
        );
        assert_eq!(value("nesting_depth"), SqlValue::Integer(1));
        let con = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
        let parent: String = con
            .query_row(
                "select parent_id from conversation_parents where conversation_id = ?1",
                [&kid.native_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(parent, root.native_id);
        con.close().unwrap();
        let listed = provider.discover().unwrap();
        let root_ref = listed.iter().find(|r| r.id == root.native_id).unwrap();
        let children = provider.children(root_ref).unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, kid.native_id);
        assert_eq!(
            provider.read(&children[0]).unwrap().parent_session,
            Some(root.native_id.clone())
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn native_export_retains_context_archive_and_parent_links() {
        let home = temp_store("export");
        let provider = AgyProvider::new(home.clone());
        let mut s = session(vec![
            message(Role::User, "obsolete archive", BASE),
            message(Role::Assistant, "obsolete answer", BASE + 1),
        ]);
        s.title = Some("Title".into());
        s.events
            .push(message(Role::User, "current task", BASE + 60_000));
        s.resume_events = Some(vec![message(Role::User, "current task", BASE + 60_000)]);
        let outcome = provider.write(&s, &WriteOpts::default()).unwrap();
        let read = provider.read(&reference(&outcome.native_id)).unwrap();
        assert!(serde_json::to_string(&read.events)
            .unwrap()
            .contains("obsolete archive"));
        let context = serde_json::to_string(read.resume_events.as_ref().unwrap()).unwrap();
        assert!(context.contains("current task"));
        assert!(!context.contains("obsolete archive"));
        s.id = "child".into();
        s.parent_session = Some(outcome.native_id.clone());
        provider.write(&s, &WriteOpts::default()).unwrap();
        let root_ref = provider
            .discover()
            .unwrap()
            .into_iter()
            .find(|r| r.id == outcome.native_id)
            .unwrap();
        let children = provider.children(&root_ref).unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(
            provider.read(&children[0]).unwrap().parent_session,
            Some(root_ref.id.clone())
        );
        let portable_file = home.join("family.hbridge.json");
        crate::portable::Bundle::collect(&provider, root_ref.clone(), true)
            .unwrap()
            .save(&portable_file, false)
            .unwrap();
        let portable = crate::portable::Bundle::load(&portable_file).unwrap();
        let transferred = crate::family::migrate(
            &portable,
            &provider,
            portable.root(),
            &WriteOpts::default(),
            true,
            750000,
            crate::resume::Options::default(),
        )
        .unwrap();
        assert_eq!(
            transferred.extra["child_sessions"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_ne!(transferred.native_id, root_ref.id);
        let transferred_root = provider
            .discover()
            .unwrap()
            .into_iter()
            .find(|r| r.id == transferred.native_id)
            .unwrap();
        // the translated family keeps its link to the new parent only
        let transferred_children = provider.children(&transferred_root).unwrap();
        assert_eq!(transferred_children.len(), 1);
        assert_eq!(
            provider
                .read(&transferred_children[0])
                .unwrap()
                .parent_session,
            Some(transferred_root.id.clone())
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn uris_match_across_the_forms_antigravity_writes() {
        assert_eq!(
            file_uri("C:\\work\\demo repo"),
            "file:///C:/work/demo%20repo"
        );
        assert_eq!(file_uri("/home/u/proj"), "file:///home/u/proj");
        assert_eq!(
            normalize_uri("file:///c%3A/work/demo%20repo/"),
            normalize_uri("file:///C:/work/demo repo")
        );
        assert_eq!(
            normalize_uri("file:///e%3A/Work/Demo%20App"),
            "e:/work/demo app"
        );
    }

    #[test]
    fn workspace_paths_become_native_folders() {
        let windows = |drive: &str| {
            if cfg!(windows) {
                drive.replace('/', "\\")
            } else {
                drive.to_string()
            }
        };
        assert_eq!(
            workspace_path("file:///D:/GitHub/demo-repos-main"),
            windows("D:/GitHub/demo-repos-main")
        );
        assert_eq!(
            workspace_path("file:///e%3A/Projects/DemoApp"),
            windows("E:/Projects/DemoApp")
        );
        assert_eq!(
            workspace_path("file:///G:/My%20Drive/School%20-%20Fall/CS211"),
            windows("G:/My Drive/School - Fall/CS211")
        );
        // a POSIX path keeps its form on every platform
        assert_eq!(
            workspace_path("file:///home/u/demo%20repo"),
            "/home/u/demo repo"
        );
        assert_eq!(workspace_path(""), "");
        assert_eq!(
            workspace_path("D:\\already\\native"),
            windows("D:/already/native")
        );
        if cfg!(windows) {
            assert_eq!(
                workspace_path("file://server/share/demo"),
                "\\\\server\\share\\demo"
            );
        }
    }
}
