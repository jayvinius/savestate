mod selected;
pub use selected::{observed_selection, selected};
mod ignore;
mod index;
mod recovery;
use anyhow::{Context, Result, ensure};
pub use recovery::recover;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use vcs_dag::{Blob, Tree, View, changes};
use vcs_store::{Store, atomic};
use walkdir::WalkDir;
pub fn valid(k: &str) -> Result<String> {
    ensure!(k.split('/').count() <= 128, "path too deep");
    let key = vcs_core::canonical_path(k)?;
    for p in key.split('/') {
        let stem = p.split('.').next().unwrap();
        ensure!(
            !matches!(p, ".vcs" | ".git" | ".godot" | ".vcs-sync-sentinel")
                && !p.ends_with([' ', '.'])
                && !p.contains(['<', '>', '|', '?', '*', '"'])
                && !p.chars().any(char::is_control)
                && !matches!(stem, "con" | "prn" | "aux" | "nul")
                && !(stem.len() == 4
                    && (stem.starts_with("com") || stem.starts_with("lpt"))
                    && stem.as_bytes()[3].is_ascii_digit()),
            "unsafe path {k}"
        );
    }
    Ok(key)
}
pub fn validate(t: &Tree) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut dirs = BTreeMap::new();
    for k in t.keys() {
        let key = valid(k)?;
        ensure!(seen.insert(key.clone()), "aliased path {k}");
        for (i, _) in k.match_indices('/') {
            let d = &k[..i];
            let f = valid(d)?;
            ensure!(
                dirs.insert(f, d).is_none_or(|old| old == d),
                "aliased directory"
            )
        }
    }
    ensure!(
        dirs.keys().all(|k| !seen.contains(k)),
        "file/directory collision"
    );
    Ok(())
}
pub fn safe(root: &Path, k: &str) -> Result<PathBuf> {
    valid(k)?;
    let mut p = root.to_owned();
    for part in k.split('/') {
        p.push(part);
        match p.symlink_metadata() {
            Ok(m) => ensure!(!m.is_symlink(), "symlink at {}", p.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(p)
}
pub fn stable(p: &Path) -> Result<Vec<u8>> {
    let m = p.symlink_metadata()?;
    ensure!(m.is_file(), "expected regular file");
    let b = fs::read(p)?;
    let after = p.symlink_metadata()?;
    ensure!(
        after.is_file()
            && m.len() == b.len() as u64
            && m.len() == after.len()
            && m.modified()? == after.modified()?,
        "concurrent edit {}",
        p.display()
    );
    Ok(b)
}
pub fn capture(path: &Path, store: Option<&Store>) -> Result<Blob> {
    let m = path.symlink_metadata()?;
    ensure!(m.is_file(), "expected regular file");
    let file = fs::File::open(path)?;
    let blob = Blob::stream(store, &file)?;
    #[cfg(unix)]
    let blob = {
        use std::os::unix::fs::PermissionsExt;
        let mut blob = blob;
        blob.executable = m.permissions().mode() & 0o111 != 0;
        blob
    };
    let after = path.symlink_metadata()?;
    ensure!(
        after.is_file() && m.len() == after.len() && m.modified()? == after.modified()?,
        "concurrent edit {}",
        path.display()
    );
    Ok(blob)
}
fn mode(path: &Path, executable: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = path.metadata()?.permissions();
        p.set_mode((p.mode() & 0o666) | if executable { 0o100 } else { 0 });
        fs::set_permissions(path, p)?;
    }
    #[cfg(not(unix))]
    let _ = (path, executable);
    Ok(())
}
fn matches_file(a: &Blob, b: &Blob) -> bool {
    a.id == b.id && (!cfg!(unix) || a.executable == b.executable)
}
pub fn restore(s: &Store, b: &Blob, path: &Path) -> Result<()> {
    let dir = path.parent().context("missing parent")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    b.write_to(s, &mut tmp)?;
    mode(tmp.path(), b.executable)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    vcs_store::sync(dir)
}
pub fn scan(
    root: &Path,
    s: &Store,
    v: &View,
    tracked: &BTreeSet<String>,
    save: bool,
) -> Result<Tree> {
    let rules = ignore::Rules::load(root)?;
    let cache = root.join(".vcs/stat-index");
    let mut entries = index::load(&cache);
    let mut changed = false;
    let mut excluded = None;
    let mut t: Tree = if v.sparse.is_empty() {
        Tree::new()
    } else {
        v.current()
            .tree
            .iter()
            .filter(|(k, _)| !v.visible(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    for e in WalkDir::new(root).into_iter().filter_entry(|e| {
        !matches!(
            e.file_name().to_str(),
            Some(".vcs" | ".git" | ".godot" | ".vcs-sync-sentinel")
        )
    }) {
        let e = e?;
        if e.file_type().is_dir() {
            continue;
        }
        let k = e
            .path()
            .strip_prefix(root)?
            .to_str()
            .context("non utf8 path")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        if !v.current().tree.contains_key(&k) && !tracked.contains(&k) && rules.ignored(&k) {
            continue;
        }
        valid(&k)?;
        if !v.visible(&k) {
            if save && excluded.is_none() {
                excluded = Some(k);
            }
            continue;
        }
        let old = v.current().tree.get(&k);
        if save && old.is_none() && e.metadata()?.len() > 64 << 20 && !tracked.contains(&k) {
            anyhow::bail!("large new asset: run vcs track {k}")
        }
        let stamp = index::stamp(&e.metadata()?);
        if let (Some(key), Some(existing), Some((prior, id, mode))) = (stamp, old, entries.get(&k))
        {
            if key == *prior && *id == existing.id && *mode == existing.executable {
                t.insert(k, existing.clone());
                continue;
            }
        }
        let observed = capture(e.path(), None)?;
        let blob = if let Some(existing) = old.filter(|x| matches_file(x, &observed)) {
            existing.clone()
        } else if save {
            let saved = capture(e.path(), Some(s))?;
            ensure!(matches_file(&saved, &observed), "concurrent edit {k}");
            saved
        } else {
            observed
        };
        if let Some(key) = stamp {
            if index::stamp(&e.metadata()?) == stamp {
                entries.insert(k.clone(), (key, blob.id.clone(), blob.executable));
                changed = true;
            }
        }
        t.insert(k, blob);
    }
    if let Some(path) = excluded {
        eprintln!(
            "Warning: sparse checkout excluded files from this snapshot, including {path:?}. Check vcs sparse list before submitting."
        );
    }
    validate(&t)?;
    if changed {
        index::save(&cache, &entries)?;
    }
    if save { t.partition() } else { Ok(t) }
}
pub fn materialize(s: &Store, b: &Blob, dest: &Path) -> Result<()> {
    // An inline blob already lives in the metadata. A cache copy would
    // duplicate every tiny script and material during a cold checkout.
    if b.chunks.is_empty() {
        fs::create_dir_all(dest.parent().context("missing parent")?)?;
        let mut file = fs::File::create_new(dest)?;
        b.write_to(s, &mut file)?;
        return mode(dest, b.executable);
    }
    let cache = s.root.join("cache");
    fs::create_dir_all(&cache)?;
    vcs_store::hash(&b.id)?;
    let p = cache.join(&b.id);
    if !p.exists() || capture(&p, None)?.id != b.id {
        restore(s, b, &p)?
    }
    fs::create_dir_all(dest.parent().unwrap())?;
    reflink_copy::reflink_or_copy(p, dest)?;
    mode(dest, b.executable)?;
    Ok(())
}
// All files in a batch are created in a single private staging directory.
// Wait for each write before publishing the intent or renaming a staged file.
fn flush_files(files: &[PathBuf]) -> Result<()> {
    #[cfg(target_os = "macos")]
    if files.len() > 1 {
        use std::os::fd::AsRawFd;
        // fsync submits each file's data. F_FULLFSYNC then asks the drive
        // to flush its entire write cache. Use a separate barrier for each
        // device, even if a future caller supplies paths across volumes.
        use std::os::unix::fs::MetadataExt;
        let mut devices = BTreeMap::new();
        for path in files {
            let file = fs::File::open(path)?;
            // SAFETY: the descriptor stays open for this synchronous call.
            if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            devices.entry(file.metadata()?.dev()).or_insert(file);
        }
        for file in devices.values() {
            // SAFETY: F_FULLFSYNC takes no third argument. The file owns fd.
            if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } != 0 {
                let err = std::io::Error::last_os_error();
                if !matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
                    return Err(err.into());
                }
                // Unsupported filesystem. Retain the standard per-file path.
                return flush_individually(files);
            }
        }
        return Ok(());
    }
    flush_individually(files)
}
fn flush_individually(files: &[PathBuf]) -> Result<()> {
    for path in files {
        fs::File::open(path)?.sync_all()?;
    }
    Ok(())
}
pub fn checkout(root: &Path, s: &Store, before: &View, after: &View) -> Result<()> {
    apply(root, s, before, after, None)
}
pub fn transition(
    root: &Path,
    s: &Store,
    before: &View,
    after: &View,
    tx: &mut String,
) -> Result<()> {
    apply(root, s, before, after, Some(tx))
}
fn apply(
    root: &Path,
    s: &Store,
    before: &View,
    after: &View,
    tx: Option<&mut String>,
) -> Result<()> {
    let projected = |v: &View| {
        let mut t = v.current().tree.clone();
        if !v.sparse.is_empty() {
            t.retain(|k, _| v.visible(k));
        }
        t
    };
    let a = projected(before);
    let b = projected(after);
    validate(&b)?;
    let tmp = tempfile::tempdir_in(root.join(".vcs"))?;
    let delta = changes(&a, &b);
    let mut need = 0u64;
    for k in &delta {
        if let Some(blob) = b.get(k) {
            need = need.saturating_add(blob.size());
            if !blob.chunks.is_empty() && !s.root.join("cache").join(&blob.id).exists() {
                need = need.saturating_add(blob.size())
            }
        }
        if tx.is_some() {
            need = need.saturating_add(a.get(k).map_or(0, Blob::size));
        }
    }
    if need > 0 {
        let free = fs2::available_space(root)?;
        ensure!(
            need.saturating_add(16 << 20) <= free,
            "insufficient checkout space: {need} bytes plus reserve required, {free} available"
        );
    }
    let mut staged = vec![];
    for k in &delta {
        let dest = safe(root, k)?;
        if let Some(blob) = b.get(k) {
            let path = tmp.path().join(k);
            materialize(s, blob, &path)?;
            staged.push(path);
        }
        guard(&dest, a.get(k))?;
    }
    flush_files(&staged)?;
    #[cfg(test)]
    recovery::interrupt("staged");
    if let Some(tx) = tx.filter(|_| !delta.is_empty()) {
        *tx = recovery::prepare(root, &a, &b, &delta)?;
    }
    #[cfg(test)]
    recovery::interrupt("intent");
    let mut dirs = BTreeSet::new();
    for k in delta {
        let p = safe(root, &k)?;
        guard(&p, a.get(&k))?;
        if b.contains_key(&k) {
            fs::create_dir_all(p.parent().unwrap())?;
            let temp = tmp.path().join(&k);
            fs::rename(temp, &p)?
        } else {
            fs::remove_file(&p)?
        }
        #[cfg(test)]
        if k == "world/b.gd" {
            recovery::interrupt("partial");
        }
        for dir in p.ancestors().skip(1) {
            if !dirs.insert(dir.to_owned()) || dir == root {
                break;
            }
        }
    }
    // No journal commit is possible until all affected directories and
    // ancestors have reached disk. Flush children before their parents.
    for dir in dirs.into_iter().rev() {
        vcs_store::sync(&dir)?;
    }
    #[cfg(test)]
    recovery::interrupt("published");
    for (k, sides) in &after.current().conflicts {
        valid(k)?;
        for (name, blob) in ["base", "ours", "theirs"].iter().zip(sides) {
            if let Some(blob) = blob {
                let p = s
                    .root
                    .join("conflicts")
                    .join(&after.current().change)
                    .join(name)
                    .join(k);
                restore(s, blob, &p)?
            }
        }
    }
    Ok(())
}
fn guard(p: &Path, expected: Option<&Blob>) -> Result<()> {
    if let Some(x) = expected {
        ensure!(
            matches_file(&capture(p, None)?, x),
            "dirty file {}",
            p.display()
        )
    } else {
        ensure!(!p.try_exists()?, "would overwrite {}", p.display())
    }
    Ok(())
}
// Status is the only reader of the watcher cache. Snapshot and checkout
// always validate the actual files even if a native event was lost.
pub fn cached_status(root: &Path, pending: bool) -> Option<String> {
    let dir = root.join(".vcs");
    let generation = fs::read(dir.join("control.clean")).ok()?;
    let sentinel = root.join(".vcs-sync-sentinel");
    if !sentinel.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let request = tempfile::Builder::new()
        .prefix(if pending {
            "sync-pending-"
        } else {
            "sync-status-"
        })
        .tempfile_in(&sentinel)
        .ok()?;
    let result = dir.join(request.path().file_name()?);
    for attempt in 0..15000 {
        if attempt == 160 && !result.with_extension("pending").exists() {
            return None;
        }
        if let Ok(text) = fs::read_to_string(&result) {
            let _ = fs::remove_file(&result);
            if generation == fs::read(dir.join("control.clean")).ok()? {
                return Some(text);
            }
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    None
}
struct StatusCache {
    pending: vcs_dag::Pending,
    disk: Tree,
    tracked: BTreeSet<String>,
    view: View,
    marks: BTreeMap<String, char>,
    epoch: Vec<u8>,
}
impl StatusCache {
    fn refresh(root: &Path) -> Result<Self> {
        let s = Store::inspect(&root.join(".vcs"))?;
        let l = vcs_dag::Local::load(&s)?;
        let tree = &l.view.current().tree;
        let t = scan(root, &s, &l.view, &l.tracked, false)?;
        let mut marks = BTreeMap::new();
        for k in changes(tree, &t) {
            marks.insert(
                k.clone(),
                if !tree.contains_key(&k) {
                    'A'
                } else if !t.contains_key(&k) {
                    'D'
                } else {
                    'M'
                },
            );
        }
        s.clean()?;
        Ok(Self {
            pending: l.pending,
            disk: t,
            tracked: l.tracked,
            view: l.view,
            marks,
            epoch: s.head.hash.0.to_vec(),
        })
    }
    fn update(&mut self, root: &Path, paths: &BTreeSet<PathBuf>) -> Result<()> {
        let rules = ignore::Rules::load(root)?;
        for path in paths {
            let k = path
                .strip_prefix(root)?
                .to_str()
                .context("path encoding")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            valid(&k)?;
            ensure!(k != ".vcsignore", "rescan ignore rules");
            if !self.view.visible(&k)
                || (!self.view.current().tree.contains_key(&k)
                    && !self.tracked.contains(&k)
                    && rules.ignored(&k))
            {
                continue;
            }
            let old = self.view.current().tree.get(&k);
            match path.symlink_metadata() {
                Ok(m) if m.is_file() => {
                    let observed = capture(path, None)?;
                    self.disk.insert(k.clone(), observed.clone());
                    if old.is_some_and(|b| matches_file(b, &observed)) {
                        self.marks.remove(&k);
                    } else {
                        self.marks.insert(k, if old.is_none() { 'A' } else { 'M' });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && old.is_some() => {
                    self.disk.remove(&k);
                    self.marks.insert(k, 'D');
                }
                _ => anyhow::bail!("directory or unknown event"),
            }
        }
        Ok(())
    }
    fn text(&self) -> String {
        let mut text = String::new();
        for (k, mark) in &self.marks {
            text.push_str(&format!("{mark} {k}\n"));
        }
        for k in self.view.current().conflicts.keys() {
            text.push_str(&format!("U {k}\n"))
        }
        text
    }
}
pub fn watch(root: &Path) -> Result<()> {
    use notify::{RecursiveMode, Watcher};
    let sentinel = root.join(".vcs-sync-sentinel");
    fs::create_dir_all(&sentinel)?;
    ensure!(sentinel.symlink_metadata()?.is_dir());
    let dir = root.join(".vcs");
    let lock = fs::File::create(dir.join("agent.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock).context("agent already active")?;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut w = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let _ = tx.send(event);
    })?;
    w.watch(root, RecursiveMode::Recursive)?;
    let mut cached = StatusCache::refresh(root)?;
    let mut paths = BTreeSet::new();
    let mut dirty = false;
    println!("watch ready");
    for event in rx {
        let event = match event {
            Ok(e) if !e.need_rescan() && !e.paths.is_empty() => e,
            _ => {
                dirty = true;
                continue;
            }
        };
        let mut requests = vec![];
        for path in event.paths {
            if path.starts_with(&dir) || path.starts_with(root.join(".godot")) {
                continue;
            }
            if path.starts_with(&sentinel) {
                if path.parent() == Some(&sentinel)
                    && path
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("sync-"))
                    && path.exists()
                {
                    requests.push(path)
                }
            } else {
                paths.insert(path);
            }
        }
        if requests.is_empty() {
            continue;
        }
        for req in &requests {
            atomic(
                &dir.join(req.file_name().unwrap()).with_extension("pending"),
                b"",
            )?
        }
        if dirty
            || fs::read(dir.join("control.clean")).ok().as_ref() != Some(&cached.epoch)
            || cached.update(root, &paths).is_err()
        {
            match StatusCache::refresh(root) {
                Ok(v) => {
                    cached = v;
                    dirty = false
                }
                Err(_) => dirty = true,
            }
        }
        paths.clear();
        for req in requests {
            let p = dir.join(req.file_name().unwrap());
            if req.exists() && !dirty {
                let text = if req
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("sync-pending-")
                {
                    pending_json(
                        &cached.view,
                        &cached.pending,
                        &cached.disk,
                        cached.marks.keys().cloned().collect(),
                    )
                } else {
                    cached.text()
                };
                atomic(&p, text.as_bytes())?
            }
            let _ = fs::remove_file(p.with_extension("pending"));
        }
    }
    Ok(())
}

pub fn pending_json(
    view: &View,
    pending: &vcs_dag::Pending,
    disk: &Tree,
    mut loose: BTreeSet<String>,
) -> String {
    use serde_json::json;
    let current = &view.current().tree;
    let mut groups = std::collections::BTreeMap::new();
    for (name, g) in &pending.groups {
        let mut rows = vec![];
        for k in changes(&g.base, &g.files) {
            let stale = g.base.get(&k) != current.get(&k);
            let extra = g.files.get(&k).map(|x| &x.id) != disk.get(&k).map(|x| &x.id);
            if !extra {
                loose.remove(&k);
            }
            rows.push(json!({"path":k,"stale":stale,"extra":extra}));
        }
        groups.insert(name, rows);
    }
    json!({"groups":groups,"unassigned":loose,"shelves":pending.shelves.keys().collect::<Vec<_>>() }).to_string()
}

#[test]
fn low_space_refuses_before_writing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let store = Store::open(&root.join(".vcs"))?;
    let before = View::init()?;
    let mut after = before.clone();
    let mut placeholder = Blob::preview(b"")?;
    placeholder.chunks.push((placeholder.id.clone(), u64::MAX));
    after
        .edit()
        .tree
        .insert("oversized.tiff".into(), placeholder);
    let mut tx = String::new();
    let err = transition(root, &store, &before, &after, &mut tx).unwrap_err();
    assert!(err.to_string().contains("insufficient checkout space"));
    assert!(
        tx.is_empty()
            && !root.join("oversized.tiff").exists()
            && !root.join(".vcs/checkout.intent").exists()
    );
    Ok(())
}
