//! OpenCode 2.4.5 stores imported v2 snapshots as a session, one row per
//! message and an aggregate cursor. Its importer creates no synthetic events.
use crate::ir::SessionRef;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use std::path::Path;

fn open(home: &Path, writable: bool) -> Result<Connection> {
    let path = home.join("opencode.db");
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(&path, flags)
        .with_context(|| format!("Initialize {} in OpenCode first", path.display()))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
    db.prepare("SELECT s.resume_attempts,m.seq,p.ordinal,e.owner_id FROM session_v2 s,session_message m,session_part p,event_sequence e LIMIT 0")
        .context("Expected an initialized OpenCode 2.4.5 database")?;
    Ok(db)
}

pub(super) fn discover(home: &Path) -> Result<Vec<SessionRef>> {
    list(home, None)
}

pub(super) fn children(home: &Path, id: &str) -> Result<Vec<SessionRef>> {
    list(home, Some(id))
}

fn list(home: &Path, parent: Option<&str>) -> Result<Vec<SessionRef>> {
    let mut out = Vec::new();
    stream(home, parent, &mut |reference| {
        out.push(reference);
        true
    })?;
    Ok(out)
}

pub(super) fn stream(
    home: &Path,
    parent: Option<&str>,
    emit: &mut dyn FnMut(SessionRef) -> bool,
) -> Result<()> {
    if parent.is_none() && !home.join("opencode.db").try_exists()? {
        return Ok(());
    }
    let db = open(home, false)?;
    let mut stmt = db.prepare(
        "SELECT id,title,directory,time_created,time_updated,
        json_type(metadata,'$.harness_bridge') IS 'object'
        FROM session_v2 WHERE (?1 IS NULL OR parent_id=?1) ORDER BY time_updated DESC,id",
    )?;
    let rows = stmt.query_map([parent], |r| {
        let id: String = r.get(0)?;
        Ok(SessionRef {
            provider: "opencode".into(),
            locator: format!("{}#{id}", home.join("opencode.db").display()),
            id,
            title: r.get(1)?,
            cwd: r.get(2)?,
            created_ms: r.get(3)?,
            updated_ms: r.get(4)?,
            migrated: r.get(5)?,
        })
    })?;
    for row in rows {
        if !emit(row?) {
            break;
        }
    }
    Ok(())
}

pub(super) fn read(home: &Path, id: &str) -> Result<Value> {
    let mut db = open(home, false)?;
    let tx = db.transaction()?;
    snapshot(&tx, id)
}

fn snapshot(db: &Connection, id: &str) -> Result<Value> {
    let mut session=db.prepare("SELECT title,directory,time_created,time_updated,parent_id,metadata,
        fork_session_id IS NULL AND fork_boundary IS NULL AND revert IS NULL AND time_compacting IS NULL
        AND (time_busy IS NULL OR (time_idle IS NOT NULL AND time_idle >= time_busy))
        FROM session_v2 WHERE id=?1")?;
    let mut rows = session.query([id])?;
    let r = rows.next()?.context("OpenCode session not found")?;
    ensure!(
        r.get::<_, bool>(6)?,
        "Cannot replay a forked, reverted, busy or compacting OpenCode session"
    );
    let metadata: Option<String> = r.get(5)?;
    let mut info = json!({"id":id,"title":r.get::<_,Option<String>>(0)?,
        "location":{"directory":r.get::<_,String>(1)?},
        "time":{"created":r.get::<_,i64>(2)?,"updated":r.get::<_,i64>(3)?}});
    if let Some(mid) = r.get::<_, Option<String>>(4)? {
        info["parentID"] = json!(mid);
    }
    if let Some(raw) = metadata {
        info["metadata"] = serde_json::from_str(&raw)?;
    }
    let mut stmt =
        db.prepare("SELECT id,type,data FROM session_message WHERE session_id=?1 ORDER BY seq")?;
    let mut rows = stmt.query([id])?;
    // Live clients stream assistant content to separate rows. The native
    // importer instead stores inline content. Never replay both forms.
    let mut parts = std::collections::HashMap::<String, Vec<Value>>::new();
    let mut part_stmt=db.prepare("SELECT message_id,ordinal,type,data FROM session_part WHERE session_id=?1 ORDER BY message_id,ordinal")?;
    let mut part_rows = part_stmt.query([id])?;
    while let Some(row) = part_rows.next()? {
        let content = parts.entry(row.get(0)?).or_default();
        let part: Value = serde_json::from_str(&row.get::<_, String>(3)?)?;
        ensure!(
            row.get::<_, usize>(1)? == content.len() && part["type"] == row.get::<_, String>(2)?,
            "Invalid OpenCode part order or type"
        );
        content.push(part);
    }
    let mut messages = vec![];
    while let Some(row) = rows.next()? {
        let mut msg: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
        ensure!(msg.is_object(), "Invalid OpenCode message");
        let mid = row.get::<_, String>(0)?;
        msg["id"] = json!(mid);
        msg["type"] = json!(row.get::<_, String>(1)?);
        if let Some(content) = parts.remove(&mid) {
            ensure!(
                msg["type"] == "assistant" && msg["content"] == json!([]),
                "Ambiguous OpenCode split content"
            );
            msg["content"] = Value::Array(content);
        }
        messages.push(msg);
    }
    ensure!(parts.is_empty(), "OpenCode session contains orphaned parts");
    Ok(json!({"info":info,"messages":messages}))
}

// Reuse the client's own project identity. Inventing a project id can put
// the session in a second, disconnected workspace for the same directory.
fn project(db: &Connection, cwd: &Path) -> Result<(String, String)> {
    let mut stmt=db.prepare("SELECT id,worktree FROM project WHERE time_archived IS NULL ORDER BY length(worktree) DESC")?;
    let mut rows = stmt.query([])?;
    let mut best = None;
    while let Some(r) = rows.next()? {
        let base = r.get::<_, String>(1)?;
        if base.is_empty() {
            continue;
        }
        if let Ok(relative) = cwd.strip_prefix(&base) {
            if let Some((_, _, len)) = &best {
                ensure!(
                    *len != Path::new(&base).components().count(),
                    "Ambiguous OpenCode project for {}",
                    cwd.display()
                );
                continue;
            }
            best = Some((
                r.get::<_, String>(0)?,
                relative.to_string_lossy().replace('\\', "/"),
                Path::new(&base).components().count(),
            ));
        }
    }
    best.map(|(id, path, _)| (id, path)).with_context(|| {
        format!(
            "Open {} in OpenCode first to register its project",
            cwd.display()
        )
    })
}

pub(super) fn write(home: &Path, data: &Value, dry_run: bool) -> Result<()> {
    let mut db = open(home, !dry_run)?;
    let tx = db.transaction_with_behavior(if dry_run {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    })?;
    let info = &data["info"];
    let id = info["id"].as_str().context("Missing session id")?;
    let messages = data["messages"].as_array().context("Missing messages")?;
    let directory = info["location"]["directory"]
        .as_str()
        .context("Missing OpenCode directory")?;
    let (project, path) = project(&tx, Path::new(directory))?;
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_v2 WHERE id=?1)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        let stored = snapshot(&tx, id)?;
        for key in ["title", "location", "parentID", "metadata", "time"] {
            ensure!(
                stored["info"][key] == info[key],
                "OpenCode destination changed ({key}), refusing to overwrite"
            );
        }
        ensure!(
            stored["messages"] == data["messages"],
            "OpenCode destination changed, refusing to overwrite"
        );
        return Ok(());
    }
    ensure!(
        !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM event_sequence WHERE aggregate_id=?1)",
            [id],
            |r| r.get::<_, bool>(0)
        )?,
        "OpenCode aggregate already exists"
    );
    let created = info["time"]["created"]
        .as_i64()
        .context("Missing creation time")?;
    let updated = info["time"]["updated"]
        .as_i64()
        .context("Missing update time")?;
    if !dry_run {
        tx.execute("INSERT INTO session_v2(id,project_id,parent_id,slug,directory,path,title,version,metadata,agent,time_created,time_updated)
            VALUES(?1,?2,?3,?4,?5,?6,?7,'2.4.5',?8,?9,?10,?11)",
            params![id,project,info["parentID"].as_str(),format!("import-{id}"),directory,path,info["title"].as_str(),info["metadata"].to_string(),info["agent"].as_str(),created,updated])?;
        tx.execute(
            "INSERT INTO event_sequence(aggregate_id,seq) VALUES(?1,?2)",
            params![id, messages.len()],
        )?;
    }
    let mut collision = tx.prepare("SELECT EXISTS(SELECT 1 FROM session_message WHERE id=?1)")?;
    let mut insert=tx.prepare("INSERT INTO session_message(id,session_id,type,seq,time_created,time_updated,data) VALUES(?1,?2,?3,?4,?5,?6,?7)")?;
    for (i, message) in messages.iter().enumerate() {
        let mid = message["id"].as_str().context("Missing message id")?;
        ensure!(
            !collision.query_row([mid], |r| r.get::<_, bool>(0))?,
            "OpenCode message id collision"
        );
        if !dry_run {
            let mut payload = message.as_object().context("Invalid message")?.clone();
            payload.remove("type");
            payload.remove("id");
            insert.execute(params![
                mid,
                id,
                message["type"].as_str(),
                i + 1,
                message["time"]["created"].as_i64(),
                updated,
                serde_json::to_string(&payload)?
            ])?;
        }
    }
    drop(insert);
    drop(collision);
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_stream_reassembles_live_parts_in_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        let db = Connection::open(home.join("opencode.db"))?;
        db.execute_batch(include_str!("../../../tests/corpus/opencode.sql"))?;
        db.execute_batch(r#"
            INSERT INTO project(id,worktree,time_created,time_updated,sandboxes)
                VALUES('p','/work',1,2,'[]');
            INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated,time_busy)
                VALUES('s','p','sample','/work','2.4.5',1,2,2);
            INSERT INTO session_message VALUES('m','s','assistant',6,1,2,'{"content":[],"time":{"created":1}}');
            INSERT INTO session_part VALUES
                ('m','s',1,'text',NULL,1,2,'{"type":"text","text":"answer"}'),
                ('m','s',0,'reasoning',NULL,1,2,'{"type":"reasoning","text":"first"}');
        "#)?;
        assert!(read(home, "s").is_err());
        db.execute_batch("UPDATE session_v2 SET time_idle=3")?;
        let data = read(home, "s")?;
        assert_eq!(data["messages"][0]["content"][0]["text"], "first");
        assert_eq!(data["messages"][0]["content"][1]["text"], "answer");
        db.execute_batch("DELETE FROM session_part WHERE ordinal=0")?;
        assert!(read(home, "s").is_err());
        Ok(())
    }

    #[test]
    fn snapshot_is_atomic_and_refuses_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        assert!(discover(home)?.is_empty());
        let db = Connection::open(home.join("opencode.db"))?;
        let mut data = json!({
            "info":{"id":"ses_a","location":{"directory":"/work/pkg"},"parentID":"ses_p","title":"Test","time":{"created":1,"updated":2},"metadata":{"harness_bridge":{}}},
            "messages":[{"id":"msg_a","type":"user","time":{"created":1},"text":"test"}]
        });
        assert!(write(home, &data, false).is_err());
        db.execute_batch(include_str!("../../../tests/corpus/opencode.sql"))?;
        assert!(write(home, &data, true).is_err());
        db.execute_batch("INSERT INTO project(id,worktree,time_created,time_updated,sandboxes) VALUES('p','/work',1,2,'[]')")?;
        write(home, &data, true)?;
        assert!(discover(home)?.is_empty());
        write(home, &data, false)?;
        write(home, &data, false)?;
        assert_eq!(read(home, "ses_a")?, data);
        assert!(children(home, "ses_p")?[0].migrated);
        data["info"]["id"] = json!("ses_b");
        assert!(write(home, &data, false).is_err());
        assert_eq!(discover(home)?.len(), 1);
        assert_eq!(
            db.query_row("SELECT count(*) FROM event_sequence", [], |r| r
                .get::<_, usize>(0))?,
            1
        );
        data["info"]["id"] = json!("ses_a");
        db.execute_batch("UPDATE session_message SET data=json_set(data,'$.text','changed')")?;
        assert!(write(home, &data, true).is_err());
        assert!(write(home, &data, false).is_err());
        assert_eq!(read(home, "ses_a")?["messages"][0]["text"], "changed");
        db.execute_batch("UPDATE session_v2 SET revert='{}'")?;
        assert!(read(home, "ses_a").is_err());
        Ok(())
    }
}
