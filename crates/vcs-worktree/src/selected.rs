//! Read only explicit paths. Unrelated (including dirty) files keep the exact
//! blob from the saved parent. Deletion must be explicit too.
use super::*;

pub fn selected(
    root: &Path,
    store: &Store,
    v: &View,
    tracked: &BTreeSet<String>,
    paths: &[String],
) -> Result<Tree> {
    select(root, Some(store), v, tracked, paths)
}

// The preview tree has digest-only entries for non-inline files. Never
// persist it. Confirmation captures full blobs under the repository lock.
pub fn observed_selection(
    root: &Path,
    v: &View,
    tracked: &BTreeSet<String>,
    paths: &[String],
) -> Result<Tree> {
    select(root, None, v, tracked, paths)
}
fn select(
    root: &Path,
    store: Option<&Store>,
    v: &View,
    tracked: &BTreeSet<String>,
    paths: &[String],
) -> Result<Tree> {
    ensure!(!paths.is_empty(), "specify files after --");
    let base = &v.current().tree;
    let rules = ignore::Rules::load(root)?;
    let mut seen = BTreeSet::new();
    let mut edits = Tree::new();
    let mut removed = vec![];
    let mut added = false;
    for k in paths {
        ensure!(seen.insert(valid(k)?), "duplicate path {k}");
        ensure!(v.visible(k), "outside sparse checkout: {k}");
        let path = safe(root, k)?;
        let old = base.lookup(k)?;
        let metadata = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && old.is_some() => {
                removed.push(k.clone());
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("reading {k}")),
        };
        ensure!(metadata.is_file(), "expected a file: {k}");
        if old.is_none() {
            added = true;
            ensure!(
                tracked.contains(k) || !rules.ignored(k),
                "ignored file, run vcs track {k} first"
            );
            ensure!(
                tracked.contains(k) || metadata.len() <= 64 << 20,
                "large new asset: run vcs track {k}"
            );
        }
        let observed = capture(&path, None)?;
        if old.is_some_and(|b| matches_file(b, &observed)) {
            continue;
        }
        let Some(store) = store else {
            edits.insert(k.clone(), observed);
            continue;
        };
        let saved = capture(&path, Some(store))?;
        ensure!(matches_file(&observed, &saved), "concurrent edit {k}");
        edits.insert(k.clone(), saved);
    }
    ensure!(
        !edits.is_empty() || !removed.is_empty(),
        "no changes to record"
    );
    let tree = base.patched(&edits, &removed)?;
    // Only new names can introduce a case alias or a file/directory collision.
    if added {
        validate(&tree)?;
    }
    Ok(tree)
}
