use std::collections::HashMap;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use proto::{Desired, NodeStatus, Phase, WorkloadSpec, FOLLOW_POLL_MS, POLL_MS};
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::api::{Applied, Instance, Logs, NodeState, NodeView, Used, Workload, WorkloadView};
use crate::{manifest, schedule};

pub const LOST_MS: u64 = 20_000;
pub const EVICT_MS: u64 = 60_000;
const LONGEST_TICK_MS: u64 = 2_000;
const FOLLOW_MS: u64 = 3_000;
const UPLOAD_MS: u64 = 5 * 60_000;
const LOG_LIMIT: i64 = 1024 * 1024;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS images (digest TEXT PRIMARY KEY, data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS workloads (name TEXT PRIMARY KEY, spec TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS nodes (id TEXT PRIMARY KEY, status TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS instances (
    uid INTEGER PRIMARY KEY AUTOINCREMENT,
    workload TEXT NOT NULL,
    idx INTEGER NOT NULL,
    node TEXT,
    phase TEXT NOT NULL DEFAULT '\"Pending\"',
    reason TEXT NOT NULL DEFAULT '',
    restarts INTEGER NOT NULL DEFAULT 0,
    cpu INTEGER NOT NULL DEFAULT 0,
    boot INTEGER NOT NULL DEFAULT 0,
    log_end INTEGER NOT NULL DEFAULT 0,
    UNIQUE (workload, idx)
);
CREATE TABLE IF NOT EXISTS logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workload TEXT NOT NULL,
    idx INTEGER NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS logs_of ON logs (workload, idx, id);
";

#[derive(Default)]
struct Contact {
    heard: bool,
    silent_ms: u64,
    problem_ms: u64,
}

pub struct Cluster {
    db: Connection,
    now_ms: u64,
    contacts: HashMap<String, Contact>,
    uploaded: HashMap<String, u64>,
    followed_until: HashMap<String, u64>,
}

fn instance(row: &Row) -> rusqlite::Result<Instance> {
    let phase: String = row.get(4)?;
    Ok(Instance {
        uid: row.get::<_, i64>(0)? as u64,
        workload: row.get(1)?,
        index: row.get(2)?,
        node: row.get(3)?,
        phase: serde_json::from_str(&phase).unwrap_or(Phase::Pending),
        reason: row.get(5)?,
        restarts: row.get(6)?,
        cpu: row.get(7)?,
    })
}
const INSTANCE: &str = "SELECT uid, workload, idx, node, phase, reason, restarts, cpu FROM instances";

impl Cluster {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).with_context(|| format!("can't open {}", path.display()))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Cluster { db, now_ms: 0, contacts: HashMap::new(), uploaded: HashMap::new(), followed_until: HashMap::new() })
    }

    fn transaction<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.db.execute_batch("BEGIN")?;
        let result = f(self);
        self.db.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        result
    }

    pub fn put_image(&mut self, data: &[u8]) -> Result<String> {
        let digest = blobstore::to_hex(&blobstore::digest(data));
        self.db.execute("INSERT OR IGNORE INTO images VALUES (?, ?)", params![digest, data])?;
        self.uploaded.insert(digest.clone(), self.now_ms);
        Ok(digest)
    }
    pub fn image(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.db.query_row("SELECT data FROM images WHERE digest = ?", [digest], |r| r.get(0)).optional()?)
    }

    pub fn apply(&mut self, new: Workload) -> Result<Applied> {
        let elf = self.image(&new.image)?.context("upload the image first")?;
        ensure!(elf.len() == new.size as usize, "the image size is wrong");
        manifest::check(&new, &elf)?;
        self.transaction(|c| {
            let old = c.workload(&new.name)?;
            let applied = match &old {
                None => Applied::Created,
                Some(old) if *old == new => Applied::Unchanged,
                Some(old) if (Workload { replicas: new.replicas, ..old.clone() }) == new => Applied::Scaled,
                Some(_) => Applied::Replaced,
            };
            if applied == Applied::Replaced {
                c.db.execute("DELETE FROM instances WHERE workload = ?", [&new.name])?;
            }
            c.db.execute("INSERT OR REPLACE INTO workloads VALUES (?, ?)", params![new.name, serde_json::to_string(&new)?])?;
            c.db.execute("DELETE FROM instances WHERE workload = ? AND idx >= ?", params![new.name, new.replicas])?;
            for index in 0..new.replicas {
                c.db.execute("INSERT OR IGNORE INTO instances (workload, idx) VALUES (?, ?)", params![new.name, index])?;
            }
            c.drop_unused_images()?;
            c.schedule()?;
            Ok(applied)
        })
    }

    pub fn delete(&mut self, name: &str) -> Result<bool> {
        self.transaction(|c| {
            let found = c.db.execute("DELETE FROM workloads WHERE name = ?", [name])? > 0;
            c.db.execute("DELETE FROM instances WHERE workload = ?", [name])?;
            c.db.execute("DELETE FROM logs WHERE workload = ?", [name])?;
            c.drop_unused_images()?;
            c.schedule()?;
            Ok(found)
        })
    }

    fn drop_unused_images(&self) -> Result<()> {
        let unused = "SELECT digest FROM images WHERE digest NOT IN (SELECT json_extract(spec, '$.image') FROM workloads)";
        let unused: Vec<String> = self.db.prepare(unused)?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        for digest in unused.iter().filter(|d| !self.uploaded.contains_key(*d)) {
            self.db.execute("DELETE FROM images WHERE digest = ?", [digest])?;
        }
        Ok(())
    }

    fn workload(&self, name: &str) -> Result<Option<Workload>> {
        let spec: Option<String> = self.db.query_row("SELECT spec FROM workloads WHERE name = ?", [name], |r| r.get(0)).optional()?;
        Ok(spec.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    fn all_workloads(&self) -> Result<Vec<Workload>> {
        let mut query = self.db.prepare("SELECT spec FROM workloads ORDER BY name")?;
        let specs: Vec<String> = query.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        specs.iter().map(|s| Ok(serde_json::from_str(s)?)).collect()
    }

    fn instances(&self) -> Result<Vec<Instance>> {
        let mut query = self.db.prepare(&format!("{INSTANCE} ORDER BY uid"))?;
        let found = query.query_map([], instance)?.collect::<Result<_, _>>()?;
        Ok(found)
    }

    pub fn workloads(&self) -> Result<Vec<WorkloadView>> {
        let mut instances = self.instances()?;
        instances.sort_by_key(|i| i.index);
        let view = |workload: Workload| WorkloadView {
            instances: instances.iter().filter(|i| i.workload == workload.name).cloned().collect(),
            workload,
        };
        Ok(self.all_workloads()?.into_iter().map(view).collect())
    }

    pub fn nodes(&self) -> Result<Vec<NodeView>> {
        let mut query = self.db.prepare("SELECT status FROM nodes ORDER BY id")?;
        let statuses: Vec<String> = query.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let workloads: HashMap<String, Workload> = self.all_workloads()?.into_iter().map(|w| (w.name.clone(), w)).collect();
        let instances = self.instances()?;
        let mut nodes = Vec::new();
        for status in statuses {
            let status: NodeStatus = serde_json::from_str(&status)?;
            let name = status.node.clone();
            let contact = self.contacts.get(&name);
            let silent_ms = contact.map_or(0, |c| c.silent_ms);
            let heard = contact.is_some_and(|c| c.heard);
            let state = match () {
                _ if silent_ms >= LOST_MS => NodeState::Lost,
                _ if !heard => NodeState::Unknown,
                _ if status.problem.is_some() => NodeState::Problem,
                _ => NodeState::Ready,
            };
            let mut node = NodeView { status, state, silent_ms: heard.then_some(silent_ms), used: Used::default() };
            for i in instances.iter().filter(|i| i.node.as_ref() == Some(&name) && !i.phase.finished()) {
                if let Some(w) = workloads.get(&i.workload) {
                    schedule::reserve(&mut node, w);
                }
            }
            nodes.push(node);
        }
        Ok(nodes)
    }

    pub fn forget_node(&mut self, id: &str) -> Result<bool> {
        self.transaction(|c| {
            c.evict(id)?;
            c.contacts.remove(id);
            let found = c.db.execute("DELETE FROM nodes WHERE id = ?", [id])? > 0;
            c.schedule()?;
            Ok(found)
        })
    }

    fn evict(&self, node: &str) -> Result<()> {
        let moving: Vec<Instance> =
            self.instances()?.into_iter().filter(|i| i.node.as_deref() == Some(node) && !i.phase.finished()).collect();
        moving.iter().try_for_each(|i| self.restart(i, None))
    }

    fn restart(&self, i: &Instance, node: Option<&str>) -> Result<()> {
        self.db.execute("DELETE FROM instances WHERE uid = ?", [i.uid as i64])?;
        self.db.execute("INSERT INTO instances (workload, idx, node) VALUES (?, ?, ?)", params![i.workload, i.index, node])?;
        Ok(())
    }

    fn move_stranded(&self, failing: &[String]) -> Result<()> {
        let mut nodes = self.nodes()?;
        for i in self.instances()?.into_iter().filter(|i| !i.phase.finished()) {
            let Some(at) = nodes.iter().position(|n| i.node.as_ref() == Some(&n.status.node)) else { continue };
            let Some(w) = self.workload(&i.workload)? else { continue };
            let current = &nodes[at];
            let failing = failing.contains(&current.status.node);
            if !failing && !(i.phase == Phase::Backoff && schedule::never_fits(&w, current)) {
                continue;
            }
            let others: Vec<NodeView> = nodes.iter().filter(|n| n.status.node != current.status.node).cloned().collect();
            if let Ok(to) = schedule::place(&w, &others) {
                self.restart(&i, Some(&others[to].status.node))?;
                nodes = self.nodes()?;
            } else if current.state == NodeState::Lost {
                let reason = format!("{} is not responding, and no other node can take this", current.status.node);
                self.db.execute("UPDATE instances SET reason = ? WHERE uid = ?", params![reason, i.uid as i64])?;
            }
        }
        Ok(())
    }

    fn schedule(&self) -> Result<()> {
        let mut nodes = self.nodes()?;
        for i in self.instances()?.into_iter().filter(|i| i.node.is_none()) {
            let Some(w) = self.workload(&i.workload)? else { continue };
            match schedule::place(&w, &nodes) {
                Ok(at) => {
                    schedule::reserve(&mut nodes[at], &w);
                    let update = "UPDATE instances SET node = ?, reason = '' WHERE uid = ?";
                    self.db.execute(update, params![nodes[at].status.node, i.uid as i64])?;
                }
                Err(why) if why != i.reason => {
                    self.db.execute("UPDATE instances SET reason = ? WHERE uid = ?", params![why, i.uid as i64])?;
                }
                Err(_) => {}
            }
        }
        Ok(())
    }

    pub fn tick(&mut self, elapsed_ms: u64) -> Result<()> {
        let elapsed = elapsed_ms.min(LONGEST_TICK_MS);
        self.now_ms += elapsed;
        let mut failing = Vec::new();
        for node in self.nodes()? {
            let contact = self.contacts.entry(node.status.node.clone()).or_default();
            contact.silent_ms += elapsed;
            contact.problem_ms = match node.state {
                NodeState::Problem => (contact.problem_ms + elapsed).min(EVICT_MS),
                _ => contact.problem_ms.saturating_sub(elapsed),
            };
            if contact.silent_ms >= LOST_MS + EVICT_MS || contact.problem_ms >= EVICT_MS {
                failing.push(node.status.node);
            }
        }
        let uploads = self.uploaded.len();
        self.uploaded.retain(|_, at| *at + UPLOAD_MS > self.now_ms);
        let expired = self.uploaded.len() < uploads;
        self.transaction(|c| {
            if expired {
                c.drop_unused_images()?;
            }
            c.move_stranded(&failing)?;
            c.schedule()
        })
    }

    pub fn poll(&mut self, mut status: NodeStatus) -> Result<Desired> {
        let id = status.node.clone();
        let boot = status.boot;
        let reports = core::mem::take(&mut status.workloads);
        let contact = self.contacts.entry(id.clone()).or_default();
        (contact.heard, contact.silent_ms) = (true, 0);
        self.transaction(|c| {
            c.db.execute("INSERT OR REPLACE INTO nodes VALUES (?, ?)", params![id, serde_json::to_string(&status)?])?;
            for report in &reports {
                let mine = "SELECT workload, idx, boot, log_end FROM instances WHERE uid = ? AND node = ?";
                let read = |r: &Row| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?, r.get::<_, u32>(2)?, r.get::<_, i64>(3)?));
                let Some((workload, index, known_boot, log_end)) = c.db.query_row(mine, params![report.uid as i64, id], read).optional()?
                else {
                    continue;
                };
                let mut log_end = if known_boot == boot { log_end as u64 } else { 0 };
                if let Some(log) = &report.log {
                    let skip = log_end.saturating_sub(log.from) as usize;
                    if let Some(text) = log.text.get(skip..).filter(|t| !t.is_empty()) {
                        c.append_log(&workload, index, text)?;
                        log_end = log.from + log.text.len() as u64;
                    }
                }
                c.db.execute(
                    "UPDATE instances SET phase = ?, reason = ?, restarts = ?, cpu = ?, boot = ?, log_end = ? WHERE uid = ?",
                    params![
                        serde_json::to_string(&report.phase)?,
                        report.reason,
                        report.restarts,
                        report.cpu,
                        boot,
                        log_end as i64,
                        report.uid as i64
                    ],
                )?;
            }
            for i in c.instances()?.into_iter().filter(|i| i.node.as_ref() == Some(&id) && !i.phase.finished()) {
                let Some(w) = c.workload(&i.workload)? else { continue };
                if schedule::incompatible(&w, &status).is_some() || (i.phase == Phase::Backoff && schedule::short_sram(&w, &status)) {
                    c.restart(&i, None)?;
                }
            }
            c.schedule()?;
            c.desired(&id)
        })
    }

    fn desired(&self, node: &str) -> Result<Desired> {
        let mut workloads = Vec::new();
        for i in self.instances()?.into_iter().filter(|i| i.node.as_deref() == Some(node) && !i.phase.finished()) {
            let Some(w) = self.workload(&i.workload)? else { continue };
            workloads.push(WorkloadSpec {
                uid: i.uid,
                name: i.name(),
                image: w.image,
                size: w.size,
                packed: w.packed,
                mode: w.mode,
                restart: w.restart,
                cpu_request: w.cpu_request,
                cpu_limit: w.cpu_limit,
                memory: w.memory,
                sram: w.sram,
                gpio: w.gpio,
                arg: w.arg,
            });
        }
        let followed = self.followed_until.get(node).is_some_and(|until| *until > self.now_ms);
        Ok(Desired { poll_ms: if followed { FOLLOW_POLL_MS } else { POLL_MS }, workloads })
    }

    fn append_log(&self, workload: &str, index: u32, text: &str) -> Result<()> {
        self.db.execute("INSERT INTO logs (workload, idx, text) VALUES (?, ?, ?)", params![workload, index, text])?;
        self.db.execute(
            "DELETE FROM logs WHERE workload = ?1 AND idx = ?2 AND id <= (
                SELECT id FROM (
                    SELECT id, SUM(LENGTH(CAST(text AS BLOB))) OVER (ORDER BY id DESC) AS total
                    FROM logs WHERE workload = ?1 AND idx = ?2
                ) WHERE total > ?3 ORDER BY id DESC LIMIT 1)",
            params![workload, index, LOG_LIMIT],
        )?;
        Ok(())
    }

    pub fn logs(&mut self, workload: &str, index: u32, after: i64, follow: bool) -> Result<Option<Logs>> {
        let find = format!("{INSTANCE} WHERE workload = ? AND idx = ?");
        let Some(i) = self.db.query_row(&find, params![workload, index], instance).optional()? else { return Ok(None) };
        if let Some(node) = i.node.filter(|_| follow) {
            self.followed_until.insert(node, self.now_ms + FOLLOW_MS);
        }
        let mut query = self.db.prepare("SELECT id, text FROM logs WHERE workload = ? AND idx = ? AND id > ? ORDER BY id")?;
        let rows = query.query_map(params![workload, index, after], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut logs = Logs { next: after, text: String::new() };
        for row in rows {
            let (id, text) = row?;
            logs.next = id;
            logs.text += &text;
        }
        Ok(Some(logs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::tests::elf;
    use crate::schedule::tests::{status, workload};
    use proto::{LogChunk, Stored, WorkloadStatus};

    fn cluster() -> Cluster {
        Cluster::open(Path::new(":memory:")).unwrap()
    }
    fn apply(c: &mut Cluster, name: &str, change: impl FnOnce(&mut Workload)) -> Applied {
        let elf = elf(name.len() as u8);
        let mut w = workload(name);
        w.image = c.put_image(&elf).unwrap();
        w.size = elf.len() as u32;
        change(&mut w);
        c.apply(w).unwrap()
    }
    fn report(uid: u64, phase: Phase, log: Option<(u64, &str)>) -> WorkloadStatus {
        let log = log.map(|(from, text)| LogChunk { from, text: text.into() });
        WorkloadStatus { uid, phase, reason: String::new(), restarts: 0, cpu: 0, log }
    }
    fn poll(c: &mut Cluster, node: &str, workloads: Vec<WorkloadStatus>) -> Vec<WorkloadSpec> {
        c.poll(NodeStatus { workloads, ..status(node) }).unwrap().workloads
    }
    fn wait(c: &mut Cluster, seconds: u64) {
        (0..seconds).for_each(|_| c.tick(1000).unwrap());
    }
    fn only(c: &Cluster) -> Instance {
        let all = c.instances().unwrap();
        assert_eq!(all.len(), 1);
        all[0].clone()
    }

    #[test]
    fn deploys_scales_replaces_and_deletes() {
        let mut c = cluster();
        assert_eq!(apply(&mut c, "web", |_| {}), Applied::Created);
        assert_eq!(only(&c).reason, "no nodes have joined");
        let first = poll(&mut c, "a", vec![]);
        assert_eq!((first.len(), first[0].name.as_str()), (1, "web-0"));
        assert_eq!(apply(&mut c, "web", |_| {}), Applied::Unchanged);
        assert_eq!(poll(&mut c, "a", vec![]), first);
        assert_eq!(apply(&mut c, "web", |w| w.replicas = 3), Applied::Scaled);
        let scaled = poll(&mut c, "a", vec![]);
        assert_eq!((scaled.len(), &scaled[0]), (3, &first[0]));
        assert_eq!(apply(&mut c, "web", |w| w.arg = 5), Applied::Replaced);
        let replaced = poll(&mut c, "a", vec![]);
        assert_eq!((replaced.len(), replaced[0].arg), (1, 5));
        assert!(replaced[0].uid > scaled[2].uid);
        assert!(c.delete("web").unwrap());
        assert!(!c.delete("web").unwrap());
        assert_eq!(poll(&mut c, "a", vec![]), vec![]);
        assert!(c.image(&first[0].image).unwrap().is_some());
        wait(&mut c, UPLOAD_MS / 1000 + 1);
        assert_eq!(c.image(&first[0].image).unwrap(), None);
    }

    #[test]
    fn keeps_an_upload_until_its_workload_arrives() {
        let mut c = cluster();
        let elf = elf(9);
        let late = Workload { image: c.put_image(&elf).unwrap(), size: elf.len() as u32, ..workload("late") };
        apply(&mut c, "web", |_| {});
        c.delete("web").unwrap();
        assert_eq!(c.apply(late).unwrap(), Applied::Created);
        wait(&mut c, UPLOAD_MS / 1000 + 1);
        assert_eq!(c.workloads().unwrap().len(), 1);
        assert!(c.image(&c.workloads().unwrap()[0].workload.image).unwrap().is_some());
    }

    #[test]
    fn an_outage_restarts_nothing_when_no_other_node_exists() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "job", |w| w.restart = proto::Restart::OnFailure);
        let uid = poll(&mut c, "a", vec![])[0].uid;
        poll(&mut c, "a", vec![report(uid, Phase::Running, None)]);
        wait(&mut c, 300);
        assert_eq!((only(&c).uid, only(&c).reason.contains("not responding")), (uid, true));
        assert_eq!(poll(&mut c, "a", vec![report(uid, Phase::Succeeded, None)]), vec![]);
        assert_eq!((only(&c).phase, only(&c).reason.as_str()), (Phase::Succeeded, ""));
    }

    #[test]
    fn moves_workloads_off_a_node_with_a_problem() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "web", |_| {});
        let failing = NodeStatus { problem: Some("safe mode".into()), ..status("a") };
        for second in 0..65 {
            c.poll(failing.clone()).unwrap();
            poll(&mut c, "b", vec![]);
            wait(&mut c, 1);
            assert_eq!(only(&c).node.as_deref(), Some(if second < 59 { "a" } else { "b" }), "at {second}");
        }
    }

    #[test]
    fn moves_a_workload_whose_image_never_fits() {
        let mut c = cluster();
        let full = NodeStatus { stored: Some(Stored { images: vec![], largest_gap: 0 }), ..status("a") };
        poll(&mut c, "a", vec![]);
        apply(&mut c, "web", |_| {});
        let uid = only(&c).uid;
        c.poll(NodeStatus { workloads: vec![report(uid, Phase::Backoff, None)], ..full }).unwrap();
        wait(&mut c, 1);
        assert_eq!(only(&c).uid, uid);
        poll(&mut c, "b", vec![]);
        wait(&mut c, 1);
        assert_eq!(only(&c).node.as_deref(), Some("b"));
    }

    #[test]
    fn waits_to_hear_from_a_node_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k32s.db");
        poll(&mut Cluster::open(&path).unwrap(), "a", vec![]);
        let mut c = Cluster::open(&path).unwrap();
        apply(&mut c, "web", |_| {});
        assert_eq!((only(&c).node, only(&c).reason.as_str()), (None, "a: silent since the server started"));
        assert_eq!(c.nodes().unwrap()[0].silent_ms, None);
        assert_eq!(poll(&mut c, "a", vec![]).len(), 1);
    }

    #[test]
    fn moves_workloads_off_a_lost_node() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "web", |_| {});
        let old = only(&c);
        assert_eq!(old.node.as_deref(), Some("a"));
        for second in 0..85 {
            poll(&mut c, "b", vec![]);
            wait(&mut c, 1);
            let state = c.nodes().unwrap()[0].state;
            assert_eq!(state == NodeState::Lost, second >= 19, "at {second}");
            assert_eq!(only(&c).node.as_deref(), Some(if second < 79 { "a" } else { "b" }), "at {second}");
        }
        assert_ne!(only(&c).uid, old.uid);
        assert_eq!(poll(&mut c, "a", vec![report(old.uid, Phase::Running, None)]), vec![]);
        assert_eq!(only(&c).node.as_deref(), Some("b"));
    }

    #[test]
    fn a_sleeping_laptop_loses_no_nodes() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        c.tick(8 * 3600 * 1000).unwrap();
        assert_eq!(c.nodes().unwrap()[0].state, NodeState::Ready);
    }

    #[test]
    fn a_finished_job_is_not_run_again() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "job", |w| w.restart = proto::Restart::OnFailure);
        let uid = poll(&mut c, "a", vec![])[0].uid;
        assert_eq!(poll(&mut c, "a", vec![report(uid, Phase::Succeeded, Some((0, "done\n")))]), vec![]);
        wait(&mut c, 100);
        assert_eq!((only(&c).uid, only(&c).phase), (uid, Phase::Succeeded));
        assert_eq!(c.logs("job", 0, 0, false).unwrap().unwrap().text, "done\n");
        assert_eq!(c.nodes().unwrap()[0].used, Used::default());
    }

    #[test]
    fn keeps_each_log_line_once() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "web", |_| {});
        let uid = only(&c).uid;
        let mut send = |boot, from, text| {
            let workloads = vec![report(uid, Phase::Running, Some((from, text)))];
            c.poll(NodeStatus { boot, workloads, ..status("a") }).unwrap()
        };
        send(1, 0, "one\n");
        send(1, 0, "one\ntwo\n");
        send(1, 0, "one\ntwo\n");
        send(1, 8, "three\n");
        send(2, 0, "rebooted\n");
        let all = c.logs("web", 0, 0, true).unwrap().unwrap();
        assert_eq!(all.text, "one\ntwo\nthree\nrebooted\n");
        assert_eq!(c.logs("web", 0, all.next, false).unwrap().unwrap().text, "");
        assert!(c.logs("web", 1, 0, false).unwrap().is_none());
        assert_eq!(c.poll(status("a")).unwrap().poll_ms, FOLLOW_POLL_MS);
        wait(&mut c, 4);
        assert_eq!(c.poll(status("a")).unwrap().poll_ms, POLL_MS);
    }

    #[test]
    fn keeps_the_last_megabyte_of_logs() {
        let mut c = cluster();
        apply(&mut c, "web", |_| {});
        for i in 0..300 {
            c.append_log("web", 0, &format!("{i:04}{}", "x".repeat(4092))).unwrap();
        }
        let logs = c.logs("web", 0, 0, false).unwrap().unwrap().text;
        assert_eq!(logs.len(), 1024 * 1024);
        assert!(logs.starts_with("0044"));
    }

    #[test]
    fn gives_each_pin_one_owner() {
        let mut c = cluster();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "one", |w| w.gpio = vec![25]);
        apply(&mut c, "second", |w| w.gpio = vec![25]);
        let waiting = c.workloads().unwrap().remove(1).instances.remove(0);
        assert_eq!((waiting.node, waiting.reason.as_str()), (None, "a: GPIO 25 is taken"));
        c.delete("one").unwrap();
        assert_eq!(only(&c).node.as_deref(), Some("a"));
    }

    #[test]
    fn survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k32s.db");
        let mut c = Cluster::open(&path).unwrap();
        poll(&mut c, "a", vec![]);
        apply(&mut c, "web", |_| {});
        let before = poll(&mut c, "a", vec![]);
        drop(c);
        let mut c = Cluster::open(&path).unwrap();
        wait(&mut c, 10);
        assert_eq!(poll(&mut c, "a", vec![]), before);
    }

    fn trusted_board(name: &str) -> NodeStatus {
        NodeStatus { agent: Some(proto::AgentId([1; 8])), allow_trusted: true, ..status(name) }
    }

    fn apply_trusted(c: &mut Cluster) {
        let elf = crate::manifest::tests::trusted_elf([1; 8]);
        let image = c.put_image(&elf).unwrap();
        c.apply(Workload {
            mode: proto::Mode::Trusted,
            sram: 32768,
            agent: Some(proto::AgentId([1; 8])),
            image,
            size: elf.len() as u32,
            ..workload("app")
        })
        .unwrap();
    }

    #[test]
    fn revalidates_assignments_after_reflash_or_opt_out() {
        for opt_out in [true, false] {
            let mut c = cluster();
            apply_trusted(&mut c);
            let mut a = trusted_board("a");
            let first = c.poll(a.clone()).unwrap().workloads[0].uid;
            a.boot += 1;
            if opt_out {
                a.allow_trusted = false
            } else {
                a.agent = Some(proto::AgentId([2; 8]))
            }
            assert!(c.poll(a).unwrap().workloads.is_empty());
            assert_eq!(only(&c).phase, Phase::Pending);
            let replacement = c.poll(trusted_board("b")).unwrap();
            assert_ne!(replacement.workloads[0].uid, first);
        }
    }

    #[test]
    fn checks_contiguous_sram_on_placement_and_backoff() {
        let mut c = cluster();
        apply_trusted(&mut c);
        let mut a = trusted_board("a");
        a.capacity.sram = Some(31000);
        assert!(c.poll(a.clone()).unwrap().workloads.is_empty());
        assert!(only(&c).reason.contains("sram"));
        a.capacity.sram = Some(32768);
        let uid = c.poll(a.clone()).unwrap().workloads[0].uid;
        a.capacity.sram = Some(1000);
        a.workloads = vec![report(uid, Phase::Running, None)];
        assert_eq!(c.poll(a.clone()).unwrap().workloads[0].uid, uid);
        let b = trusted_board("b");
        c.poll(b.clone()).unwrap();
        a.workloads = vec![report(uid, Phase::Backoff, None)];
        assert!(c.poll(a).unwrap().workloads.is_empty());
        assert_eq!(c.poll(b).unwrap().workloads.len(), 1);
    }
}
