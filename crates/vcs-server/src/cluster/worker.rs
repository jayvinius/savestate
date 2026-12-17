use super::*;
use raft::{
    RawNode, StateRole, Storage,
    eraftpb::{Entry, EntryType},
};
use std::{collections::BTreeMap, time::Instant};

type Links = BTreeMap<u64, tokio::sync::mpsc::Sender<Message>>;
type Waiting = BTreeMap<Vec<u8>, Answer>;

fn apply(group: &Cluster, srv: &Shared, log: &log::Log, entry: &Entry) -> Result<bool> {
    ensure!(
        entry.get_entry_type() == EntryType::EntryNormal,
        "unsupported membership change"
    );
    let (idx, seq, hash) = log.cursor()?;
    ensure!(idx + 1 == entry.index, "skipped entry");
    let mut s = srv.lock().unwrap();
    ensure!(
        !s.poisoned && !s.store.root.join("rollback").exists(),
        "repository unavailable"
    );
    if let Some(data) = entry.data.strip_prefix(expand::PREFIX) {
        ensure!(s.store.head.seq == seq && s.store.head.hash.to_string() == hash);
        let cfg = s.store.root.join("storage.cbor");
        let next = storage::Pool::parse(data)?;
        let old = storage::Pool::load(&cfg)?;
        if !next.valid_after(&old) {
            // Competing proposals based on the same old configuration.
            log.applied(entry, seq, hash, None, None)?;
            return Ok(false);
        }
        log.expand(entry.index)?;
        atomic(&cfg, data)?;
        let next = Arc::new(next);
        *group.storage_pool.lock().unwrap() = Some(next.clone());
        s.store.pool = Some(next);
        return Ok(true);
    }
    let mut accepted = false;
    let mut pack = None;
    let mut reference = None;
    if !entry.data.is_empty() {
        let bytes = &entry.data;
        let n = u32::from_le_bytes(bytes.get(..4).context("short entry")?.try_into()?) as usize;
        let meta = bytes.get(4..4 + n).context("short transaction")?;
        let edits: Vec<Edit> = vcs_store::decode(meta)?;
        ensure!((1..=events::LIMIT).contains(&edits.len()));
        if edits.len() > 1 {
            ensure!(
                bytes.len() == 4 + n
                    && edits.iter().all(|e| matches!(e.effect, Effect::Event(..))
                        && e.previous == edits[0].previous)
            );
        }
        let edit = &edits[0];
        // A previous leader may have queued an edit against a superseded head.
        // Reject it deterministically on every replica.
        let current_epoch = edit
            .external
            .as_ref()
            .is_none_or(|pack| group.pool().is_some_and(|p| p.write_epoch() == pack.epoch));
        if current_epoch && edit.previous.0 == seq && edit.previous.1 == hash {
            if s.store.head.seq == seq {
                ensure!(s.store.head.hash.to_string() == hash, "journal mismatch");
                for member in &edits {
                    member.install_content(&s.store, &bytes[4 + n..])?;
                    member.apply(&mut s.state)?;
                }
                s.store.commit_delta(meta)?;
            } else {
                // Crash between witnessed publication and SQLite cursor update.
                ensure!(
                    s.store.head.seq == seq + 1 && s.store.last_delta_matches(meta)?,
                    "invalid interrupted publication"
                );
            }
            if matches!(edit.effect, Effect::Chunks(..)) && bytes.len() > 4 + n {
                let id = Reader::open(&bytes[4 + n..])?.id;
                pack = Some((4 + n, format!("{id}.{:032x}.xorb", 0)));
            }
            reference = edit.external.as_ref().map(|p| p.name.clone());
            accepted = true;
        }
    }
    if !accepted {
        ensure!(
            s.store.head.seq == seq && s.store.head.hash.to_string() == hash,
            "unexpected journal advance"
        );
    }
    log.applied(
        entry,
        s.store.head.seq,
        s.store.head.hash.to_string(),
        pack,
        reference.as_deref(),
    )?;
    Ok(accepted)
}
pub(super) fn run(
    group: Arc<Cluster>,
    log: log::Log,
    srv: Shared,
    links: Links,
    rx: mpsc::Receiver<Input>,
) -> Result<()> {
    let (mut applied, seq, hash) = log.cursor()?;
    {
        let s = srv.lock().unwrap();
        let head = s.store.head;
        ensure!(
            (head.seq == seq && head.hash.to_string() == hash)
                || (head.seq == seq + 1 && applied < log.initial_state()?.hard_state.commit),
            "stale voter state"
        );
    }
    let cfg = raft::Config {
        id: group.config.id,
        heartbeat_tick: 2,
        election_tick: 14,
        pre_vote: true,
        check_quorum: true,
        applied,
        max_size_per_msg: 8 << 20,
        max_inflight_msgs: 4,
        max_committed_size_per_ready: 16 << 20,
        max_uncommitted_size: 256 << 20,
        ..Default::default()
    };
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let mut roster = log.roster()?;
    let mut node = RawNode::new(&cfg, log, &logger)?;
    let mut epoch = (0, 0);
    let mut waiting = Waiting::new();
    let mut reads = BTreeMap::new();
    let tick = Duration::from_millis(100);
    let mut next = Instant::now() + tick;
    loop {
        if Instant::now() >= next {
            node.tick();
            next = Instant::now() + tick;
            waiting.retain(|_, tx| !tx.is_closed());
            reads.retain(|k, _| waiting.contains_key(k));
        }
        while node.has_ready() {
            let mut rd = node.ready();
            ensure!(rd.snapshot().is_empty(), "unexpected snapshot");
            node.store().save(rd.entries(), rd.hs())?;
            let mut messages = rd.take_messages();
            messages.extend(rd.take_persisted_messages());
            for r in rd.take_read_states() {
                reads.insert(r.request_ctx, r.index);
            }
            let mut committed = rd.take_committed_entries();
            let mut light = node.advance_append(rd);
            if let Some(commit) = light.commit_index() {
                let mut hard = node.store().initial_state()?.hard_state;
                hard.commit = commit;
                node.store().save(&[], Some(&hard))?;
            }
            messages.extend(light.take_messages());
            for msg in messages {
                let to = msg.to;
                if links
                    .get(&group.config.slot(to))
                    .context("invalid recipient")?
                    .try_send(msg)
                    .is_err()
                {
                    node.report_unreachable(to);
                }
            }
            committed.extend(light.take_committed_entries());
            for e in committed {
                let accepted = if e.get_entry_type() == EntryType::EntryConfChange {
                    let cc = ConfChange::decode(e.data.as_slice())?;
                    let next = roster.changed(&cc)?;
                    let state = node.apply_conf_change(&cc)?;
                    ensure!(
                        state.voters.len() == next.voters().len()
                            && state.voters.iter().all(|id| next.contains(*id)),
                        "raft membership mismatch"
                    );
                    node.store().membership(e.index, &next)?;
                    roster = next.clone();
                    *group.roster.lock().unwrap() = next;
                    true
                } else {
                    apply(&group, &srv, node.store(), &e)?
                };
                applied = e.index;
                if let Some(tx) = waiting.remove(e.context.as_slice()) {
                    let _ = tx.send(accepted);
                }
            }
            node.advance_apply();
            group.applied.store(applied, Ordering::Release);
            reads.retain(|ctx, idx| {
                if *idx > applied {
                    return true;
                }
                if let Some(tx) = waiting.remove(ctx) {
                    let _ = tx.send(true);
                }
                false
            });
        }
        // Pending ReadIndex requests can be lost with the old leader.
        let current = (node.raft.term, node.raft.leader_id);
        if epoch != current {
            epoch = current;
            waiting.clear();
            reads.clear();
        }
        group.leader.store(node.raft.leader_id, Ordering::Release);
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Input::Peer(m)) => {
                if !roster.retired(m.from) {
                    let _ = node.step(*m);
                }
            }
            Ok(Input::Lost(id)) => node.report_unreachable(id),
            Ok(Input::Read(answer)) => {
                if node.raft.leader_id == 0 {
                    let _ = answer.send(false);
                    continue;
                }
                let key = nonce().to_vec();
                waiting.insert(key.clone(), answer);
                node.read_index(key);
            }
            Ok(Input::Change(cc, answer)) => {
                let key = nonce().to_vec();
                if node.raft.state == StateRole::Leader
                    && cc.node_id != group.config.id
                    && !node.raft.has_pending_conf()
                    && roster.changed(&cc).is_ok()
                    && node.propose_conf_change(key.clone(), cc).is_ok()
                {
                    waiting.insert(key, answer);
                } else {
                    let _ = answer.send(false);
                }
            }
            Ok(Input::Propose(payload, answer)) => {
                let key = nonce().to_vec();
                if node.raft.state == StateRole::Leader
                    && node.propose(key.clone(), payload).is_ok()
                {
                    waiting.insert(key, answer);
                } else {
                    let _ = answer.send(false);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(_) => return Ok(()),
        }
    }
}
