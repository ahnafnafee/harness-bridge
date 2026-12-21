//! Workers send bounded metadata batches. Only the HTTP thread owns the index,
//! so a slow store can never hold a lock needed by a request.
use crate::{
    ir::SessionRef,
    providers::{self, Homes, ProviderInfo, CATALOG},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const PAGE_SIZE: usize = 50;
const WORKERS: usize = 4;

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Query {
    source: String,
    folder: Option<String>,
    query: String,
    sort: Sort,
    page: usize,
    refresh: bool,
}

#[derive(Default, Deserialize, PartialEq, Eq)]
enum Sort {
    #[default]
    #[serde(rename = "Newest first")]
    Newest,
    #[serde(rename = "Oldest first")]
    Oldest,
    #[serde(rename = "Title A–Z")]
    Title,
}

#[derive(Serialize)]
struct Status {
    info: ProviderInfo,
    sessions: usize,
    problem: Option<String>,
    scanning: bool,
}

enum Update {
    Web(Result<&'static str>),
    Batch(&'static str, Vec<SessionRef>),
    Done(&'static str, Result<()>),
}

fn scan(name: &'static str, homes: &Homes, tx: &SyncSender<Update>, cancel: &AtomicBool) {
    let mut batch = Vec::new();
    let mut last = Instant::now();
    let mut first = true;
    let result = providers::provider_named(name, homes).and_then(|provider| {
        provider.discover_stream(&mut |row| {
            if cancel.load(Relaxed) {
                return false;
            }
            batch.push(row);
            if first || batch.len() >= 128 || last.elapsed() >= Duration::from_millis(80) {
                first = false;
                last = Instant::now();
                return tx
                    .send(Update::Batch(name, std::mem::take(&mut batch)))
                    .is_ok();
            }
            true
        })
    });
    if !batch.is_empty() {
        let _ = tx.send(Update::Batch(name, batch));
    }
    let _ = tx.send(Update::Done(name, result));
}

struct Row {
    session: SessionRef,
    search: String,
    title: String,
}

#[derive(Default)]
struct View {
    filter: Query,
    folders: BTreeSet<String>,
    indices: Vec<usize>,
    indexed: usize,
}

#[derive(Default)]
pub(super) struct Index {
    rows: Vec<Row>,
    statuses: Vec<Status>,
    view: View,
    revision: u64,
    workers: Vec<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    updates: Option<Receiver<Update>>,
}

impl Index {
    pub(super) fn reset(&mut self) {
        self.cancel.store(true, Relaxed);
        // Disconnect blocked senders and discard every queued result of the
        // old generation. Do not wait here for a filesystem call to finish.
        self.updates = None;
        self.rows.clear();
        self.statuses.clear();
        self.view = View::default();
        self.revision += 1;
    }

    fn pending(&mut self, homes: &Homes) {
        self.statuses = CATALOG
            .iter()
            .filter(|p| !p.export_required || homes.export.is_some())
            .map(|&info| Status {
                info,
                sessions: 0,
                problem: None,
                scanning: true,
            })
            .collect();
    }

    fn start(&mut self, homes: &Homes) -> Result<()> {
        let mut jobs = vec![Some("codex"), Some("claude"), Some("dsh")];
        if homes.export.is_some() {
            jobs.push(None);
        }
        jobs.extend(
            CATALOG
                .iter()
                .filter(|p| !p.export_required && !matches!(p.name, "codex" | "claude" | "dsh"))
                .map(|p| Some(p.name)),
        );
        let jobs = Arc::new(jobs);
        let next = Arc::new(AtomicUsize::new(0));
        self.cancel = Arc::default();
        let (tx, rx) = mpsc::sync_channel(128);
        for _ in 0..WORKERS {
            let (jobs, next, tx, homes, cancel) = (
                jobs.clone(),
                next.clone(),
                tx.clone(),
                homes.clone(),
                self.cancel.clone(),
            );
            let worker = thread::Builder::new()
                .name("session-scan".into())
                .spawn(move || {
                    while !cancel.load(Relaxed) {
                        let Some(&job) = jobs.get(next.fetch_add(1, Relaxed)) else {
                            break;
                        };
                        let name = match job {
                            Some(name) => name,
                            None => {
                                let format =
                                    providers::web::Export::open(homes.export.as_deref().unwrap())
                                        .and_then(|export| providers::web::Format::detect(&export))
                                        .map(|format| format.name());
                                let name = format.as_ref().ok().copied();
                                if tx.send(Update::Web(format)).is_err() {
                                    break;
                                }
                                let Some(name) = name else { continue };
                                name
                            }
                        };
                        scan(name, &homes, &tx, &cancel);
                    }
                });
            match worker {
                Ok(thread) => self.workers.push(thread),
                Err(error) => {
                    self.reset();
                    return Err(error.into());
                }
            }
        }
        self.updates = Some(rx);
        self.revision += 1;
        Ok(())
    }

    fn apply(&mut self, update: Update) {
        self.revision += 1;
        match update {
            Update::Web(Ok(name)) => self
                .statuses
                .retain(|s| !s.info.export_required || s.info.name == name),
            Update::Web(Err(error)) => {
                for status in self.statuses.iter_mut().filter(|s| s.info.export_required) {
                    status.problem = Some(format!("{error:#}"));
                    status.scanning = false;
                }
            }
            Update::Batch(name, batch) => {
                let status = self
                    .statuses
                    .iter_mut()
                    .find(|s| s.info.name == name)
                    .unwrap();
                status.sessions += batch.len();
                self.rows.extend(batch.into_iter().map(|session| {
                    let title = session
                        .title
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("Untitled session")
                        .to_lowercase();
                    let search = format!(
                        "{title} {} {} {name} {}",
                        session.id,
                        session.cwd.as_deref().unwrap_or_default(),
                        status.info.label
                    )
                    .to_lowercase();
                    Row {
                        session,
                        title,
                        search,
                    }
                }));
            }
            Update::Done(name, result) => {
                let status = self
                    .statuses
                    .iter_mut()
                    .find(|s| s.info.name == name)
                    .unwrap();
                status.scanning = false;
                status.problem = result.err().map(|e| format!("{e:#}"));
            }
        }
    }

    fn poll(&mut self, homes: &Homes) -> Result<()> {
        self.workers.retain(|worker| !worker.is_finished());
        if self.updates.is_none() {
            // Keep the pending sources visible even if the last generation
            // is still exiting. An empty list would imply no export was set.
            if self.statuses.is_empty() {
                self.pending(homes);
            }
            // Coalesce repeated resets while a cancelled generation winds down.
            if self.workers.is_empty() {
                self.start(homes)?;
            }
            return Ok(());
        }
        // Bound request latency even when producers continuously emit rows.
        for _ in 0..64 {
            match self.updates.as_ref().unwrap().try_recv() {
                Ok(update) => self.apply(update),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    for status in self.statuses.iter_mut().filter(|s| s.scanning) {
                        status.scanning = false;
                        status.problem = Some("Session scan stopped unexpectedly".into());
                        self.revision += 1;
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    pub(super) fn reference(&self, provider: &str, id: &str) -> Option<SessionRef> {
        let mut matches = self
            .rows
            .iter()
            .map(|r| &r.session)
            .filter(|r| r.provider == provider && r.id == id);
        let first = matches.next()?;
        matches.next().is_none().then(|| first.clone())
    }

    fn filter(&mut self, query: Query) {
        if self.view.filter != query {
            self.view = View {
                filter: query,
                ..Default::default()
            };
        }
        let view = &mut self.view;
        if view.indexed == self.rows.len() {
            return;
        }
        let terms: Vec<_> = view
            .filter
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let before = view.indices.len();
        for i in view.indexed..self.rows.len() {
            let row = &self.rows[i];
            if !view.filter.source.is_empty() && row.session.provider != view.filter.source {
                continue;
            }
            let folder = row.session.cwd.as_deref().unwrap_or_default();
            if !view.folders.contains(folder) {
                view.folders.insert(folder.into());
            }
            if view
                .filter
                .folder
                .as_ref()
                .is_some_and(|path| path != folder)
            {
                continue;
            }
            if terms.iter().all(|term| row.search.contains(term)) {
                view.indices.push(i);
            }
        }
        view.indexed = self.rows.len();
        if before == view.indices.len() {
            return;
        }
        view.indices.sort_by(|&i, &j| {
            let (a, b) = (&self.rows[i], &self.rows[j]);
            let (x, y) = (&a.session, &b.session);
            let (xt, yt) = (x.updated_ms.or(x.created_ms), y.updated_ms.or(y.created_ms));
            match view.filter.sort {
                Sort::Newest => yt.cmp(&xt),
                Sort::Oldest => xt.cmp(&yt),
                Sort::Title => a.title.cmp(&b.title),
            }
            .then_with(|| x.provider.cmp(&y.provider))
            .then_with(|| x.id.cmp(&y.id))
            .then_with(|| x.locator.cmp(&y.locator))
        });
    }

    pub(super) fn page(&mut self, homes: &Homes, mut query: Query) -> Result<Value> {
        ensure!(
            query.source.is_empty() || CATALOG.iter().any(|p| p.name == query.source),
            "unknown source"
        );
        if std::mem::take(&mut query.refresh) {
            self.reset();
        }
        self.poll(homes)?;
        let requested = std::mem::take(&mut query.page);
        self.filter(query);
        let total = self.view.indices.len();
        let page = requested.min(total.saturating_sub(1) / PAGE_SIZE);
        let sessions: Vec<_> = self
            .view
            .indices
            .iter()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(|&i| &self.rows[i].session)
            .collect();
        let completed = self.statuses.iter().filter(|s| !s.scanning).count();
        let provider_count = self.statuses.len();
        Ok(json!({
            "catalog":{"providers":self.statuses,"sessions":sessions},
            "providers":CATALOG,"settings":homes,"version":env!("CARGO_PKG_VERSION"),
            "total":total,"page":page,"page_size":PAGE_SIZE,"folders":self.view.folders,
            "completed":completed,"provider_count":provider_count,"revision":self.revision,
            "scanning": self.updates.is_none() || completed < provider_count
        }))
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: usize) -> SessionRef {
        SessionRef {
            provider: "claude".into(),
            id: format!("id-{id:03}"),
            title: Some(if id == 0 {
                "École".into()
            } else {
                format!("Work {id}")
            }),
            cwd: (id > 0).then(|| "demo".into()),
            created_ms: Some(id as i64),
            updated_ms: None,
            locator: format!("test/{id}"),
            migrated: false,
        }
    }

    // Inject the same updates workers send, without touching installed stores.
    fn fixture() -> (Index, SyncSender<Update>) {
        let mut index = Index::default();
        let (tx, rx) = mpsc::sync_channel(8);
        index.updates = Some(rx);
        index.statuses.push(Status {
            info: *providers::info("claude").unwrap(),
            sessions: 0,
            problem: None,
            scanning: true,
        });
        (index, tx)
    }

    fn page(index: &mut Index, query: Value) -> Value {
        index
            .page(&Homes::default(), serde_json::from_value(query).unwrap())
            .unwrap()
    }

    #[test]
    fn batches_are_searchable_before_a_scan_finishes() {
        let (mut index, tx) = fixture();
        tx.send(Update::Batch("claude", vec![row(0)])).unwrap();
        let partial = page(&mut index, json!({"folder":"","query":"éCOLE  CODE"}));
        assert_eq!(partial["total"], 1);
        assert_eq!(partial["scanning"], true);
        assert_eq!(
            index.reference("claude", "id-000").unwrap().locator,
            "test/0"
        );

        tx.send(Update::Batch("claude", (1..103).rev().map(row).collect()))
            .unwrap();
        tx.send(Update::Done("claude", Ok(()))).unwrap();
        let first = page(&mut index, json!({}));
        assert_eq!(first["total"], 103);
        assert_eq!(first["catalog"]["sessions"].as_array().unwrap().len(), 50);
        assert_eq!(first["catalog"]["sessions"][0]["id"], "id-102");
        assert_eq!(first["scanning"], false);
        assert_eq!(first["folders"], json!(["", "demo"]));
        let last = page(&mut index, json!({"page":999}));
        assert_eq!(last["page"], 2);
        assert_eq!(last["catalog"]["sessions"].as_array().unwrap().len(), 3);
        assert_eq!(last["revision"], first["revision"]);
        let old = page(&mut index, json!({"sort":"Oldest first","folder":"demo"}));
        assert_eq!(old["catalog"]["sessions"][0]["id"], "id-001");
        let alpha = page(
            &mut index,
            json!({"sort":"Title A–Z","source":"claude","query":"WORK demo"}),
        );
        assert_eq!(alpha["catalog"]["sessions"][1]["id"], "id-010");
        assert_eq!(
            page(&mut index, json!({"source":"codex"}))["folders"],
            json!([])
        );
    }

    #[test]
    fn duplicate_or_stale_selection_is_not_resolved() {
        let (mut index, tx) = fixture();
        tx.send(Update::Batch("claude", vec![row(0), row(1), row(1)]))
            .unwrap();
        tx.send(Update::Done(
            "claude",
            Err(anyhow::anyhow!("test parse error")),
        ))
        .unwrap();
        let result = page(&mut index, json!({}));
        assert_eq!(
            result["catalog"]["providers"][0]["problem"],
            "test parse error"
        );
        assert!(index.reference("claude", "id-001").is_none());
        assert!(index.reference("claude", "id-000").is_some());
        let cancelled = index.cancel.clone();
        index.reset();
        assert!(cancelled.load(Relaxed));
        assert!(tx.send(Update::Batch("claude", vec![row(0)])).is_err());
        assert!(index.reference("claude", "id-000").is_none());
    }
}
