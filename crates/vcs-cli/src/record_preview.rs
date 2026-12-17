//! Bind the preview to the saved tip and exact selected disk versions. Changes
//! elsewhere in the working tree do not invalidate a review of these files.
use super::*;
use vcs_dag::{Blob, Tree};

pub fn token(s: &Store, l: &Local, base: &View, tree: &Tree, paths: &[String]) -> Result<String> {
    let mut files = vec![];
    for k in paths {
        for (name, g) in &l.pending.groups {
            ensure!(
                !g.base.contains_key(k) && !g.files.contains_key(k),
                "{k} is staged in {name}. Capture that changelist or unstage the file first"
            );
        }
        let file = tree.lookup(k)?.map(|b| (&b.id, b.executable));
        files.push((k, file));
    }
    Ok(vcs_store::digest(
        "record-preview-v1",
        &vcs_store::encode(&(
            s.incarnation,
            &l.pending.stream,
            base.current().id()?,
            base.at,
            files,
        ))?,
    ))
}

pub fn show(root: &Path, s: &Store, l: &Local, paths: &[String]) -> Result<()> {
    ensure!(
        l.view.at + 1 == l.view.stack.len() && l.view.current().conflicts.is_empty(),
        "select a conflict-free stack tip"
    );
    let tree = vcs_worktree::observed_selection(root, &l.view, &l.tracked, paths)?;
    let digest = token(s, l, &l.view, &tree, paths)?;
    let mut patch = String::new();
    for k in paths {
        let old = l.view.current().tree.lookup(k)?;
        let new = tree.lookup(k)?;
        if old == new {
            continue;
        }
        if let Some(blob) = new {
            let path = safe(root, k)?;
            let size = path.metadata()?.len();
            if size > 4 << 20 {
                patch.push_str(&format!(
                    "diff {k}\nLarge file: {} -> {size} bytes, digest {}\n",
                    old.map_or(0, Blob::size),
                    blob.id
                ));
            } else {
                let b = vcs_worktree::stable(&path)?;
                let mut preview = Blob::preview(&b)?;
                ensure!(blob.id == preview.id, "concurrent edit {k}");
                preview.executable = blob.executable;
                patch.push_str(&vcs_dag::preview_patch(s, k, old, Some(&preview), Some(b))?);
            }
        } else {
            patch.push_str(&vcs_dag::patch(s, k, old, None)?);
        }
        ensure!(
            patch.len() <= 16 << 20,
            "preview over 16 MiB, select fewer files"
        );
    }
    println!(
        "{}",
        serde_json::json!({"digest":digest,"patch":patch,"paths":paths})
    );
    Ok(())
}
