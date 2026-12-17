//! Scan immutable references without taking the repository mutex. Repair only
//! adds verified copies, so an in-flight transfer can safely outlive an election.
use super::*;
use std::time::Instant;

#[derive(Default)]
pub struct Health {
    interval: u64,
    running: bool,
    failed: bool,
    last: u64,
    report: Report,
}

#[derive(Default)]
struct Report {
    checked: u64,
    repaired: u64,
    placed: u64,
    nodes: usize,
    degraded: u64,
    unavailable: u64,
}

impl Health {
    pub fn fields(&self) -> String {
        let r = &self.report;
        format!(
            " storage_interval={} storage_running={} storage_failed={} storage_last={} storage_checked={} storage_repaired={} storage_degraded={} storage_unavailable={} storage_placed={} storage_scanned_nodes={}",
            self.interval,
            u8::from(self.running),
            u8::from(self.failed),
            self.last,
            r.checked,
            r.repaired,
            r.degraded,
            r.unavailable,
            r.placed,
            r.nodes
        )
    }
}

impl Pool {
    fn scan(&self, root: &Path, active: impl Fn() -> bool) -> Result<Option<Report>> {
        let clients = self
            .active()
            .chain(self.fallback())
            .map(|node| Ok((node.addr.as_str(), node.transfer_client(true)?)))
            .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
        let mut report = Report {
            nodes: self.len(),
            ..Default::default()
        };
        // Page through the committed inventory. Do not hold a SQLite read
        // transaction over network I/O or pin the consensus WAL during repair.
        let db = rusqlite::Connection::open_with_flags(
            root.join("raft.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let limit: i64 = db.query_row(
            "SELECT coalesce(max(rowid),0) FROM pool_inventory",
            [],
            |r| r.get(0),
        )?;
        let mut page=db.prepare("SELECT rowid,name FROM pool_inventory WHERE rowid>?1 AND rowid<=?2 ORDER BY rowid LIMIT 256")?;
        let mut after = 0i64;
        loop {
            let names = page
                .query_map([after, limit], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let Some(last) = names.last() else {
                break;
            };
            after = last.0;
            for (_, name) in names {
                ensure!(
                    root.join("xorbs").join(format!("{name}.ref")).is_file(),
                    "missing committed reference {name}"
                );
                if !active() {
                    return Ok(None);
                }
                let (id, _) = name.split_once('.').context("invalid pack reference")?;
                vcs_store::hash(id)?;
                let order = self.order(id);
                let mut sources = Vec::new();
                let mut targets = Vec::new();
                for (rank, n) in order.iter().copied().enumerate() {
                    match n.probe(&clients[n.addr.as_str()], id) {
                        Some(StatusCode::OK) => sources.push(n),
                        Some(StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY) => {
                            targets.push((rank, n))
                        }
                        _ => {}
                    }
                    if sources.len() == self.copies {
                        break;
                    }
                }
                report.checked += 1;
                let short = self.copies - sources.len();
                // If already safe, copy only to missing preferred destinations.
                // Unreachable servers are retried on the next scan.
                if short == 0 && !targets.iter().any(|(rank, _)| *rank < self.copies) {
                    continue;
                }
                if !active() {
                    return Ok(None);
                }
                let Some(bytes) = sources
                    .iter()
                    .copied()
                    .chain(self.fallback())
                    .find_map(|n| n.get(&clients[n.addr.as_str()], id).ok())
                else {
                    report.degraded += 1;
                    report.unavailable += 1;
                    eprintln!("no verified repair source for {id}");
                    continue;
                };
                let bytes = Bytes::from(bytes);
                let mut added = 0;
                for (rank, target) in targets {
                    if added >= short && rank >= self.copies {
                        break;
                    }
                    if !active() {
                        return Ok(None);
                    }
                    if target
                        .put(&clients[target.addr.as_str()], id, bytes.clone())
                        .is_ok()
                        && (self.draining.is_none()
                            || target.probe(&clients[target.addr.as_str()], id)
                                == Some(StatusCode::OK))
                    {
                        added += 1;
                    }
                }
                if added < short {
                    report.degraded += 1;
                    eprintln!("still missing {} replicas for {id}", short - added);
                } else {
                    if short > 0 {
                        report.repaired += 1;
                    }
                    report.placed += (added - short) as u64;
                }
            }
        }
        Ok(Some(report))
    }
}

pub fn start(group: Arc<cluster::Cluster>, root: &Path) -> Result<()> {
    let interval = match std::env::var("STACK_STORAGE_SCAN_SECONDS") {
        Ok(v) => v
            .parse::<u64>()
            .context("invalid STACK_STORAGE_SCAN_SECONDS")?,
        Err(std::env::VarError::NotPresent) => 300,
        Err(e) => return Err(e.into()),
    };
    group.health.lock().unwrap().interval = interval;
    let mut pool = group.pool().context("missing storage pool")?;
    let path = root.to_owned();
    let rt = tokio::runtime::Handle::current();
    thread::Builder::new()
        .name("storage-heal".into())
        .spawn(move || {
            let mut last = None;
            loop {
                thread::sleep(Duration::from_secs(1));
                if !group.is_leader() {
                    last = None;
                    *group.health.lock().unwrap() = Health {
                        interval,
                        ..Default::default()
                    };
                    continue;
                }
                let Some(current) = group.pool() else {
                    continue;
                };
                if !Arc::ptr_eq(&pool, &current) {
                    pool = current;
                    last = None;
                }
                // An explicit drain still runs when periodic repair is disabled.
                if interval == 0 && pool.draining.is_none() {
                    continue;
                }
                let delay = if pool.draining.is_some() {
                    interval.clamp(2, 30)
                } else {
                    interval
                };
                if last.is_some_and(|t: Instant| t.elapsed().as_secs() < delay)
                    || !rt.block_on(group.barrier())
                {
                    continue;
                }
                group.health.lock().unwrap().running = true;
                let barrier = std::cell::Cell::new(Instant::now());
                let outcome = pool.scan(&path, || {
                    if !group.is_leader() || !group.pool().is_some_and(|p| Arc::ptr_eq(&pool, &p)) {
                        return false;
                    }
                    if barrier.get().elapsed().as_secs() >= 15 {
                        if !rt.block_on(group.barrier()) {
                            return false;
                        }
                        barrier.set(Instant::now());
                    }
                    true
                });
                if let Ok(Some(report)) = &outcome
                    && report.degraded == 0
                    && let Some(next) = pool.finish()
                {
                    rt.block_on(group.change_pool(&pool, &next));
                }
                let mut health = group.health.lock().unwrap();
                health.running = false;
                match outcome {
                    Ok(Some(report)) => {
                        health.last = now();
                        health.failed = false;
                        health.report = report;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        health.failed = true;
                        eprintln!("storage scan failed: {e:#}");
                    }
                }
                last = Some(Instant::now());
            }
        })?;
    Ok(())
}
