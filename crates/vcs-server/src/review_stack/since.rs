//! Compare patch versions by stable change identity. Looking only at the
//! two tip trees would hide edits cancelled out by later layers.
use super::*;
use std::fmt::Write;

pub(super) fn compare(
    s: &Store,
    h: &Hub,
    main: &Commit,
    q: &Request,
    prior: &ReviewBaseline,
    chain: &[(String, &Commit)],
) -> Result<String> {
    ensure!(prior.layers.len() <= 4096 && prior.layers.last().is_some_and(|p| p.0 == q.key));
    let mut old = Vec::new();
    let mut manifest = Vec::new();
    let mut positions = HashMap::new();
    for (key, n) in &prior.layers {
        ensure!(positions.insert(key, old.len()).is_none());
        ensure!(
            h.review_stream
                .get(key)
                .map(String::as_str)
                .unwrap_or_default()
                == q.stream
        );
        let c = h
            .reviews
            .get(key)
            .and_then(|v| v.get(n.checked_sub(1)?))
            .context("missing review")?;
        old.push(c);
        manifest.push((key, c.id()?, *n as u64));
    }
    ensure!(
        vcs_store::digest(
            "stack-review-v2",
            &encode(&(&q.incarnation, &q.stream, &q.user, &manifest))?
        ) == prior.digest
    );
    let index = h.approvals();
    let parent = |i: usize| -> Result<&Commit> {
        if i > 0 {
            ensure!(old[i].parent == manifest[i - 1].1);
            Ok(old[i - 1])
        } else if old[i].parent == main.id()? {
            Ok(main)
        } else {
            index.parent(old[i])?.context("old base unavailable")
        }
    };
    let mut out = String::new();
    let mut base = main;
    for (i, (id, c)) in chain.iter().enumerate() {
        let mut detail = String::new();
        if let Some(j) = positions.remove(&c.change) {
            let previous = old[j];
            if i != j {
                writeln!(detail, "Moved from layer {}", j + 1)?;
            }
            if previous.message != c.message {
                writeln!(detail, "Previous message: {}", previous.message)?;
            }
            if previous.author != c.author {
                writeln!(detail, "Author: {} → {}", previous.author, c.author)?;
            }
            if &manifest[j].1 != id {
                let before = parent(j)?;
                let mut paths = changes(&before.tree, &previous.tree);
                paths.extend(changes(&base.tree, &c.tree));
                for k in paths {
                    let (a, b) = (before.tree.lookup(&k)?, base.tree.lookup(&k)?);
                    let (x, y) = (previous.tree.lookup(&k)?, c.tree.lookup(&k)?);
                    if a != b {
                        writeln!(detail, "Parent changed on {k}. Parent difference:")?;
                        detail.push_str(&vcs_dag::patch(s, &k, a, b)?);
                        if x == y {
                            writeln!(detail, "Layer result unchanged.")?;
                        } else {
                            writeln!(detail, "Layer result difference:")?;
                        }
                    }
                    if x != y {
                        detail.push_str(&vcs_dag::patch(s, &k, x, y)?);
                    }
                    ensure!(out.len() + detail.len() <= 16 << 20);
                }
            }
        } else {
            writeln!(detail, "New layer")?;
            for k in changes(&base.tree, &c.tree) {
                detail.push_str(&vcs_dag::patch(
                    s,
                    &k,
                    base.tree.lookup(&k)?,
                    c.tree.lookup(&k)?,
                )?);
                ensure!(out.len() + detail.len() <= 16 << 20);
            }
        }
        if !detail.is_empty() {
            writeln!(
                out,
                "Layer {} · {} · {}\n{detail}",
                i + 1,
                c.message,
                c.author
            )?;
        }
        ensure!(out.len() <= 16 << 20);
        base = c;
    }
    for (i, c) in old.iter().enumerate() {
        if positions.contains_key(&c.change) {
            writeln!(
                out,
                "No longer in stack · layer {} · {}\nPrevious patch:",
                i + 1,
                c.message
            )?;
            let before = parent(i)?;
            for k in changes(&before.tree, &c.tree) {
                out.push_str(&vcs_dag::patch(
                    s,
                    &k,
                    before.tree.lookup(&k)?,
                    c.tree.lookup(&k)?,
                )?);
                ensure!(out.len() <= 16 << 20);
            }
        }
    }
    if out.is_empty() {
        out.push_str("No layer patch or description changes since your previous review.");
    }
    Ok(out)
}
