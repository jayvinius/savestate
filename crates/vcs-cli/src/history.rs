use super::*;
use vcs_dag::{Selection, rebase};

pub fn resolve(l: &Local, id: &str) -> Result<Commit> {
    if let Some(c) = l.pending.tags.get(id) {
        return Ok(c.clone());
    }
    for v in std::iter::once(&l.view)
        .chain(l.pending.branches.values())
        .chain(l.undo.iter().rev().map(|x| &x.1))
    {
        for c in v.stack.iter().rev() {
            if c.change == id || c.id()? == id {
                return Ok(c.clone());
            }
        }
    }
    bail!("unknown local revision {id}")
}

pub fn switch(l: &mut Local, name: &str, create: bool) -> Result<()> {
    pending::name_ok(name)?;
    ensure!(
        l.pending
            .groups
            .values()
            .all(|g| g.files.is_empty() && g.base.is_empty()),
        "capture or shelve staged changes first"
    );
    let active = if l.pending.branch.is_empty() {
        "default"
    } else {
        &l.pending.branch
    }
    .to_string();
    ensure!(active != name, "already on {name}");
    let next = if create {
        ensure!(
            !l.pending.branches.contains_key(name),
            "branch already exists"
        );
        let mut v = l.view.clone();
        v.stack.truncate(v.at + 1);
        // Independent review identities prevent a fork from revising the original stack.
        for i in 1..v.stack.len() {
            v.stack[i].change = vcs_store::random();
            v.stack[i].parent = v.stack[i - 1].id()?;
        }
        v
    } else {
        l.pending.branches.remove(name).context("unknown branch")?
    };
    let old = std::mem::replace(&mut l.view, next);
    l.pending.branches.insert(active.clone(), old);
    l.pending
        .branch_streams
        .insert(active.clone(), l.pending.stream.clone());
    if !create {
        l.pending.stream = l.pending.branch_streams.remove(name).unwrap_or_default();
    }
    l.pending.branch = name.into();
    let log = (
        std::mem::take(&mut l.undo),
        std::mem::take(&mut l.ops),
        std::mem::take(&mut l.frontier),
    );
    l.pending.logs.insert(active.to_string(), log);
    (l.undo, l.ops, l.frontier) = l.pending.logs.remove(name).unwrap_or_default();
    l.pending.redo.clear();
    Ok(())
}

pub fn pick(s: &Store, l: &mut Local, id: &str, revert: bool) -> Result<()> {
    ensure!(
        l.view.at + 1 == l.view.stack.len() && l.view.current().conflicts.is_empty(),
        "select a clean stack tip"
    );
    let source = resolve(l, id)?;
    let parent = resolve(l, &source.parent)?;
    let (base, delta) = if revert {
        (&source, &parent)
    } else {
        (&parent, &source)
    };
    let mut c = Commit::new(
        l.view.current(),
        if revert {
            format!("Revert {}", source.message)
        } else {
            source.message.clone()
        },
    )?;
    c.tree = delta.tree.clone();
    let next = rebase(s, base, l.view.current(), &c)?;
    ensure!(
        next.tree != l.view.current().tree || !next.conflicts.is_empty(),
        "no changes to apply"
    );
    l.view.stack.push(next);
    l.view.at += 1;
    Ok(())
}

pub fn restore_file(
    root: &Path,
    s: &mut Store,
    l: &mut Local,
    linked: Option<&str>,
    path: &str,
    revision: Option<&str>,
) -> Result<()> {
    let dest = safe(root, path)?;
    ensure!(l.view.visible(path), "outside sparse view");
    let source = match revision {
        Some(id) => resolve(l, id)?,
        None => l.view.current().clone(),
    };
    let blob = source.tree.get(path).context("path missing at revision")?;
    hydrate_promised(s, l, &blob.chunks.iter().map(|x| x.0.clone()).collect())?;
    let old = if dest.try_exists()? {
        Some(vcs_worktree::capture(&dest, Some(s))?)
    } else {
        None
    };
    if old.as_ref() == Some(blob) {
        return Ok(());
    }
    let mut backup = Selection::default();
    backup.base.insert(path.into(), blob.clone());
    assign(&mut backup.files, path.into(), old);
    let name = format!("restore-{}", vcs_store::random());
    l.pending.shelves.insert(name.clone(), backup);
    save(s, l, linked)?;
    println!("Previous contents saved to shelf {name}");
    vcs_worktree::restore(s, blob, &dest)
}

pub fn reorder(s: &Store, v: &mut View, change: &str, to: usize) -> Result<()> {
    let from = v
        .stack
        .iter()
        .position(|c| c.change == change)
        .context("unknown change")?;
    ensure!(
        from > 0 && (1..v.stack.len()).contains(&to),
        "positions start at 1"
    );
    let active = v.current().change.clone();
    let mut order: Vec<_> = (0..v.stack.len()).collect();
    order.remove(from);
    order.insert(to, from);
    let mut out = vec![v.stack[0].clone()];
    for i in order.into_iter().skip(1) {
        let next = rebase(s, &v.stack[i - 1], out.last().unwrap(), &v.stack[i])?;
        ensure!(
            next.conflicts.is_empty(),
            "reordering conflicts at {:?}",
            next.conflicts.keys()
        );
        out.push(next);
    }
    ensure!(
        v.stack.last().unwrap().tree == out.last().unwrap().tree,
        "reordering changes the final tree"
    );
    v.at = out
        .iter()
        .position(|c| c.change == active)
        .context("missing active change")?;
    v.stack = out;
    Ok(())
}
