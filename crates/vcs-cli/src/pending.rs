use super::*;
use diffy::{DiffOptions, Line};
use serde_json::json;
use vcs_dag::{Blob, Tree, rebase};
use vcs_worktree::{capture as capture_file, validate};

pub fn name_ok(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && !name.chars().any(char::is_control) && name.len() <= 128,
        "invalid changelist name"
    );
    Ok(())
}

fn read(root: &Path, s: &Store, path: &str) -> Result<Option<Blob>> {
    let p = safe(root, path)?;
    if !p.try_exists()? {
        return Ok(None);
    }
    Ok(Some(capture_file(&p, Some(s))?))
}

pub fn list(root: &Path, s: &Store, l: &Local) -> Result<()> {
    let disk = scan(root, s, &l.view, &l.tracked, false)?;
    let current = &l.view.current().tree;
    let loose = changes(current, &disk);
    println!(
        "{}",
        vcs_worktree::pending_json(&l.view, &l.pending, &disk, loose)
    );
    Ok(())
}

// An index alone could select different lines after an editor autosave.
fn select(s: &Store, base: &Blob, disk: &Blob, spec: Option<&str>) -> Result<Option<Blob>> {
    ensure!(
        base.size().max(disk.size()) <= 4 << 20,
        "use whole-file staging above 4 MiB"
    );
    let old = String::from_utf8(base.load(s)?)?;
    let new = String::from_utf8(disk.load(s)?)?;
    ensure!(!old.contains('\0') && !new.contains('\0'), "binary file");
    let patch = DiffOptions::new()
        .set_context_len(0)
        .create_patch(&old, &new);
    let token = format!("{}-{}", base.id, disk.id);
    let mut picks = BTreeSet::new();
    if let Some(arg) = spec {
        let (version, ids) = arg.split_once(':').context("expected TOKEN:1,2")?;
        ensure!(version == token, "file changed, refresh hunks");
        for id in ids.split(',') {
            let n = id.parse::<usize>()?;
            ensure!(n > 0 && n <= patch.hunks().len(), "unknown hunk");
            picks.insert(n);
        }
    }
    let lines: Vec<_> = old.split_inclusive('\n').collect();
    let mut pos = 0;
    let mut result = String::new();
    let mut rows = vec![];
    for (i, h) in patch.hunks().iter().enumerate() {
        let range = h.old_range();
        let start = if range.is_empty() {
            range.start()
        } else {
            range.start() - 1
        };
        let mut display = format!("@@ -{} +{} @@\n", range, h.new_range());
        let mut replace = String::new();
        for line in h.lines() {
            match line {
                Line::Delete(t) => display.push_str(&format!("-{t}")),
                Line::Insert(t) => {
                    display.push_str(&format!("+{t}"));
                    replace.push_str(t)
                }
                Line::Context(t) => {
                    display.push_str(&format!(" {t}"));
                    replace.push_str(t)
                }
            }
        }
        rows.push(display);
        if picks.contains(&(i + 1)) {
            result.extend(lines[pos..start].iter().copied());
            result.push_str(&replace);
            pos = start + range.len();
        }
    }
    if spec.is_none() {
        println!("{}", json!({"token":token,"hunks":rows}));
        return Ok(None);
    }
    result.extend(lines[pos..].iter().copied());
    let mut b = Blob::save(s, result.as_bytes())?;
    b.executable = base.executable;
    Ok(Some(b))
}

pub fn stage(root: &Path, s: &Store, l: &mut Local, args: &[String]) -> Result<()> {
    let [cmd, rest @ ..] = args else {
        bail!("missing command")
    };
    let (name, paths) = if cmd == "stage" {
        let (name, paths) = rest.split_first().context("missing changelist")?;
        name_ok(name)?;
        (name.as_str(), paths)
    } else {
        ("", rest)
    };
    let (paths, spec) = if paths.first().is_some_and(|p| p == "--hunks") {
        ensure!(paths.len() == 3, "stage NAME --hunks TOKEN:1,2 FILE");
        (&paths[2..], Some(paths[1].as_str()))
    } else {
        (paths, None)
    };
    ensure!(!paths.is_empty(), "specify a path");
    let mut expanded: BTreeSet<_> = paths.iter().cloned().collect();
    if spec.is_none() && cmd != "hunks" {
        for path in paths {
            for companion in assets::companions(path) {
                if cmd == "unstage"
                    || (l.view.visible(&companion)
                        && l.view.current().tree.get(&companion)
                            != read(root, s, &companion)?.as_ref())
                {
                    expanded.insert(companion);
                }
            }
        }
    }
    for path in &expanded {
        safe(root, path)?;
        ensure!(
            l.view.visible(path) && !l.view.current().conflicts.contains_key(path),
            "hidden or conflicted path"
        );
        let base = l.view.current().tree.get(path).cloned();
        let mut value = None;
        if cmd != "unstage" {
            value = read(root, s, path)?;
            ensure!(base != value, "no changes in {path}");
            if spec.is_some() || cmd == "hunks" {
                value = select(
                    s,
                    base.as_ref().context("stage new files whole")?,
                    value.as_ref().context("stage deletions whole")?,
                    spec,
                )?;
                if cmd == "hunks" {
                    continue;
                }
            }
        }
        for g in l.pending.groups.values_mut() {
            g.base.remove(path);
            g.files.remove(path);
        }
        if cmd == "stage" {
            let g = l.pending.groups.entry(name.into()).or_default();
            assign(&mut g.base, path.clone(), base);
            assign(&mut g.files, path.clone(), value);
        }
    }
    Ok(())
}

pub fn capture(l: &mut Local, name: &str) -> Result<()> {
    let g = l
        .pending
        .groups
        .remove(name)
        .context("unknown changelist")?;
    let keys = changes(&g.base, &g.files);
    ensure!(!keys.is_empty(), "empty changelist");
    ensure!(
        l.view.at + 1 == l.view.stack.len() && l.view.current().conflicts.is_empty(),
        "select a conflict-free stack tip"
    );
    let mut c = Commit::new(l.view.current(), name.into())?;
    for k in keys {
        ensure!(
            l.view.visible(&k) && g.base.get(&k) == c.tree.get(&k),
            "stale selection for {k}, stage again"
        );
        assign(&mut c.tree, k.clone(), g.files.get(&k).cloned());
    }
    validate(&c.tree)?;
    let at = l.view.at;
    if l.view.current().tree == l.view.stack[at - 1].tree {
        c.parent = l.view.stack[at - 1].id()?;
        l.view.stack[at] = c;
    } else {
        l.view.stack.push(c);
        l.view.at += 1;
    }
    println!("{}", l.view.current().change);
    Ok(())
}

pub fn shelf(
    root: &Path,
    s: &mut Store,
    l: &mut Local,
    linked: Option<&str>,
    name: &str,
    restore: bool,
) -> Result<()> {
    let g = if restore {
        l.pending
            .shelves
            .get(name)
            .context("unknown shelf")?
            .clone()
    } else {
        ensure!(
            !l.pending.shelves.contains_key(name),
            "shelf already exists"
        );
        l.pending
            .groups
            .get(name)
            .context("unknown changelist")?
            .clone()
    };
    let keys = changes(&g.base, &g.files);
    ensure!(!keys.is_empty(), "empty changelist");
    let mut disk = Commit::default();
    for k in keys {
        ensure!(
            l.view.visible(&k) && !l.view.current().conflicts.contains_key(&k),
            "hidden or conflicted path"
        );
        if !restore {
            ensure!(
                l.view.current().tree.get(&k) == g.base.get(&k),
                "selection is stale"
            )
        }
        if let Some(blob) = read(root, s, &k)? {
            disk.tree.insert(k, blob);
        }
    }
    let (from, to) = if restore {
        (&g.base, &g.files)
    } else {
        (&g.files, &g.base)
    };
    let side = |tree: &Tree| Commit {
        tree: tree.clone(),
        ..Default::default()
    };
    let merged = rebase(s, &side(from), &disk, &side(to))?;
    ensure!(
        merged.conflicts.is_empty(),
        "overlapping edits: {:?}",
        merged.conflicts.keys()
    );
    let mut before = View::init()?;
    *before.edit() = disk;
    let mut after = before.clone();
    *after.edit() = merged;
    if !restore {
        // Make the backup durable before touching any workspace file.
        l.pending.shelves.insert(name.into(), g);
        save(s, l, linked)?;
    }
    vcs_worktree::transition(root, s, &before, &after, &mut l.pending.transaction)?;
    if !restore {
        l.pending.groups.remove(name);
    }
    Ok(())
}

pub fn version(l: &Local, name: &str) -> Result<String> {
    let g = l.pending.groups.get(name).context("unknown changelist")?;
    Ok(vcs_store::digest(
        "selection",
        &vcs_store::encode(&(name, g))?,
    ))
}
