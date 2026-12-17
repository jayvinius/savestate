//! Logical voter generations are distinct from transport addresses.
use super::*;
use raft::eraftpb::ConfChangeType;
pub(super) fn slot(id: u64, width: usize) -> u64 {
    (id - 1) % width as u64 + 1
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub(super) struct Roster {
    ids: Vec<u64>,
    pub(super) vacant: Option<u64>,
}
impl Roster {
    pub fn initial(width: usize) -> Self {
        Self {
            ids: (1..=width as u64).collect(),
            vacant: None,
        }
    }
    pub fn width(&self) -> usize {
        self.ids.len()
    }
    pub fn check(&self) -> Result<()> {
        ensure!(valid_width(self.width()), "invalid cluster width");
        ensure!(
            self.ids
                .iter()
                .enumerate()
                .all(|(i, &id)| id > 0 && slot(id, self.width()) == i as u64 + 1)
        );
        ensure!(self.vacant.is_none_or(|id| self.ids.contains(&id)));
        Ok(())
    }
    pub fn active(&self) -> Vec<u64> {
        self.ids
            .iter()
            .map(|&id| if Some(id) == self.vacant { 0 } else { id })
            .collect()
    }
    pub fn voters(&self) -> Vec<u64> {
        self.active().into_iter().filter(|v| *v > 0).collect()
    }
    pub fn contains(&self, id: u64) -> bool {
        id > 0 && self.vacant != Some(id) && self.ids.contains(&id)
    }
    pub fn joining(&self) -> Option<u64> {
        self.vacant?.checked_add(self.width() as u64)
    }
    pub fn retired(&self, id: u64) -> bool {
        id < self.ids[slot(id, self.width()) as usize - 1] || self.vacant == Some(id)
    }
    pub fn changed(&self, c: &ConfChange) -> Result<Self> {
        let mut next = self.clone();
        ensure!(c.node_id > 0 && c.id > 0);
        if c.change_type == ConfChangeType::RemoveNode as i32 {
            ensure!(
                self.vacant.is_none() && self.contains(c.node_id) && c.id == c.node_id,
                "invalid retirement"
            );
            next.vacant = Some(c.node_id);
        } else {
            ensure!(
                c.change_type == ConfChangeType::AddNode as i32
                    && self.joining() == Some(c.node_id)
                    && self.vacant == Some(c.id),
                "invalid replacement"
            );
            next.ids[slot(c.node_id, self.width()) as usize - 1] = c.node_id;
            next.vacant = None;
        }
        next.check()?;
        Ok(next)
    }
}

impl Cluster {
    pub async fn replace(self: Arc<Self>, server: Shared, body: Bytes, sig: String) -> Response {
        if !self.is_leader() {
            return unavailable();
        }
        // A disconnected CLI must not strand a successful admission between
        // its quorum acknowledgement and publication of the new directory.
        match tokio::spawn(async move { self.rebuild(server, body, sig).await }).await {
            Ok(Ok(data)) => binary(data),
            Ok(Err(e)) => (StatusCode::BAD_REQUEST, format!("{e:#}")).into_response(),
            Err(_) => unavailable(),
        }
    }
    async fn rebuild(&self, server: Shared, body: Bytes, sig: String) -> Result<Vec<u8>> {
        let (q, data) = unframe(&body)?;
        ensure!(
            q.user == "admin" && q.text == "fenced" && data.is_empty(),
            "admin and fencing required"
        );
        let old = q.key.parse::<u64>()?;
        ensure!(
            old > 0 && old != self.config.id,
            "cannot replace current leader"
        );
        let next = old
            .checked_add(self.config.peers.len() as u64)
            .context("invalid voter")?;
        let _replacement = self
            .replacing
            .try_lock()
            .context("another replacement in progress")?;
        let mut cfg = self.config.clone();
        cfg.id = next;
        let address = cfg.peers[slot(old, cfg.peers.len()) as usize - 1].clone();
        {
            let _write = self.writer.lock().await;
            ensure!(self.is_leader() && self.barrier().await, "no quorum");
            server
                .lock()
                .unwrap()
                .authenticate("admin/replace-voter", &q, &body, &sig)?;
            let roster = self.roster.lock().unwrap().clone();
            ensure!(
                roster.contains(old) || roster.vacant == Some(old),
                "obsolete voter ID, inspect cluster status"
            );
            ensure!(
                roster.vacant.is_none() || roster.vacant == Some(old),
                "finish the existing replacement first"
            );
            ensure!(
                self.client
                    .get(format!("https://{address}/cluster/status"))
                    .timeout(Duration::from_secs(2))
                    .send()
                    .await
                    .is_err(),
                "target still reachable, fence it first"
            );
            if roster.contains(old) {
                let remove = ConfChange {
                    id: old,
                    node_id: old,
                    change_type: ConfChangeType::RemoveNode as i32,
                    ..Default::default()
                };
                ensure!(
                    self.ask(|a| Input::Change(remove, a)).await,
                    "retirement unconfirmed, inspect membership"
                );
            }
        }
        ensure!(
            self.is_leader() && self.barrier().await,
            "a majority of the remaining voters is required"
        );
        let roster = self.roster.lock().unwrap().clone();
        ensure!(roster.joining() == Some(next), "replacement changed");
        let source = server.clone();
        let path = tokio::task::spawn_blocking(move || -> Result<_> {
            let (snap, log, root) = {
                let s = source.lock().unwrap();
                ensure!(!s.poisoned && !s.store.root.join("rollback").exists());
                (
                    maintenance::Boundary::capture(&s.store)?,
                    log::Seed::capture(&s.store, roster)?,
                    s.store.root.canonicalize()?,
                )
            };
            let dir = root
                .join("replacements")
                .join(format!("voter-{next}-{}", random()));
            snap.stage(&dir)?;
            log.copy(&dir, &cfg)?;
            // An incomplete seed has no cluster configuration and cannot serve.
            let mut check = Store::open(&dir)?;
            if let Some(id) = &cfg.storage {
                storage::attach(&mut check, id)?;
            }
            log::Log::open(&dir, &cfg)?.verify(&check)?;
            let h: Hub = check.replay(edits::replay)?;
            check.scrub()?;
            for key in h.live() {
                ensure!(check.locate(&key)?.is_some(), "missing {key}");
            }
            check.clean()?;
            drop(check);
            vcs_store::sync(&root)?;
            Ok((dir, cfg))
        })
        .await??;
        let (dir, cfg) = path;
        let _write = self.writer.lock().await;
        ensure!(
            self.is_leader() && self.barrier().await,
            "leadership changed, retry with the retired ID"
        );
        ensure!(
            self.roster.lock().unwrap().joining() == Some(next),
            "replacement changed"
        );
        let add = ConfChange {
            id: old,
            node_id: next,
            change_type: ConfChangeType::AddNode as i32,
            ..Default::default()
        };
        ensure!(
            self.ask(|a| Input::Change(add, a)).await,
            "admission unconfirmed, inspect membership"
        );
        atomic(&dir.join("cluster.cbor"), &encode(&cfg)?)?;
        fs::remove_file(dir.join("STAGING"))?;
        vcs_store::sync(&dir)?;
        let s = server.lock().unwrap();
        s.committed_reply(&encode(&Reply {
            incarnation: hex::encode(s.store.incarnation),
            message: dir.display().to_string(),
            ..Default::default()
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn change(old: u64, new: u64) -> ConfChange {
        ConfChange {
            id: old,
            node_id: new,
            change_type: if old == new {
                ConfChangeType::RemoveNode
            } else {
                ConfChangeType::AddNode
            } as i32,
            ..Default::default()
        }
    }
    #[test]
    fn only_one_vacancy_and_no_reused_ids() -> Result<()> {
        for n in [3u64, 5, 7] {
            let mut r = Roster::initial(n as usize);
            for old in 1..=4 * n {
                ensure!(r.contains(old));
                assert!(r.changed(&change(old, old + n)).is_err());
                let pair = r.changed(&change(old, old))?;
                assert_eq!(pair.voters().len(), n as usize - 1);
                assert!(pair.retired(old));
                assert!(pair.changed(&change(old + 1, old + 1)).is_err());
                assert!(pair.changed(&change(old, old + 2 * n)).is_err());
                let new = old + n;
                r = pair.changed(&change(old, new))?;
                assert_eq!(slot(old, n as usize), slot(new, n as usize));
                assert!(r.retired(old) && r.contains(new));
                assert!(r.changed(&change(old, old)).is_err());
            }
        }
        Ok(())
    }
}
