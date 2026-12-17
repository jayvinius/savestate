//! Review a contiguous stack rooted at the current stream head. A digest binds
//! even unselected ancestors and descendants to the version shown to the user.
use super::*;
use std::collections::HashMap;

pub(super) fn process(
    s: &Store,
    h: &Hub,
    main: &Commit,
    q: &Request,
    r: &mut Reply,
    approve: bool,
) -> Result<Option<Effect>> {
    let mut latest = HashMap::new();
    for (key, versions) in &h.reviews {
        if h.review_stream
            .get(key)
            .map(String::as_str)
            .unwrap_or_default()
            == q.stream
            && let Some(c) = versions.last()
        {
            latest.insert(c.id()?, c);
        }
    }
    let tip = h
        .reviews
        .get(&q.key)
        .and_then(|v| v.last())
        .context("unknown stack tip")?;
    let head = main.id()?;
    let mut id = tip.id()?;
    let mut chain = Vec::new();
    while id != head {
        let c = latest
            .remove(&id)
            .context("stack is stale or on another stream, restack and submit again")?;
        ensure!(
            !h.events
                .get(&c.change)
                .is_some_and(|ev| ev.iter().any(|e| e.version == id && e.action == "abandon")),
            "stack contains an abandoned layer"
        );
        chain.push((id, c));
        id = c.parent.clone();
    }
    ensure!(!chain.is_empty(), "stack already landed");
    chain.reverse();
    let manifest = chain
        .iter()
        .map(|(id, c)| (&c.change, id, h.reviews[&c.change].len() as u64))
        .collect::<Vec<_>>();
    let digest = vcs_store::digest(
        "stack-review-v2",
        &encode(&(&q.incarnation, &q.stream, &q.user, manifest))?,
    );
    if approve {
        ensure!(digest == q.base, "stack changed, review it again");
        let selected: BTreeSet<_> = q.paths.iter().collect();
        ensure!(
            !selected.is_empty() && selected.len() == q.paths.len(),
            "select distinct layers"
        );
        let mut items = vec![];
        for (id, c) in chain {
            if !selected.contains(&id) {
                continue;
            }
            let events = h.events.get(&c.change).context("no submission")?;
            ensure!(
                events
                    .iter()
                    .any(|e| e.version == id && e.action == "submit")
                    && !events
                        .iter()
                        .any(|e| e.version == id && e.action == "submit" && e.user == q.user),
                "cannot approve own submission"
            );
            items.push((
                c.change.clone(),
                Event {
                    anchor: None,
                    action: "approve".into(),
                    text: String::new(),
                    version: id,
                    user: q.user.clone(),
                },
            ));
        }
        ensure!(
            items.len() == selected.len(),
            "unknown revision in selection"
        );
        r.message = format!("Approved {} layers", items.len());
        return Ok(Some(Effect::Approvals(items)));
    }
    if let Some(baseline) = q.baselines.iter().take(2).find(|b| b.digest != digest) {
        r.since_review = since::compare(s, h, main, q, baseline, &chain).unwrap_or_else(|_| {
            "Previous comparison unavailable. Review the combined diff and individual layers."
                .into()
        });
    }
    r.reviewed_revision = Some(digest);
    let approvals = h.approvals();
    let mut reusable = HashMap::new();
    let mut prev = main;
    let mut remaining = 16usize << 20;
    for (revision, c) in chain {
        let mut events = h.events.get(&c.change).cloned().unwrap_or_default();
        for e in &mut events {
            e.text = anchors::display(s, c, e);
        }
        let status = approvals.status(c)?;
        let mut layer = ReviewLayer {
            change: c.change.clone(),
            revision,
            message: c.message.clone(),
            author: c.author.clone(),
            version: h.reviews[&c.change].len(),
            approved: status != ApprovalStatus::Pending,
            carried: status == ApprovalStatus::Carried,
            events,
            ..Default::default()
        };
        for k in changes(&prev.tree, &c.tree) {
            let diff = vcs_dag::patch(s, &k, prev.tree.lookup(&k)?, c.tree.lookup(&k)?)?;
            remaining = remaining
                .checked_sub(diff.len() + k.len())
                .context("stack exceeds 16 MiB, review layers individually")?;
            // Reuse an exact parent-to-child diff if this file appears only
            // once. Binary previews may otherwise decode the same pack twice.
            reusable
                .entry(k.clone())
                .and_modify(|v| *v = None)
                .or_insert(Some((r.layers.len(), layer.patch.len(), diff.len())));
            layer.patch.push_str(&diff);
            layer.files.push(k);
        }
        r.layers.push(layer);
        prev = c;
    }
    // Generate the net patch from the actual endpoints. Intermediate edits
    // that cancel each other disappear from this view.
    if r.layers.len() > 1 {
        let mut budget = 16usize << 20;
        for k in changes(&main.tree, &tip.tree) {
            let fresh;
            let diff = if let Some(Some((i, start, len))) = reusable.get(&k) {
                &r.layers[*i].patch[*start..*start + *len]
            } else {
                fresh = vcs_dag::patch(s, &k, main.tree.lookup(&k)?, tip.tree.lookup(&k)?)?;
                &fresh
            };
            if diff.len() > budget {
                r.patch.clear();
                r.message =
                    "Combined diff exceeds 16 MiB. All layer patches are shown below.".into();
                break;
            }
            budget -= diff.len();
            r.patch.push_str(diff);
        }
    }
    Ok(None)
}

/// Group active changes by tip, including separate paths through a fork.
pub(super) fn inbox(
    h: &Hub,
    main: &Commit,
    history: &[Commit],
    stream: &str,
) -> Result<Vec<String>> {
    let head = main.id()?;
    let mut landed = BTreeSet::from([head.clone()]);
    for c in history {
        landed.insert(c.id()?);
    }
    let mut pending = HashMap::new();
    let mut parents = BTreeSet::new();
    for (key, versions) in &h.reviews {
        if h.review_stream
            .get(key)
            .map(String::as_str)
            .unwrap_or_default()
            != stream
        {
            continue;
        }
        let Some(c) = versions.last() else { continue };
        let id = c.id()?;
        if landed.contains(&id)
            || h.events
                .get(key)
                .is_some_and(|ev| ev.iter().any(|e| e.version == id && e.action == "abandon"))
        {
            continue;
        }
        parents.insert(&c.parent);
        pending.insert(id, c);
    }
    let approvals = h.approvals();
    let mut rows = vec![];
    for (id, tip) in &pending {
        if parents.contains(id) {
            continue;
        }
        let mut current = id;
        let mut count = 0;
        let mut approved = 0;
        while let Some(c) = pending.get(current) {
            count += 1;
            ensure!(count <= pending.len(), "cyclic stack");
            approved += usize::from(approvals.status(c)? != ApprovalStatus::Pending);
            current = &c.parent;
        }
        let state = if *current != head {
            "Restack needed"
        } else if count == approved {
            "Approved"
        } else {
            "Needs review"
        };
        rows.push(format!(
            "{}  {approved}/{count} approved  {state}  {} · {}",
            tip.change,
            tip.author,
            tip.message.lines().next().unwrap_or_default()
        ));
    }
    rows.sort();
    Ok(rows)
}

mod since;
