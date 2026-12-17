mod agents;
mod anchors;
mod cluster;
mod edits;
mod review_stack;
mod storage;
use edits::{Edit, Effect};
mod maintenance;
use maintenance::snapshot;
mod web;
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as Route, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};
use vcs_dag::{Commit, changes, rebase};
use vcs_format::xorb::Reader;
use vcs_proto::*;
use vcs_store::{Store, atomic, encode, nonce, random};
use vcs_worktree::{valid, validate};

struct Server {
    store: Store,
    state: Hub,
    poisoned: bool,
    batch: bool,
    pending: Vec<Edit>,
    landed: std::collections::HashMap<String, std::collections::HashMap<String, usize>>,
    preparing: bool,
    maintenance: maintenance::Maintenance,
    tickets: std::collections::BTreeMap<String, (String, u64)>,
    secret: String,
}
type Shared = Arc<Mutex<Server>>;
fn policy(s: &Store, c: &Commit) -> Result<(BTreeSet<String>, BTreeSet<String>, bool)> {
    let mut locks = BTreeSet::from(["uasset".into(), "umap".into(), "psd".into(), "blend".into()]);
    let mut auto = BTreeSet::new();
    let mut ci = false;
    if let Some(b) = c.tree.lookup(".stackpolicy")? {
        ensure!(b.size() < 65536);
        for line in std::str::from_utf8(&b.load(s)?)?.lines() {
            let Some((rule, ext)) = line.split_once(' ') else {
                bail!("invalid policy")
            };
            ensure!(ext.bytes().all(|x| x.is_ascii_alphanumeric()));
            match rule {
                "lock" => {
                    locks.insert(ext.to_lowercase());
                }
                "require" if ext == "ci" => ci = true,
                "auto" => {
                    auto.insert(ext.to_lowercase());
                }
                _ => bail!("unknown rule"),
            }
        }
    }
    Ok((locks, auto, ci))
}
fn check_change(s: &Store, h: &Hub, q: &Request, base: &Commit, c: &Commit) -> Result<bool> {
    ensure!(
        c.parent == base.id()? && c.conflicts.is_empty(),
        "invalid parent or conflicts"
    );
    ensure!(
        c.change.len() == 32 && c.change.bytes().all(|x| x.is_ascii_hexdigit()),
        "bad change id"
    );

    let (a, b, _) = policy(s, base)?;
    let (d, e, _) = policy(s, c)?;
    let delta = changes(&base.tree, &c.tree);
    // Existing names have already passed alias and file/directory checks.
    // New paths need the full namespace validation, including case folding.
    for path in &delta {
        if base.tree.lookup(path)?.is_none() {
            validate(&c.tree)?;
            break;
        }
    }
    let mut auto = !delta.is_empty();
    for p in delta {
        let key = valid(&p)?;
        let ext = key.rsplit('.').next().unwrap();
        auto &= key != ".stackpolicy" && b.contains(ext) && e.contains(ext);
        if a.contains(ext) || d.contains(ext) || h.locks.contains_key(&key) {
            let (user, g) = h.locks.get(&key).context("lock required")?;
            ensure!(
                user == &q.user
                    && h.lock_devices.get(&key) == Some(&q.device)
                    && q.grants.get(&key) == Some(g),
                "stale lock grant"
            )
        }
    }
    Ok(auto)
}
impl Server {
    fn authenticate(&self, op: &str, q: &Request, b: &[u8], sig: &str) -> Result<()> {
        ensure!(!self.poisoned, "restart required");

        let key = self.state.users.get(&q.user).context("unknown user")?;
        let key = if self.state.agents.contains_key(&q.user) {
            key.strip_prefix("agent:")
                .context("missing agent key tag")?
        } else {
            key
        };
        verify(op, b, sig, key)?;
        ensure!(now().abs_diff(q.time) < 300, "expired request");
        if let Some(grant) = self.state.agents.get(&q.user) {
            agents::authorize(grant, op, q)?;
        }
        if q.user == "ci" {
            ensure!(
                matches!(
                    op,
                    "handshake"
                        | "fetch/meta"
                        | "reconstruct"
                        | "xorbs"
                        | "reviews/interdiff"
                        | "reviews/events"
                        | "history"
                        | "revision"
                        | "labels"
                ),
                "CI identity is read-only except for checks"
            );
        }
        let s = &self.store;
        let h = &self.state;

        let inc = hex::encode(s.incarnation);
        ensure!(
            q.incarnation.is_empty() && op == "handshake" || q.incarnation == inc,
            "server incarnation changed; reconcile first"
        );
        if q.seen > 0 {
            ensure!(
                q.proof == receipt(&self.secret, &inc, q.seen, &q.chain)?,
                "invalid rollback receipt"
            );
            if !(if q.seen == s.head.seq {
                q.chain == s.head.hash.to_string()
            } else {
                h.chain.get(&q.seen) == Some(&q.chain)
            }) {
                atomic(&s.root.join("rollback"), q.proof.as_bytes())?;
                bail!("rollback detected; writes latched")
            }
        }
        ensure!(
            !s.root.join("rollback").exists(),
            "rollback latched; reconcile and reincarnate"
        );
        Ok(())
    }
    fn apply(&mut self, op: &str, b: &[u8], sig: &str) -> Result<Vec<u8>> {
        let (mut q, data) = unframe(b)?;
        self.authenticate(op, &q, b, sig)?;
        let s = &mut self.store;
        let h = &self.state;
        let inc = hex::encode(s.incarnation);
        let mut r = Reply::default();
        // The signature binds method, user, device, nonce and complete request body.
        let request_id = format!("{}:{}", q.user, q.nonce);
        if let Some((prior, result)) = h.receipts.get(&request_id) {
            ensure!(
                prior == sig,
                "idempotency key reused with different content"
            );
            r = result.clone();
            r.incarnation = inc;
            r.seq = s.head.seq;
            r.chain = s.head.hash.to_string();
            r.proof = receipt(&self.secret, &r.incarnation, r.seq, &r.chain)?;
            return encode(&r);
        }
        let (main, history, labels) = if q.stream.is_empty() {
            (&h.main, &h.history, &h.labels)
        } else {
            let stream = h.streams.get(&q.stream).context("unknown stream")?;
            (&stream.head, &stream.history, &stream.labels)
        };
        let mut effect = None;
        let time = now();
        match op {
            "admin/enroll-agent" => effect = Some(agents::enroll(h, &q)?),
            "tasks/snapshot" => {
                ensure!((2..=16).contains(&q.paths.len()), "choose 2..16 tasks");
                let mut ids = BTreeSet::new();
                let head = main.id()?;
                ensure!(
                    q.base == head,
                    "stale integration base, pull in a clean coordinator workspace"
                );
                for key in &q.paths {
                    let t = h.tasks.get(key).context("unknown task")?;
                    ensure!(
                        ids.insert(key)
                            && t.stream == q.stream
                            && !t.closed
                            && time < t.expires
                            && h.users.contains_key(&t.owner)
                            && agents::current(h, &head, t),
                        "duplicate, stale or unsubmitted task"
                    );
                    r.tasks.push(t.clone());
                    let c = h
                        .reviews
                        .get(&t.tip)
                        .and_then(|v| v.last())
                        .context("missing task tip")?;
                    let mut delta = c.clone();
                    delta.tree = Default::default();
                    let mut removed = vec![];
                    for path in changes(&main.tree, &c.tree) {
                        if let Some(b) = c.tree.lookup(&path)? {
                            delta.tree.insert(path, b.clone());
                        } else {
                            removed.push(path);
                        }
                    }
                    r.task_deletes.push(removed);
                    r.stack.push(delta);
                }
            }
            "tasks/get" => {
                let mut task = h
                    .tasks
                    .get(&q.key)
                    .filter(|t| t.stream == q.stream)
                    .context("unknown task")?
                    .clone();
                task.stale = !task.tip.is_empty() && !agents::current(h, &main.id()?, &task);
                r.tasks.push(task);
            }
            "tasks/list" => {
                let head = main.id()?;
                r.tasks = h
                    .tasks
                    .values()
                    .filter(|t| {
                        t.stream == q.stream
                            && !t.closed
                            && t.expires > time
                            && h.users.contains_key(&t.owner)
                    })
                    .map(|t| {
                        let mut row = t.clone();
                        if !t.tip.is_empty() {
                            row.stale = !agents::current(h, &head, t);
                        }
                        row
                    })
                    .collect();
            }
            "tasks/start" | "tasks/update" | "tasks/attach" | "tasks/request" | "tasks/verdict"
            | "tasks/close" => {
                effect = agents::change(s, h, main, op, &q, &mut r)?;
            }
            "locks/list" => {
                r.keys = policy(s, main)?.0.into_iter().collect();
                r.locks = h.locks.clone();
            }
            "streams/list" => {
                r.keys = std::iter::once("main".to_owned())
                    .chain(h.streams.keys().cloned())
                    .collect();
            }
            "streams/create" => {
                ensure!(
                    q.stream.is_empty() && q.base == main.id()?,
                    "create from current main"
                );
                valid(&q.key)?;
                ensure!(
                    q.key != "main" && !h.streams.contains_key(&q.key),
                    "stream exists"
                );
                effect = Some(Effect::Branch(q.key));
            }
            "shelves/list" => {
                r.keys = h.shelves.keys().cloned().collect();
            }
            "shelves/get" => {
                r.shelf = Some(h.shelves.get(&q.key).context("missing shelf")?.clone());
            }
            "shelves/share" => {
                let sess = h.sessions.get(&q.session).context("no upload")?;
                ensure!(
                    sess.owner == q.user
                        && sess.device == q.device
                        && sess.stream == q.stream
                        && sess.expires > now()
                );
                let shelf = q.shelf.context("missing shelf")?;
                validate(&shelf.base)?;
                validate(&shelf.files)?;
                let mut ids = BTreeSet::new();
                shelf.live(&mut ids);
                ensure!(ids.is_subset(&sess.chunks));
                for blob in shelf.base.values().chain(shelf.files.values()) {
                    blob.write_to(s, std::io::sink())?;
                }
                let key = format!("{}/{}", q.user, q.key);
                ensure!(!h.shelves.contains_key(&key), "shared shelf exists");
                effect = Some(Effect::Shelf(q.session, key, shelf));
            }
            "fetch/delta" => {
                let mut current = main.clone();
                if let Some(base) = std::iter::once(main)
                    .chain(history.iter().rev())
                    .find(|c| c.id().ok() == Some(q.base.clone()))
                {
                    r.message = "delta-v1".into();
                    current.tree = Default::default();
                    for k in changes(&base.tree, &main.tree) {
                        if let Some(blob) = main.tree.lookup(&k)? {
                            current.tree.insert(k, blob.clone());
                        } else {
                            r.keys.push(k)
                        }
                    }
                }
                r.main = Some(current);
            }
            "history" => {
                if !q.key.is_empty() {
                    valid(&q.key)?;
                }
                let mut path = q.key;
                for i in (0..=history.len()).rev() {
                    let c = history.get(i).unwrap_or(main);
                    if c.change.is_empty() {
                        continue;
                    }
                    let mut rename = String::new();
                    if !path.is_empty() {
                        let parent = i.checked_sub(1).and_then(|p| history.get(p));
                        let old = match parent {
                            Some(p) => p.tree.lookup(&path)?,
                            None => None,
                        };
                        let file = c.tree.lookup(&path)?;
                        if old == file {
                            continue;
                        }
                        if let (Some(p), None, Some(b)) = (parent, old, file) {
                            let candidates: Vec<_> = p
                                .tree
                                .iter()
                                .filter(|(k, v)| v.id == b.id && !c.tree.contains_key(*k))
                                .collect();
                            if candidates.len() == 1
                                && c.tree
                                    .iter()
                                    .filter(|(k, v)| v.id == b.id && !p.tree.contains_key(*k))
                                    .count()
                                    == 1
                            {
                                rename = format!(" [{} -> {}]", candidates[0].0, path);
                                path = candidates[0].0.clone();
                            }
                        }
                    }
                    if q.text == "context-v1" && r.keys.len() >= 12 {
                        break;
                    }
                    r.keys.push(format!(
                        "{} {} {} {}{}",
                        c.id()?,
                        c.created_ms,
                        c.author,
                        c.message.escape_default(),
                        rename
                    ));
                }
            }
            "label" => {
                ensure!(
                    q.base == main.id()? && !main.change.is_empty(),
                    "pull current main first"
                );
                ensure!(
                    !q.key.is_empty()
                        && q.key.len() <= 128
                        && q.key
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b)),
                    "invalid label"
                );
                ensure!(!labels.contains_key(&q.key), "immutable label");
                effect = Some(Effect::Label(q.key, q.base));
            }
            "labels" => {
                r.keys = labels
                    .iter()
                    .map(|(name, id)| format!("{name} {id}"))
                    .collect();
            }
            "revision" => {
                let id = labels.get(&q.key).unwrap_or(&q.key);
                let c = if main.id()? == *id {
                    main
                } else {
                    // Land only appends to stream history. Each old revision is
                    // hashed at most once per process, including on followers.
                    let index = self.landed.entry(q.stream.clone()).or_default();
                    for (pos, c) in history.iter().enumerate().skip(index.len()) {
                        index.insert(c.id()?, pos);
                    }
                    history
                        .get(*index.get(id).context("unknown landed revision")?)
                        .context("stale history index")?
                };
                if let Some(path) = q.paths.first() {
                    valid(path)?;
                    let mut one = c.clone();
                    one.tree = [(
                        path.clone(),
                        c.tree
                            .lookup(path)?
                            .context("missing historical file")?
                            .clone(),
                    )]
                    .into();
                    r.main = Some(one);
                } else {
                    r.main = Some(c.clone());
                }
            }
            "handshake" | "fetch/meta" => {
                if op != "handshake" || q.text != "connect" {
                    r.main = Some(main.clone());
                }
                r.locks = h.locks.clone();
            }
            "web-login" => {
                self.tickets.retain(|_, v| v.1 > now());
                r.message = random();
                self.tickets
                    .insert(r.message.clone(), (q.user.clone(), now() + 90));
            }
            "uploads/begin" => {
                ensure!(q.base == main.id()?, "main advanced");

                r.message = h
                    .sessions
                    .iter()
                    .find(|(_, session)| {
                        session.expires > time
                            && session.owner == q.user
                            && session.device == q.device
                            && session.stream == q.stream
                            && session.base == q.base
                    })
                    .map(|(id, _)| id.clone())
                    .unwrap_or_else(random);
                effect = Some(Effect::Begin(r.message.clone(), q.user, q.device, q.base));
            }
            "uploads/negotiate" | "uploads/xorb" | "uploads/part" | "uploads/commit" => {
                let sess = h.sessions.get(&q.session).context("session expired")?;
                ensure!(
                    sess.owner == q.user
                        && sess.device == q.device
                        && sess.expires > now()
                        && sess.stream == q.stream
                        && sess.base == main.id()?,
                    "stale session"
                );

                match op {
                    "uploads/part" => {
                        ensure!(!data.is_empty() && data.len() <= 8 << 20);
                        let index = q.key.parse::<usize>()?;
                        if index != 0 {
                            ensure!(
                                index.checked_mul(8 << 20)
                                    == Some(sess.parts.iter().map(|x| x.1 as usize).sum())
                            );
                        }
                        let parts = vcs_chunk::chunks(data)
                            .into_iter()
                            .map(|(range, id)| (id.to_string(), range.len() as u64))
                            .collect();
                        effect = Some(Effect::Part(q.session, index == 0, parts));
                    }
                    "uploads/negotiate" => {
                        ensure!(q.paths.len() <= 10000);
                        let mut existing = vec![];
                        for id in q.paths {
                            if s.locate(&id)?.is_none() {
                                r.keys.push(id)
                            } else {
                                existing.push(id)
                            }
                        }
                        effect = Some(Effect::Chunks(q.session, r.keys.clone(), existing));
                    }
                    "uploads/xorb" => {
                        let reader = Reader::open(data)?;
                        let mut keys = vec![];
                        for id in reader.ids() {
                            ensure!(sess.wanted.contains(&id.to_string()), "unnegotiated chunk");
                            reader.read(id, None)?;
                            keys.push(id.to_string());
                        }
                        effect = Some(Effect::Chunks(q.session, vec![], keys));
                    }
                    _ => {
                        let cert = h.sessions.get(&q.session).unwrap();
                        if q.text == "delta-v1" {
                            let (mut stack, deletes): (Vec<Commit>, Vec<Vec<String>>) =
                                vcs_store::decode(&s.read(&cert.parts)?)?;
                            ensure!(stack.len() == deletes.len());
                            let mut prior = main.tree.clone();
                            for (c, keys) in stack.iter_mut().zip(deletes) {
                                prior = prior.patched(&c.tree, &keys)?;
                                c.tree = prior.clone();
                            }
                            q.stack = stack;
                        }
                        let mut patches = vec![];
                        let mut last = main;
                        let mut ids = BTreeSet::new();
                        ensure!(!q.stack.is_empty());
                        for c in &q.stack {
                            ensure!(ids.insert(c.change.clone()), "repeated change");
                            check_change(s, h, &q, last, c)?;
                            for k in changes(&last.tree, &c.tree) {
                                if let Some(blob) = c.tree.lookup(&k)? {
                                    ensure!(
                                        blob.chunks.iter().all(|x| cert.chunks.contains(&x.0)),
                                        "uncertified chunk"
                                    );
                                    blob.write_to(s, std::io::sink())?;
                                }
                            }
                            if h.agents.contains_key(&q.user) && h.reviews.contains_key(&c.change) {
                                ensure!(
                                    h.events.get(&c.change).is_some_and(|events| events
                                        .iter()
                                        .filter(|e| e.action == "submit")
                                        .all(|e| e.user == q.user)),
                                    "agent cannot revise another submitter's change"
                                );
                                let revisions = &h.reviews[&c.change];
                                ensure!(
                                    revisions.last() == Some(c) || !revisions.contains(c),
                                    "stale submission retry, refresh the review"
                                );
                            }
                            if h.reviews.contains_key(&c.change) {
                                ensure!(
                                    h.review_stream.get(&c.change).cloned().unwrap_or_default()
                                        == q.stream,
                                    "different stream"
                                );
                            }
                            let mut patch = c.clone();
                            patch.tree = Default::default();
                            let mut removed = vec![];
                            for key in changes(&last.tree, &c.tree) {
                                if let Some(blob) = c.tree.lookup(&key)? {
                                    patch.tree.insert(key, blob.clone());
                                } else {
                                    removed.push(key);
                                }
                            }
                            patches.push((patch, removed));
                            last = c;
                        }
                        effect = Some(Effect::Submit(q.session, q.user, patches));
                        r.message = "submitted".into();
                    }
                }
            }
            "uploads/cancel" => {
                let sess = h.sessions.get(&q.session).context("unknown session")?;
                ensure!(sess.owner == q.user && sess.device == q.device);
                effect = Some(Effect::Cancel(q.session));
            }
            "reconstruct" => {
                ensure!(q.paths.len() <= 10000);
                let mut names = std::collections::BTreeMap::<String, BTreeSet<String>>::new();
                for id in q.paths {
                    names
                        .entry(s.locate(&id)?.context("missing chunk")?)
                        .or_default()
                        .insert(id);
                }
                for (key, ids) in names {
                    let mut intervals = vec![];
                    let size;
                    if let Some(index) = s.pack_index(&key)? {
                        size = index.size;
                        for id in ids {
                            let &(a, b) = index.frames.get(&id).context("missing frame")?;
                            intervals.push((a, b, id));
                        }
                        if q.text == "direct-v1" {
                            let pool = s.pool.as_ref().context("missing storage pool")?;
                            r.downloads
                                .insert(key.clone(), pool.grants(&key[..64], now() + 300)?);
                        }
                    } else {
                        let bytes = s.pack(&key)?;
                        size = bytes.len() as u64;
                        let reader = Reader::open(&bytes)?;
                        for id in ids {
                            let range = reader.frame_range(vcs_store::hash(&id)?)?;
                            intervals.push((range.start as u64, range.end as u64, id));
                        }
                    }
                    intervals.sort();
                    for (start, end, id) in intervals {
                        if let Some(t) = r
                            .terms
                            .last_mut()
                            .filter(|t| t.key == key && t.end == start)
                        {
                            t.end = end;
                            t.chunks.push(id);
                        } else {
                            r.terms.push(Term {
                                key: key.clone(),
                                start,
                                end,
                                size,
                                chunks: vec![id],
                            });
                        }
                    }
                    r.keys.push(key);
                }
                self.maintenance.lease(&r.keys);
            }
            "xorbs" => return s.pack(&q.key),
            "locks/rebind" => {
                ensure!(!q.paths.is_empty() && q.base == main.id()?, "stale rebind");
                let mut locks = h.locks.clone();
                let devices = h.lock_devices.clone();
                let generation = h.generation + 1;
                for path in q.paths {
                    let k = valid(&path)?;
                    let (owner, g) = locks.get_mut(&k).context("lock missing")?;
                    ensure!(
                        owner == &q.user && devices.get(&k) == Some(&q.device),
                        "only the original lock holder can rebind"
                    );
                    *g = generation;
                }
                effect = Some(Effect::Lock(devices));
                r.locks = locks;
            }
            "locks/acquire" | "locks/release" => {
                ensure!(q.base == main.id()?, "stale lock base");
                ensure!(!q.paths.is_empty());
                let mut locks = h.locks.clone();
                let mut devices = h.lock_devices.clone();
                let generation = h.generation + 1;
                for p in q.paths {
                    let k = valid(&p)?;
                    if op == "locks/acquire" {
                        ensure!(!locks.contains_key(&k), "already locked");
                        devices.insert(k.clone(), q.device.clone());
                        locks.insert(k, (q.user.clone(), generation));
                    } else {
                        let (owner, g) = locks.get(&k).context("unlocked")?;
                        ensure!(
                            (owner == &q.user
                                && devices.get(&k) == Some(&q.device)
                                && q.grants.get(&k) == Some(g))
                                || (q.force && q.user == "admin"),
                            "invalid unlock"
                        );
                        locks.remove(&k);
                        devices.remove(&k);
                    }
                }
                effect = Some(Effect::Lock(devices));
                r.locks = locks;
            }
            "reviews/inbox" => r.keys = review_stack::inbox(h, main, history, &q.stream)?,
            "reviews/stack" | "reviews/approve-stack" => {
                effect =
                    review_stack::process(s, h, main, &q, &mut r, op == "reviews/approve-stack")?;
            }
            "reviews/events" => {
                let c = h
                    .reviews
                    .get(&q.key)
                    .and_then(|v| v.last())
                    .context("unknown change")?;
                ensure!(c.id()? == q.base, "obsolete review");
                let events = h.events.get(&q.key).map(Vec::as_slice).unwrap_or_default();
                let (action, text) = q.text.split_once(' ').unwrap_or((&q.text, ""));
                match action {
                    "ci-pass" | "ci-fail" => {
                        ensure!(q.user == "ci", "only the ci identity can report checks")
                    }
                    "approve" | "revoke" | "comment" | "abandon" => {
                        ensure!(q.user != "ci", "ci cannot review")
                    }
                    _ => bail!("invalid event"),
                }
                if action == "approve" {
                    ensure!(
                        !events.iter().any(|e| e.version == q.base
                            && e.action == "submit"
                            && e.user == q.user),
                        "cannot approve own submission"
                    )
                }
                let anchor = if action == "comment" && !q.paths.is_empty() {
                    Some(anchors::create(
                        s,
                        c,
                        &q.paths[0],
                        q.paths.get(1).context("line required")?.parse()?,
                    )?)
                } else {
                    None
                };
                effect = Some(Effect::Event(
                    q.key,
                    Event {
                        anchor,
                        action: action.into(),
                        text: text.into(),
                        version: q.base,
                        user: q.user.clone(),
                    },
                ));
            }
            "reviews/interdiff" => {
                let versions = h.reviews.get(&q.key).context("unknown change")?;
                let c = versions.last().unwrap();
                r.events = h.events.get(&q.key).cloned().unwrap_or_default();
                for e in &mut r.events {
                    e.text = anchors::display(s, c, e);
                }
                let find = |id: &str| -> Result<&Commit> {
                    std::iter::once(main)
                        .chain(history.iter())
                        .chain(h.reviews.values().flatten())
                        .find(|x| x.id().ok().as_deref() == Some(id))
                        .context("parent unavailable")
                };
                let base = find(&c.parent)?;
                let prev = if versions.len() > 1 {
                    let old = &versions[versions.len() - 2];
                    rebase(s, find(&old.parent)?, base, old)?
                } else {
                    base.clone()
                };
                r.keys = changes(&prev.tree, &c.tree).into_iter().collect();
                let mut review = c.clone();
                if q.text == "patch-v1" {
                    r.reviewed_revision = Some(c.id()?);
                    review.tree = Default::default();
                    for k in &r.keys {
                        if let Some(b) = c.tree.lookup(k)? {
                            review.tree.insert(k.clone(), b.clone());
                        }
                    }
                }
                r.stack.push(review);
                for k in &r.keys {
                    if r.patch.len() >= 2 << 20 {
                        r.patch
                            .push_str("Preview truncated. Use a review workspace for all files.\n");
                        break;
                    }
                    r.patch.push_str(&vcs_dag::patch(
                        s,
                        k,
                        prev.tree.lookup(k)?,
                        c.tree.lookup(k)?,
                    )?);
                }
                if !prev.conflicts.is_empty() {
                    r.message = "ConflictedInterdiff".into()
                }
            }
            "land" => {
                if q.text == "refs-v1" {
                    q.stack = q
                        .paths
                        .iter()
                        .map(|pair| -> Result<Commit> {
                            let (key, id) = pair.split_once(':').context("bad reference")?;
                            let c = h
                                .reviews
                                .get(key)
                                .and_then(|v| v.last())
                                .context("missing review")?;
                            ensure!(c.id()? == id, "obsolete review");
                            Ok(c.clone())
                        })
                        .collect::<Result<_>>()?;
                }
                ensure!(q.base == main.id()? && !q.stack.is_empty(), "stale landing");
                let mut tip = main;
                let approvals = h.approvals();
                for c in &q.stack {
                    ensure!(
                        h.review_stream.get(&c.change).cloned().unwrap_or_default() == q.stream,
                        "wrong stream"
                    );
                    ensure!(
                        h.reviews.get(&c.change).and_then(|v| v.last()) == Some(c),
                        "obsolete version"
                    );
                    ensure!(
                        !h.events[&c.change]
                            .iter()
                            .any(|e| e.action == "abandon"
                                && c.id().ok().as_ref() == Some(&e.version)),
                        "abandoned"
                    );
                    // Agent submissions always require an independent human
                    // vote, even on streams with automatic extension rules.
                    let auto = check_change(s, h, &q, tip, c)?
                        && !h.events[&c.change]
                            .iter()
                            .rev()
                            .find(|e| e.action == "submit")
                            .is_some_and(|e| h.agents.contains_key(&e.user));
                    ensure!(
                        auto || approvals.status(c)? != ApprovalStatus::Pending,
                        "approval required"
                    );
                    if policy(s, tip)?.2 || policy(s, c)?.2 {
                        let rev = c.id()?;
                        let last = h.events[&c.change].iter().rev().find(|e| {
                            e.version == rev
                                && e.user == "ci"
                                && matches!(e.action.as_str(), "ci-pass" | "ci-fail")
                        });
                        ensure!(
                            h.users.contains_key("ci")
                                && last.is_some_and(|e| e.action == "ci-pass"),
                            "passing CI required for this revision"
                        );
                    }
                    tip = c;
                }
                effect = Some(Effect::Land(
                    q.stack.iter().map(|c| c.change.clone()).collect(),
                ));
                if q.text != "refs-v1" {
                    r.main = Some(tip.clone());
                }
            }
            "pins/acquire" => {
                ensure!(q.base == main.id()?, "pin base advanced");
                ensure!(!q.device.is_empty());
                r.message = random();
                effect = Some(Effect::Pin(q.device, q.user));
            }
            "pins/validate" => {
                let (owner, c) = h.pins.get(&q.key).context("no pin")?;
                let (device, seq) = h.pin_meta.get(&q.key).context("missing pin metadata")?;
                ensure!(
                    !h.frozen && owner == &q.user && device == &q.device,
                    "invalid device or frozen hub"
                );
                maintenance::covers_pin(s, h, *seq)?;
                let mut keys = BTreeSet::new();
                c.live(&mut keys);
                for id in &keys {
                    ensure!(s.locate(id)?.is_some(), "pin contents missing")
                }
                r.keys = keys.into_iter().collect();
            }
            "pins/release" => {
                ensure!(h.pin_meta.get(&q.key).is_some_and(|x| x.0 == q.device));

                ensure!(h.pins.get(&q.key).is_some_and(|x| x.0 == q.user));
                effect = Some(Effect::Unpin(q.key));
            }
            "admin/enroll" | "admin/offboard" => {
                ensure!(q.user == "admin", "admin required");
                if op == "admin/enroll" {
                    validate_key(&q.text)?;
                    ensure!(
                        h.enrollable(&q.key)
                            && !h
                                .users
                                .values()
                                .any(|k| k.strip_prefix("agent:").unwrap_or(k) == q.text),
                        "user or key unavailable"
                    );
                    effect = Some(Effect::Enroll(q.key, q.text));
                } else {
                    ensure!(
                        q.key != "admin" && h.users.contains_key(&q.key),
                        "unknown or protected user"
                    );
                    effect = Some(Effect::Offboard(q.key));
                }
            }
            "admin/backup" | "admin/gc" => {
                ensure!(q.user == "admin" && (op != "admin/gc" || !h.frozen));
            }
            "admin/scrub" => {
                ensure!(q.user == "admin");
                s.scrub()?;
            }
            _ => bail!("unknown method"),
        }
        if let Some(effect) = effect {
            let edit = Edit {
                external: None,
                previous: (s.head.seq, s.head.hash.to_string()),
                time,
                request: request_id,
                signature: sig.into(),
                reply: r.clone(),
                stream: q.stream,
                effect,
            };
            if !self.preparing {
                edit.install_content(s, data)?;
                edit.apply(&mut self.state)?;
            }
            self.pending.push(edit);
            if !self.batch && !self.preparing {
                self.flush()?;
            }
        }
        let s = &self.store;
        r.incarnation = inc;
        r.seq = s.head.seq;
        r.chain = s.head.hash.to_string();
        r.proof = receipt(&self.secret, &r.incarnation, r.seq, &r.chain)?;
        encode(&r)
    }
}
impl Server {
    fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.poisoned = true;
        ensure!(
            !self.store.root.join("rollback").exists(),
            "rollback latched"
        );
        let delta = encode(&self.pending)?;
        if self.store.head.seq == 0 || delta.len() > 60 << 20 {
            self.store.commit(&self.state)?;
        } else {
            self.store.commit_delta(&delta)?;
        }
        self.pending.clear();
        self.poisoned = false;
        Ok(())
    }
}
// Only bounded control messages enter the batch. The server mutex shields the
// tentative state from readers. Successful members share one durable sequence.
struct Item {
    op: String,
    body: Bytes,
    signature: String,
    reply: tokio::sync::oneshot::Sender<Result<Vec<u8>>>,
}
type Queue = tokio::sync::mpsc::Sender<Item>;
fn batch_worker(server: Shared) -> Queue {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Item>(64);
    std::thread::spawn(move || {
        while let Some(first) = rx.blocking_recv() {
            let mut items = vec![first];
            std::thread::sleep(std::time::Duration::from_millis(2));
            while items.len() < 32 {
                if let Ok(item) = rx.try_recv() {
                    items.push(item)
                } else {
                    break;
                }
            }
            let mut server = server.lock().unwrap();
            server.run_batch(items);
        }
    });
    tx
}
impl Server {
    fn run_batch(&mut self, items: Vec<Item>) {
        self.batch = true;
        let mut replies = vec![];
        for i in items {
            let result = self.apply(&i.op, &i.body, &i.signature);
            replies.push((i.reply, result));
        }
        self.batch = false;
        if let Err(e) = self.flush() {
            eprintln!("commit failed: {e:#}");
        }
        for (sender, result) in replies {
            let _ = sender.send(result.and_then(|b| self.committed_reply(&b)));
        }
    }
    fn committed_reply(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        ensure!(!self.poisoned, "commit outcome unknown; restart required");
        let mut r: Reply = vcs_store::decode(bytes)?;
        r.seq = self.store.head.seq;
        r.chain = self.store.head.hash.to_string();
        r.proof = receipt(&self.secret, &r.incarnation, r.seq, &r.chain)?;
        encode(&r)
    }
}
async fn rpc(
    axum::Extension(queue): axum::Extension<Queue>,
    axum::Extension(group): axum::Extension<cluster::Group>,
    State(server): State<Shared>,
    Route(op): Route<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let signature = headers
        .get("x-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if let Some(group) = group {
        match op.as_str() {
            "admin/replace-voter" => return group.replace(server, body, signature).await,
            "admin/gc" => {
                return (
                    StatusCode::BAD_REQUEST,
                    "cluster GC is disabled while voters retain replay logs",
                )
                    .into_response();
            }
            "tasks/get" | "tasks/list" | "tasks/snapshot" | "handshake" | "fetch/meta"
            | "fetch/delta" | "locks/list" | "streams/list" | "shelves/list" | "shelves/get"
            | "web-login" | "reconstruct" | "xorbs" | "reviews/inbox" | "reviews/stack"
            | "reviews/interdiff" | "history" | "revision" | "labels" | "pins/validate"
            | "admin/scrub" | "admin/backup" => {
                if !group.barrier().await {
                    return cluster::unavailable();
                }
            }
            _ => return group.write(server, op, body, signature).await,
        }
    }
    if body.len() < 8 << 20
        && matches!(
            op.as_str(),
            "locks/acquire" | "locks/release" | "land" | "reviews/events" | "uploads/commit"
        )
    {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if queue
            .send(Item {
                op,
                signature,
                body,
                reply,
            })
            .await
            .is_err()
        {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return match rx.await {
            Ok(Ok(b)) => ([("content-type", "application/cbor")], b).into_response(),
            Ok(Err(e)) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
    }
    match tokio::task::spawn_blocking(move || maintenance::dispatch(server, &op, &body, &signature))
        .await
    {
        Ok(Ok(data)) => ([("content-type", "application/cbor")], data).into_response(),
        Ok(Err(e)) if e.is::<maintenance::MissingBackup>() => {
            (StatusCode::PRECONDITION_FAILED, e.to_string()).into_response()
        }
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
fn download(shared: &Shared, b: &[u8], signature: &str) -> Result<Vec<u8>> {
    let (q, _) = unframe(b)?;
    let (root, pool) = {
        let mut srv = shared.lock().unwrap();
        srv.authenticate("xorbs", &q, b, signature)?;
        srv.maintenance.lease(std::slice::from_ref(&q.key));
        (srv.store.root.clone(), srv.store.pool.clone())
    };
    Store::load_pack(&root, &q.key, pool.as_ref())
}
async fn range_get(
    axum::Extension(group): axum::Extension<cluster::Group>,
    State(server): State<Shared>,
    Route(key): Route<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(g) = group
        && !g.barrier().await
    {
        return cluster::unavailable();
    }
    let load = move || -> Result<Response> {
        let header = |name: &str| -> Result<&str> {
            Ok(headers.get(name).context("missing header")?.to_str()?)
        };
        let b = hex::decode(header("x-request")?)?;
        let (q, _) = unframe(&b)?;
        ensure!(q.key == key && q.text == header("range")?);
        let (a, bound) = q
            .text
            .strip_prefix("bytes=")
            .context("unit")?
            .split_once('-')
            .context("range")?;
        let start = a.parse::<usize>()?;
        let last = bound.parse::<usize>()?;
        let bytes = download(&server, &b, header("x-signature")?)?;
        ensure!(start <= last && last < bytes.len());
        let range = format!("bytes {start}-{last}/{}", bytes.len());
        Ok((
            StatusCode::PARTIAL_CONTENT,
            [("content-range", range)],
            Bytes::from(bytes).slice(start..=last),
        )
            .into_response())
    };
    match tokio::task::spawn_blocking(load).await {
        Ok(Ok(r)) => r,
        _ => StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
    }
}
async fn stream(
    axum::Extension(group): axum::Extension<cluster::Group>,
    State(server): State<Shared>,
    headers: HeaderMap,
    b: Bytes,
) -> Response {
    use axum::response::sse::{Event, KeepAlive, Sse};
    let signature = headers
        .get("x-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if let Some(g) = &group
        && !g.barrier().await
    {
        return cluster::unavailable();
    }
    let Ok(user) = unframe(&b).and_then(|(q, _)| {
        server
            .lock()
            .unwrap()
            .authenticate("handshake", &q, &b, signature)?;
        Ok(q.user)
    }) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let inc = hex::encode(server.lock().unwrap().store.incarnation);
    let mut prev = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(':'))
        .filter(|(i, _)| *i == inc)
        .and_then(|(_, n)| n.parse().ok());
    let events = async_stream::stream! {
        loop{
            if let Some(g) = &group && !g.barrier().await {break}
            let updates={
                let s=server.lock().unwrap();
                if s.poisoned || !s.state.users.contains_key(&user) || s.state.agents.get(&user).is_some_and(|g|g.expires<=now()){break}
                s.state.lock_updates(prev)
            };
            for (seq,locks) in updates{
                prev=Some(seq);
                let id=format!("{inc}:{seq}");
                yield Ok::<_,std::convert::Infallible>(Event::default().id(id).data(hex::encode(encode(&locks).unwrap())));
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    };
    Sse::new(events)
        .keep_alive(KeepAlive::default().interval(std::time::Duration::from_secs(30)))
        .into_response()
}
#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let arg = |i: usize| {
        args.get(i)
            .map(String::as_str)
            .context("usage: vcs-server COMMAND DIR [argument]")
    };
    let cmd = arg(0)?;
    let root = Path::new(arg(1)?);
    match cmd {
        "storage-init" if arg(2)?.contains(':') => {
            ensure!(
                args.len() >= 5,
                "default storage pool requires three servers for two copies and a spare"
            );
            return storage::configure(root, Some(2), &args[2..]);
        }
        "storage-init" => return storage::configure(root, Some(arg(2)?.parse()?), &args[3..]),
        "storage-expand" | "storage-install" | "storage-drain" => {
            return cluster::expand::submit(root, arg(2)?, cmd == "storage-drain").await;
        }
        "storage-add" => return storage::configure(root, None, &args[2..]),
        "storage-serve" => return storage::serve(root, args.get(2).map(String::as_str)).await,
        _ => {}
    }
    ensure!(
        !root.join("STAGING").try_exists()?,
        "incomplete replacement, never serve this directory"
    );
    if root.join("cluster.cbor").exists() || root.join("raft.db").exists() {
        ensure!(
            matches!(
                cmd,
                "serve" | "doctor" | "scrub" | "storage-repair" | "storage-check"
            ),
            "standalone mutation disabled on a cluster voter"
        );
        ensure!(
            root.join("cluster.cbor").exists() && root.join("raft.db").exists(),
            "incomplete cluster member"
        );
    }
    if cmd == "restore" {
        let from = Path::new(arg(2)?);
        ensure!(from.join("COMPLETE").exists());
        let source = Store::open(from)?;
        ensure!(fs::read_to_string(from.join("COMPLETE"))? == source.head.hash.to_string());
        snapshot(&source, root)?;
        source.clean()?;
    } else if cmd == "init" {
        ensure!(!root.exists(), "choose a new directory")
    } else {
        ensure!(root.join("journal").exists(), "missing repository")
    }
    let mut s = Store::open(root)?;
    if root.join("cluster.cbor").exists() {
        cluster::attach_storage(&mut s)?;
    }
    let mut h: Hub = s.replay(edits::replay)?;
    if root.join("rollback").exists() {
        ensure!(
            matches!(cmd, "doctor" | "scrub" | "reincarnate" | "serve"),
            "rollback latched"
        );
    }
    h.chain.insert(s.head.seq, s.head.hash.to_string());
    match cmd {
        "storage-check" => storage::audit(&s).await?,
        "storage-repair" => {
            let pool = s.pool.as_ref().context("no storage pool")?;
            let mut count = 0;
            for name in s.packs()? {
                if s.root.join("xorbs").join(format!("{name}.ref")).is_file() {
                    let b = s.pack(&name)?;
                    pool.replicate(&name[..64], &b)?;
                    count += 1;
                }
            }
            println!("Verified and replicated {count} packs");
        }
        "cluster-init" => {
            let dest = Path::new(arg(2)?);
            let (peers, storage) = match &args[3..] {
                [flag, file, peers @ ..] if flag == "--storage" => {
                    (peers, Some(storage::Pool::load(Path::new(file))?))
                }
                peers => (peers, None),
            };
            cluster::bootstrap(&s, dest, peers, storage)?;
        }
        "init" => {
            let cert = rcgen::generate_simple_self_signed(vec![
                "localhost".into(),
                "127.0.0.1".into(),
                args.get(2).cloned().unwrap_or("localhost".into()),
            ])?;
            atomic(&root.join("cert.pem"), cert.cert.pem().as_bytes())?;
            atomic(
                &root.join("key.pem"),
                cert.key_pair.serialize_pem().as_bytes(),
            )?;
            let (sec, pubkey) = keypair();
            h.users.insert("admin".into(), pubkey);
            atomic(&root.join("admin.secret"), sec.as_bytes())?;
            s.commit(&h)?;
        }
        "add-user" => {
            let user = arg(2)?;
            ensure!(h.enrollable(user), "user unavailable");
            let (sec, key) = keypair();
            h.users.insert(user.into(), key);
            atomic(&root.join(format!("{user}.secret")), sec.as_bytes())?;
            s.commit(&h)?;
        }
        "serve" => {
            // A restart after read-only or metadata work can reuse the index.
            // Store invalidates this marker before writing the next pack.
            s.clean()?;
            let config = axum_server::tls_rustls::RustlsConfig::from_pem_file(
                root.join("cert.pem"),
                root.join("key.pem"),
            )
            .await?;
            let shared = Arc::new(Mutex::new(Server {
                tickets: Default::default(),
                secret: fs::read_to_string(root.join("key.pem"))?,
                store: s,
                state: h,
                poisoned: false,
                batch: false,
                pending: vec![],
                landed: Default::default(),
                preparing: false,
                maintenance: Default::default(),
            }));
            let group = if root.join("cluster.cbor").exists() {
                Some(cluster::Cluster::start(root, shared.clone())?)
            } else {
                None
            };
            let default_address = group
                .as_ref()
                .map_or("127.0.0.1:7443", |g| g.address())
                .to_owned();
            let queue = batch_worker(shared.clone());
            let app = Router::new()
                .route(
                    "/internal/raft",
                    post(cluster::peer).layer(DefaultBodyLimit::max(200 << 20)),
                )
                .route(
                    "/internal/storage-expand",
                    post(cluster::expand::expand).layer(DefaultBodyLimit::max(1 << 20)),
                )
                .route("/cluster/status", axum::routing::get(cluster::status))
                .route("/review/{ticket}", axum::routing::get(web::reviews))
                .route("/v1/repos/studio/locks/stream", post(stream))
                .route(
                    "/v1/repos/studio/xorbs/{key}",
                    axum::routing::get(range_get),
                )
                .route("/v1/repos/studio/{*op}", post(rpc))
                .layer(DefaultBodyLimit::max(130 << 20))
                .layer(axum::Extension(queue))
                .layer(axum::Extension(group))
                .with_state(shared);
            let addr = tokio::net::lookup_host(
                args.get(2).map(String::as_str).unwrap_or(&default_address),
            )
            .await?
            .next()
            .context("unknown server host")?;
            println!("Listening on https://{addr}");
            axum_server::bind_rustls(addr, config)
                .serve(app.into_make_service())
                .await?;
            return Ok(());
        }
        "checkpoint" => {
            h.chain.insert(s.head.seq, s.head.hash.to_string());
            println!("removed {} metadata packs", s.checkpoint(&h)?);
        }
        "doctor" | "scrub" => {
            if root.join("cluster.cbor").exists() {
                cluster::doctor(&s)?;
            }
            s.scrub()?;
            for id in h.live() {
                ensure!(s.locate(&id)?.is_some(), "missing {id}")
            }
            println!("verified sequence {}", s.head.seq)
        }
        "backup" => {
            snapshot(&s, Path::new(arg(2)?))?;
            h.backup_path = Path::new(arg(2)?).canonicalize()?.display().to_string();
            h.chain.insert(s.head.seq, s.head.hash.to_string());
            h.backup_seq = s.head.seq;
            s.commit(&h)?;
        }
        "restore" | "reincarnate" => {
            s.incarnation = nonce();
            h.frozen = true;
            h.generation += 1;
            for (_, generation) in h.locks.values_mut() {
                *generation = h.generation;
            }
            h.ring.clear();
            h.record_locks();
            h.receipts.clear();
            h.sessions.clear();
            h.backup_path.clear();
            h.backup_seq = 0;
            s.commit(&h)?;
            if root.join("rollback").exists() {
                fs::remove_file(root.join("rollback"))?;
            }
        }
        "offboard" => {
            let user = arg(2)?;
            h.offboard(user)?;
            s.commit(&h)?;
        }
        "pins" => {
            for (id, (user, _)) in h.pins {
                println!("{id} {user}")
            }
        }
        "gc" => {
            ensure!(!h.frozen);
            println!("{}", s.gc(&h.live())?)
        }
        "recover" => {
            s.scrub()?;
            s.rebuild()?;
            for id in h.live() {
                ensure!(s.locate(&id)?.is_some(), "missing pinned chunk {id}")
            }
            h.frozen = false;
            s.commit(&h)?;
        }
        _ => bail!("unknown server command"),
    }
    s.clean()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn server(dir: &Path) -> Result<(Server, String)> {
        let store = Store::open(dir)?;
        let mut state = Hub::default();
        let (key, pk) = keypair();
        state.users.insert("test".into(), pk);
        Ok((
            Server {
                store,
                state,
                poisoned: false,
                pending: vec![],
                landed: Default::default(),
                preparing: false,
                maintenance: Default::default(),
                batch: false,
                tickets: Default::default(),
                secret: random(),
            },
            key,
        ))
    }
    fn req(server: &Server) -> Result<Request> {
        Ok(Request {
            user: "test".into(),
            device: "pc1".into(),
            nonce: random(),
            time: now(),
            incarnation: hex::encode(server.store.incarnation),
            base: server.state.main.id()?,
            ..Default::default()
        })
    }
    fn item(
        op: &str,
        key: &str,
        q: &Request,
    ) -> Result<(Item, tokio::sync::oneshot::Receiver<Result<Vec<u8>>>)> {
        let body = frame(q, &[])?;
        let signature = sign(op, &body, key)?;
        let (reply, rx) = tokio::sync::oneshot::channel();
        Ok((
            Item {
                op: op.into(),
                body: body.into(),
                signature,
                reply,
            },
            rx,
        ))
    }
    #[test]
    fn grouped_review_events_are_invisible_until_applied() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut s, key) = server(tmp.path())?;
        let change = Commit::new(&s.state.main, "test".into())?;
        let mut q = req(&s)?;
        q.key = change.change.clone();
        q.base = change.id()?;
        q.text = "comment hello".into();
        s.state.reviews.insert(q.key.clone(), vec![change]);
        let event = |r: &Request| item("reviews/events", &key, r).map(|v| v.0);
        let mut collision = q.clone();
        collision.text = "comment different".into();
        let mut invalid = q.clone();
        invalid.nonce = random();
        invalid.base = "obsolete".into();
        let mut other = q.clone();
        other.nonce = random();
        other.text = "comment next".into();
        let (data, results) = cluster::events::prepare(
            &mut s,
            vec![
                event(&q)?,
                event(&q)?,
                event(&collision)?,
                event(&invalid)?,
                event(&other)?,
            ],
        )?;
        assert_eq!(
            results.iter().map(|(_, v)| v.is_ok()).collect::<Vec<_>>(),
            [true, true, false, false, true]
        );
        assert!(s.state.events.is_empty() && s.state.receipts.is_empty() && s.pending.is_empty());
        edits::replay(&mut s.state, &data[4..])?;
        assert_eq!(
            s.state.events[&q.key]
                .iter()
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>(),
            ["hello", "next"]
        );
        let (retry, results) = cluster::events::prepare(&mut s, vec![event(&q)?])?;
        assert!(retry.is_empty() && results[0].1.is_ok());
        Ok(())
    }
    #[test]
    fn in_batch_overlay_and_fencing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut server, key) = server(tmp.path())?;
        let mut a = req(&server)?;
        a.paths = vec!["art.psd".into()];
        let mut b = a.clone();
        b.nonce = random();
        b.paths.insert(0, "other.psd".into());
        let (x, rx) = item("locks/acquire", &key, &a)?;
        let (y, ry) = item("locks/acquire", &key, &b)?;
        server.run_batch(vec![x, y]);
        rx.blocking_recv()??;
        assert!(ry.blocking_recv()?.is_err());
        assert_eq!(server.store.head.seq, 1);
        assert_eq!(server.state.locks.len(), 1);
        let mut unlock = req(&server)?;
        unlock.paths = a.paths.clone();
        unlock.grants.insert("art.psd".into(), 1);
        let (x, rx) = item("locks/release", &key, &unlock)?;
        a.nonce = random();
        let (y, ry) = item("locks/acquire", &key, &a)?;
        server.run_batch(vec![x, y]);
        rx.blocking_recv()??;
        ry.blocking_recv()??;
        assert_eq!(server.store.head.seq, 2);
        assert_eq!(server.state.locks["art.psd"].1, 3);
        unlock.nonce = random();
        let (z, rz) = item("locks/release", &key, &unlock)?;
        server.run_batch(vec![z]);
        assert!(rz.blocking_recv()?.is_err());
        Ok(())
    }
    #[test]
    fn rollback_latch_requires_authentic_receipt() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut server, key) = server(tmp.path())?;
        let mut q = req(&server)?;
        q.seen = 12;
        q.chain = random();
        for valid in [false, true] {
            if valid {
                q.proof = receipt(&server.secret, &q.incarnation, q.seen, &q.chain)?;
            }
            let b = frame(&q, &[])?;
            assert!(
                server
                    .apply("handshake", &b, &sign("handshake", &b, &key)?)
                    .is_err()
            );
            assert_eq!(tmp.path().join("rollback").exists(), valid);
        }
        Ok(())
    }
    #[test]
    fn self_grant_and_obsolete_landing_rejected() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut server, key) = server(tmp.path())?;
        let mut change = Commit::new(&server.state.main, "test".into())?;
        change.tree.insert(
            ".stackpolicy".into(),
            vcs_dag::Blob::save(&server.store, b"auto png")?,
        );
        change
            .tree
            .insert("a.png".into(), vcs_dag::Blob::save(&server.store, b"png")?);
        let mut q = req(&server)?;
        assert!(!check_change(
            &server.store,
            &server.state,
            &q,
            &server.state.main,
            &change
        )?);
        let mut newer = change.clone();
        newer.message = "amend".into();
        server
            .state
            .reviews
            .insert(change.change.clone(), vec![change.clone(), newer]);
        q.stack.push(change);
        let (x, rx) = item("land", &key, &q)?;
        server.run_batch(vec![x]);
        assert!(
            rx.blocking_recv()?
                .unwrap_err()
                .to_string()
                .contains("obsolete")
        );
        Ok(())
    }

    #[test]
    fn land_twice_in_batch_and_retry() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut server, key) = server(tmp.path())?;
        let change = Commit::new(&server.state.main, "reviewed".into())?;
        let mut a = req(&server)?;
        a.stack.push(change.clone());
        server
            .state
            .reviews
            .insert(change.change.clone(), vec![change.clone()]);
        server.state.events.insert(
            change.change.clone(),
            vec![Event {
                anchor: None,
                user: a.user.clone(),
                action: "approve".into(),
                version: change.id()?,
                text: String::new(),
            }],
        );
        let mut b = a.clone();
        b.nonce = random();
        let (one, first) = item("land", &key, &a)?;
        let (two, second) = item("land", &key, &b)?;
        server.run_batch(vec![one, two]);
        let reply = first.blocking_recv()??;
        assert!(second.blocking_recv()?.is_err());
        assert_eq!(server.store.head.seq, 1);
        let (retry, result) = item("land", &key, &a)?;
        server.run_batch(vec![retry]);
        assert_eq!(result.blocking_recv()??, reply);
        assert_eq!(server.store.head.seq, 1);
        assert_eq!(server.state.history.len(), 1);
        Ok(())
    }
    #[test]
    fn divergent_prefix_after_server_advance() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (mut server, key) = server(tmp.path())?;
        let mut q = req(&server)?;
        q.seen = 1;
        q.chain = random();
        q.proof = receipt(&server.secret, &q.incarnation, 1, &q.chain)?;
        for _ in 0..2 {
            server
                .state
                .chain
                .insert(server.store.head.seq, server.store.head.hash.to_string());
            server.store.commit(&server.state)?;
        }
        let b = frame(&q, &[])?;
        assert!(
            server
                .apply("handshake", &b, &sign("handshake", &b, &key)?)
                .is_err()
        );
        assert!(tmp.path().join("rollback").exists());
        Ok(())
    }
    #[test]
    fn lease_then_compact_and_reupload() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (server, _) = server(tmp.path())?;
        let chunks = server.store.ingest(&vec![3; 64000])?;
        let prior = server.store.packs()?;
        let shared = Arc::new(Mutex::new(server));
        shared.lock().unwrap().maintenance.lease(&prior);
        assert_eq!(maintenance::collect(&shared)?, "0");
        shared.lock().unwrap().maintenance = Default::default();
        assert_eq!(maintenance::collect(&shared)?, "1");
        let guard = shared.lock().unwrap();
        assert_eq!(guard.store.ingest(&vec![3; 64000])?, chunks);
        assert_ne!(guard.store.packs()?, prior);
        Ok(())
    }
}
