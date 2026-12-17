//! Authorize signed requests before receipt lookup. Only validated, deterministic
//! task replacements enter the journal. Lease time is chosen on the leader.
use super::*;

pub(super) fn authorize(g: &AgentGrant, op: &str, q: &Request) -> Result<()> {
    ensure!(g.expires > now(), "agent credential expired");
    let read = matches!(
        op,
        "handshake"
            | "fetch/meta"
            | "fetch/delta"
            | "reconstruct"
            | "xorbs"
            | "locks/list"
            | "streams/list"
            | "history"
            | "revision"
            | "labels"
            | "reviews/inbox"
            | "reviews/stack"
            | "reviews/interdiff"
            | "tasks/get"
            | "tasks/list"
            | "tasks/snapshot"
    );
    let write = match g.role.as_str() {
        "coder" => matches!(
            op,
            "uploads/begin"
                | "uploads/negotiate"
                | "uploads/xorb"
                | "uploads/part"
                | "uploads/commit"
                | "uploads/cancel"
                | "tasks/start"
                | "tasks/update"
                | "tasks/attach"
                | "tasks/request"
                | "tasks/close"
        ),
        "reviewer" => op == "tasks/verdict",
        _ => false,
    };
    let comment = op == "reviews/events" && q.text.starts_with("comment ");
    ensure!(read || write || comment, "agent permission denied");
    Ok(())
}

pub(super) fn enroll(h: &Hub, q: &Request) -> Result<Effect> {
    ensure!(q.user == "admin", "admin required");
    validate_key(&q.text)?;
    ensure!(
        q.key != "ci"
            && h.enrollable(&q.key)
            && !h
                .users
                .values()
                .any(|k| k.strip_prefix("agent:").unwrap_or(k) == q.text),
        "user or key unavailable"
    );
    let ttl = q.session.parse::<u64>()?;
    ensure!(
        (1..=86400).contains(&ttl) && matches!(q.base.as_str(), "coder" | "reviewer"),
        "expected coder or reviewer and 1..86400 seconds"
    );
    Ok(Effect::Agent(
        q.key.clone(),
        q.text.clone(),
        AgentGrant {
            role: q.base.clone(),
            expires: now() + ttl,
        },
    ))
}

pub(super) fn change(
    s: &Store,
    h: &Hub,
    main: &Commit,
    op: &str,
    q: &Request,
    r: &mut Reply,
) -> Result<Option<Effect>> {
    ensure!(
        (1..=80).contains(&q.key.len())
            && q.key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "invalid task ID"
    );
    let version = vcs_store::digest(
        "task-v1",
        &encode(&(
            op, &q.user, &q.stream, &q.key, &q.base, &q.session, &q.paths, &q.text,
        ))?,
    );
    let old = h.tasks.get(&q.key);
    if let Some(t) = old
        && t.version == version
    {
        let mut result = t.clone();
        result.stale = !t.tip.is_empty() && !current(h, &main.id()?, t);
        r.tasks.push(result);
        return Ok(None);
    }
    let now = now();
    let mut t = if op == "tasks/start" {
        ensure!(old.is_none(), "task ID already used");
        ensure!(
            !q.text.trim().is_empty() && q.text.len() <= 512,
            "invalid task title"
        );
        Task {
            id: q.key.clone(),
            owner: q.user.clone(),
            title: q.text.clone(),
            stream: q.stream.clone(),
            ..Default::default()
        }
    } else {
        let t = old.context("unknown task")?;
        ensure!(
            t.stream == q.stream && !t.closed && t.version == q.base,
            "stale task version"
        );
        if op != "tasks/verdict" {
            ensure!(
                t.owner == q.user || (op == "tasks/close" && q.user == "admin"),
                "task owner required"
            );
        }
        t.clone()
    };
    match op {
        "tasks/start" | "tasks/update" => {
            let ttl = q.session.parse::<u64>()?;
            ensure!(
                (1..=86400).contains(&ttl) && (1..=256).contains(&q.paths.len()),
                "expected 1..86400 seconds and 1..256 files"
            );
            t.expires = (now + ttl).min(h.agents.get(&q.user).map_or(u64::MAX, |g| g.expires));
            let mut paths = BTreeSet::new();
            for path in &q.paths {
                ensure!(
                    path.len() <= 1024 && paths.insert(valid(path)?),
                    "duplicate or oversized intent"
                );
            }
            t.paths = paths.into_iter().collect();
        }
        "tasks/close" => t.closed = true,
        "tasks/attach" | "tasks/request" | "tasks/verdict" => {
            ensure!(
                t.expires > now && h.users.contains_key(&t.owner),
                "task expired"
            );
            let request = op != "tasks/verdict";
            if request {
                ensure!(
                    q.paths.len() == 2
                        && ((op == "tasks/attach" && q.text.is_empty())
                            || (q.text != q.user
                                && h.users.contains_key(&q.text)
                                && h.agents
                                    .get(&q.text)
                                    .is_some_and(|g| g.role == "reviewer" && g.expires > now))),
                    "choose an active review agent"
                );
                t.tip = q.paths[0].clone();
                t.revision = q.paths[1].clone();
                t.reviewer = q.text.clone();
                t.note.clear();
                t.verdict.clear();
            } else {
                ensure!(
                    t.reviewer == q.user && !t.reviewer.is_empty(),
                    "assigned reviewer required"
                );
                ensure!(
                    matches!(q.session.as_str(), "pass" | "changes")
                        && !q.text.trim().is_empty()
                        && q.text.len() <= 4096,
                    "expected pass or changes and a review note"
                );
                t.verdict = q.session.clone();
                t.note = q.text.clone();
            }
            let mut review = Reply::default();
            let query = Request {
                key: t.tip.clone(),
                stream: q.stream.clone(),
                user: q.user.clone(),
                incarnation: q.incarnation.clone(),
                ..Default::default()
            };
            review_stack::process(s, h, main, &query, &mut review, false)?;
            ensure!(
                review
                    .layers
                    .last()
                    .is_some_and(|c| c.revision == t.revision),
                "stale task revision"
            );
            ensure!(
                h.events.get(&t.tip).is_some_and(|events| events
                    .iter()
                    .any(|e| e.action == "submit" && e.version == t.revision && e.user == t.owner)),
                "task owner must submit tip"
            );
            if request {
                t.head = main.id()?;
                t.layers = review
                    .layers
                    .iter()
                    .map(|c| (c.change.clone(), c.version))
                    .collect();
            } else {
                ensure!(current(h, &main.id()?, &t), "stale task revision");
                ensure!(
                    q.paths.len() == 1 && review.reviewed_revision.as_ref() == q.paths.first(),
                    "stale review digest"
                );
            }
        }
        _ => bail!("invalid task action"),
    }
    t.version = version;
    r.tasks.push(t.clone());
    Ok(Some(Effect::Task(Box::new(t))))
}

// Bind to every submission generation, including a change restored to the
// same byte content after an intervening amendment. No history-wide scan.
pub(super) fn current(h: &Hub, head: &str, t: &Task) -> bool {
    t.head == head
        && !t.layers.is_empty()
        && t.layers.iter().all(|(key, version)| {
            h.reviews
                .get(key)
                .is_some_and(|versions| versions.len() == *version)
                && !h.events.get(key).is_some_and(|events| {
                    events
                        .iter()
                        .rev()
                        .take_while(|e| e.action != "submit")
                        .any(|e| e.action == "abandon")
                })
        })
}
