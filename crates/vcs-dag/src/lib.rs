mod godot;
mod objects;
mod pages;
mod record;
mod stream;
use anyhow::{Context, Result, ensure};
pub use objects::tree_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vcs_core::{Value, domain};
use vcs_store::{Store, digest, encode, hash, random};
mod tree;
pub use tree::Tree;
pub type Id = String;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    #[serde(default)]
    pub executable: bool,
    pub id: Id,
    pub inline: Vec<u8>,
    pub chunks: Vec<(Id, u64)>,
    pub manifest: Id,
}
pub fn prolly(entries: &[(Id, u64)]) -> Result<Id> {
    let mut layer = entries.to_vec();
    let mut level = 0u8;
    if layer.is_empty() {
        return Ok(String::new());
    }
    loop {
        let mut nodes = vec![];
        let mut block = vec![];
        let mut total = 0u64;
        for (i, (id, n)) in layer.iter().enumerate() {
            let raw = hash(id)?.0;
            total = total.checked_add(*n).context("overflow")?;
            block.push(Value::Array(vec![Value::Bytes(raw.to_vec()), (*n).into()]));
            if block.len() == 1024 || (block.len() >= 32 && raw[0] == 0) || i + 1 == layer.len() {
                let node = Value::Map(vec![
                    (0.into(), level.into()),
                    (1.into(), Value::Array(std::mem::take(&mut block))),
                ]);
                nodes.push((digest(domain::MANIFEST, &vcs_core::encode(node)?), total));
                total = 0;
            }
        }
        if nodes.len() == 1 {
            return Ok(nodes.remove(0).0);
        }
        layer = nodes;
        level += 1;
    }
}
impl Blob {
    pub fn size(&self) -> u64 {
        self.chunks
            .iter()
            .fold(self.inline.len() as u64, |a, x| a.saturating_add(x.1))
    }
    pub fn preview(b: &[u8]) -> Result<Self> {
        Self::from_bytes(None, b)
    }
    pub fn save(s: &Store, b: &[u8]) -> Result<Self> {
        Self::from_bytes(Some(s), b)
    }
    fn from_bytes(s: Option<&Store>, b: &[u8]) -> Result<Self> {
        let mut out = Self {
            executable: false,
            id: digest("vcs.file", b),
            inline: vec![],
            chunks: vec![],
            manifest: String::new(),
        };
        if b.len() <= 512 {
            out.inline = b.to_vec()
        } else {
            out.chunks = if let Some(s) = s {
                s.ingest(b)?
            } else {
                vcs_chunk::chunks(b)
                    .into_iter()
                    .map(|(r, h)| (h.to_string(), r.len() as u64))
                    .collect()
            };
            if out.chunks.len() > 1 {
                out.manifest = prolly(&out.chunks)?
            }
        }
        Ok(out)
    }
    pub fn load(&self, s: &Store) -> Result<Vec<u8>> {
        ensure!(self.inline.len() <= 512 && (self.chunks.is_empty() || self.inline.is_empty()));
        let mut b = if self.chunks.is_empty() {
            self.inline.clone()
        } else {
            s.read(&self.chunks)?
        };
        ensure!(digest("vcs.file", &b) == self.id, "file digest mismatch");
        ensure!(
            self.manifest
                == if self.chunks.len() > 1 {
                    prolly(&self.chunks)?
                } else {
                    String::new()
                }
        );
        Ok(std::mem::take(&mut b))
    }
}
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Commit {
    pub change: Id,
    pub parent: Id,
    pub message: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub created_ms: i64,
    #[serde(with = "pages")]
    pub tree: Tree,
    pub conflicts: BTreeMap<String, [Option<Blob>; 3]>,
}
impl Commit {
    pub fn id(&self) -> Result<Id> {
        Ok(digest(domain::COMMIT, &self.canonical()?))
    }
    pub fn new(parent: &Commit, message: String) -> Result<Self> {
        Ok(Self {
            change: random(),
            author: std::env::var("STACK_USER").unwrap_or_else(|_| "local".into()),
            created_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
            parent: parent.id()?,
            message,
            tree: parent.tree.clone(),
            ..Default::default()
        })
    }
    pub fn live(&self, set: &mut BTreeSet<Id>) {
        for b in self
            .tree
            .values()
            .chain(self.conflicts.values().flatten().flatten())
        {
            set.extend(b.chunks.iter().map(|x| x.0.clone()))
        }
    }
}
pub fn changes(a: &Tree, b: &Tree) -> BTreeSet<String> {
    if a.shared(b) {
        return BTreeSet::new();
    }
    if let (Some(left), Some(right)) = (a.parts(), b.parts()) {
        let mut out = BTreeSet::new();
        let empty = Tree::new();
        for dir in left
            .keys()
            .chain(right.keys().filter(|d| !left.contains_key(*d)))
        {
            let before = left.get(dir).unwrap_or(&empty);
            let after = right.get(dir).unwrap_or(&empty);
            if before.hash_cache().get().is_some()
                && before.hash_cache().get() == after.hash_cache().get()
            {
                continue;
            }
            out.extend(changes(before, after).into_iter().map(|p| {
                if dir.is_empty() {
                    p
                } else {
                    format!("{dir}/{p}")
                }
            }));
        }
        return out;
    }
    a.keys()
        .chain(b.keys())
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect()
}
pub fn assign<T>(m: &mut BTreeMap<String, T>, k: String, v: Option<T>) {
    if let Some(x) = v {
        m.insert(k, x);
    } else {
        m.remove(&k);
    }
}
pub fn merge_ref<T: Eq + Clone>(
    base: &Option<T>,
    a: &Option<T>,
    b: &Option<T>,
) -> Result<Option<T>> {
    if a == base || a == b {
        Ok(b.clone())
    } else if b == base {
        Ok(a.clone())
    } else {
        anyhow::bail!("divergent reference")
    }
}
pub fn rebase(s: &Store, old: &Commit, parent: &Commit, child: &Commit) -> Result<Commit> {
    ensure!(
        child.conflicts.is_empty(),
        "resolve existing conflicts first"
    );
    let mut out = child.clone();
    out.parent = parent.id()?;
    let mut added = Tree::new();
    let mut removed = vec![];
    for k in changes(&old.tree, &child.tree) {
        let base = old.tree.lookup(&k)?.cloned();
        let ours = parent.tree.lookup(&k)?.cloned();
        let theirs = child.tree.lookup(&k)?.cloned();
        if let Ok(v) = merge_ref(&base, &ours, &theirs) {
            if let Some(blob) = v {
                added.insert(k, blob);
            } else if ours.is_some() {
                removed.push(k);
            }
            continue;
        }
        if let (Some(b), Some(o), Some(t)) = (&base, &ours, &theirs) {
            if [b, o, t].iter().all(|x| x.size() <= 4 << 20) {
                let texts = [b, o, t].map(|x| {
                    x.load(s)
                        .map(|v| String::from_utf8(v).ok().filter(|t| !t.contains('\0')))
                });
                let [a, ours, c] = texts;
                if let (Some(a), Some(ours_text), Some(c)) = (a?, ours?, c?) {
                    let merged = if k.ends_with(".tscn") || k.ends_with(".tres") {
                        godot::merge(&a, &ours_text, &c)
                    } else {
                        diffy::merge(&a, &ours_text, &c).ok()
                    };
                    if let Some(m) = merged {
                        let mut blob = Blob::save(s, m.as_bytes())?;
                        blob.executable = if o.executable == b.executable {
                            t.executable
                        } else {
                            o.executable
                        };
                        added.insert(k, blob);
                        continue;
                    }
                }
            }
        }
        out.conflicts.insert(k, [base, ours, theirs]);
    }
    out.tree = parent.tree.patched(&added, &removed)?;
    Ok(out)
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub stack: Vec<Commit>,
    pub at: usize,
    pub sparse: BTreeSet<String>,
}
impl View {
    pub fn init() -> Result<Self> {
        let base = Commit::default();
        Ok(Self {
            stack: vec![base.clone(), Commit::new(&base, "Working copy".into())?],
            at: 1,
            ..Default::default()
        })
    }
    pub fn current(&self) -> &Commit {
        &self.stack[self.at]
    }
    pub fn edit(&mut self) -> &mut Commit {
        &mut self.stack[self.at]
    }
    pub fn restack(&mut self, s: &Store, mut old: Commit) -> Result<()> {
        for i in self.at + 1..self.stack.len() {
            let next = rebase(s, &old, &self.stack[i - 1], &self.stack[i])?;
            old = std::mem::replace(&mut self.stack[i], next);
        }
        Ok(())
    }
    pub fn visible(&self, path: &str) -> bool {
        self.sparse.is_empty()
            || self
                .sparse
                .iter()
                .any(|p| path == p || path.strip_prefix(p).is_some_and(|r| r.starts_with('/')))
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Selection {
    pub base: Tree,
    pub files: Tree,
}
impl Selection {
    pub fn live(&self, set: &mut BTreeSet<Id>) {
        for blob in self.base.values().chain(self.files.values()) {
            set.extend(blob.chunks.iter().map(|x| x.0.clone()));
        }
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Pending {
    #[serde(default)]
    pub recorded: BTreeMap<String, (String, String)>,
    #[serde(default)]
    pub stream: String,
    #[serde(default)]
    pub branch_streams: BTreeMap<String, String>,
    #[serde(default)]
    pub logs: BTreeMap<String, BranchLog>,
    #[serde(default)]
    pub transaction: String,
    #[serde(default)]
    pub redo: Vec<(String, View, Operation)>,
    #[serde(default)]
    pub branches: BTreeMap<String, View>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub tags: BTreeMap<String, Commit>,
    #[serde(default)]
    pub selective: bool,
    pub groups: BTreeMap<String, Selection>,
    pub shelves: BTreeMap<String, Selection>,
}
pub type BranchLog = (Vec<(String, View)>, Vec<Operation>, String);
impl Pending {
    pub fn live(&self, set: &mut BTreeSet<Id>) {
        for (undo, _, _) in self.logs.values() {
            for (_, v) in undo {
                for c in &v.stack {
                    c.live(set);
                }
            }
        }
        self.keep_local(set);
    }
    // Archived undo logs, like the active undo log, may use a backed-up pin.
    pub fn keep_local(&self, set: &mut BTreeSet<Id>) {
        for v in self.branches.values().chain(self.redo.iter().map(|r| &r.1)) {
            for c in &v.stack {
                c.live(set);
            }
        }
        for c in self.tags.values() {
            c.live(set);
        }
        for change in self.groups.values().chain(self.shelves.values()) {
            change.live(set);
        }
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(default)]
    pub pending: Pending,
    pub view: View,
    pub undo: Vec<(String, View)>,
    pub ops: Vec<Operation>,
    pub frontier: Id,
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Operation {
    pub parent: Id,
    pub timestamp: u64,
    pub description: String,
    pub view_id: Id,
}
impl Operation {
    pub fn id(&self) -> Result<Id> {
        Ok(digest(domain::OP, &encode(self)?))
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Local {
    #[serde(default)]
    pub pending: Pending,
    pub view: View,
    pub undo: Vec<(String, View)>,
    pub tracked: BTreeSet<String>,
    pub offline: BTreeSet<Id>,
    pub remote: Id,
    pub incarnation: Id,
    pub seen: u64,
    pub chain: Id,
    #[serde(default)]
    pub proof: Id,
    pub locks: BTreeMap<String, u64>,
    #[serde(default)]
    pub device: Id,
    #[serde(default)]
    pub promised: BTreeMap<Id, Id>,
    pub workspaces: BTreeMap<String, Id>,
    #[serde(default)]
    pub siblings: BTreeMap<String, Workspace>,
    #[serde(default)]
    pub ops: Vec<Operation>,
    #[serde(default)]
    pub frontier: Id,
}
impl Local {
    pub fn switch(&mut self, key: Option<&str>) -> Result<()> {
        if let Some(key) = key {
            let w = self
                .siblings
                .get_mut(key)
                .context("unregistered workspace")?;
            std::mem::swap(&mut self.pending, &mut w.pending);
            std::mem::swap(&mut self.view, &mut w.view);
            std::mem::swap(&mut self.undo, &mut w.undo);
            std::mem::swap(&mut self.ops, &mut w.ops);
            std::mem::swap(&mut self.frontier, &mut w.frontier);
        }
        Ok(())
    }
    pub fn record(&mut self, description: &str, previous: View, timestamp: u64) -> Result<()> {
        let parent = match self.ops.last() {
            Some(op) => op.id()?,
            None => self.frontier.clone(),
        };
        let op = Operation {
            parent,
            timestamp,
            description: description.into(),
            view_id: digest(
                domain::VIEW,
                &encode(&(
                    self.view.at,
                    &self.view.sparse,
                    self.view
                        .stack
                        .iter()
                        .map(Commit::id)
                        .collect::<Result<Vec<_>>>()?,
                ))?,
            ),
        };
        self.push_operation(op, previous)
    }
    fn push_operation(&mut self, op: Operation, previous: View) -> Result<()> {
        let timestamp = op.timestamp;
        self.pending.redo.clear();
        self.undo.push((op.description.clone(), previous));
        self.ops.push(op);
        while self.ops.len() > 50 && self.ops[0].timestamp.saturating_add(14 * 86400) < timestamp {
            self.frontier = self.ops.remove(0).id()?;
            self.undo.remove(0);
        }
        Ok(())
    }
    pub fn live(&self) -> BTreeSet<Id> {
        let mut set = self.offline.clone();
        self.pending.live(&mut set);
        for v in std::iter::once(&self.view).chain(self.undo.iter().map(|x| &x.1)) {
            for c in &v.stack {
                c.live(&mut set)
            }
        }
        for w in self.siblings.values() {
            w.pending.live(&mut set);
            for v in std::iter::once(&w.view).chain(w.undo.iter().map(|x| &x.1)) {
                for c in &v.stack {
                    c.live(&mut set)
                }
            }
        }
        set
    }
}

/// Bound the per-file preview cost. Large files are summarized from manifests
/// without decompressing or transferring asset payloads.
pub fn patch(s: &Store, k: &str, old: Option<&Blob>, new: Option<&Blob>) -> Result<String> {
    preview_patch(s, k, old, new, None)
}
pub fn preview_patch(
    s: &Store,
    k: &str,
    old: Option<&Blob>,
    new: Option<&Blob>,
    dirty: Option<Vec<u8>>,
) -> Result<String> {
    let bytes = |b: Option<&Blob>| b.map(Blob::size).unwrap_or(0);
    let mut result = format!("diff {k}\n");
    if old.is_some_and(|b| b.executable) != new.is_some_and(|b| b.executable) {
        result.push_str(if new.is_some_and(|b| b.executable) {
            "mode +x\n"
        } else {
            "mode -x\n"
        });
    }
    let before = bytes(old);
    let after = bytes(new);
    if before.max(after) <= 4 << 20 {
        let text = |v: Option<&Blob>, override_bytes: Option<Vec<u8>>| -> Result<Option<String>> {
            let b = match (v, override_bytes) {
                (_, Some(b)) => b,
                (Some(v), None) => v.load(s)?,
                (None, None) => vec![],
            };
            Ok(String::from_utf8(b)
                .ok()
                .filter(|x| !x.contains('\0') && x.lines().count() <= 50000))
        };
        if let (Some(a), Some(b)) = (text(old, None)?, text(new, dirty)?) {
            let p = diffy::create_patch(&a, &b);
            result.push_str(&p.to_string());
            return Ok(result);
        }
    }
    let previous: BTreeSet<_> = old
        .into_iter()
        .flat_map(|x| x.chunks.iter().map(|v| &v.0))
        .collect();
    let mut unique = BTreeSet::new();
    let mut added = 0;
    if let Some(blob) = new {
        added = blob.inline.len() as u64;
        for (id, n) in &blob.chunks {
            if !previous.contains(id) && unique.insert(id) {
                added += n
            }
        }
    }
    result.push_str(&format!(
        "Binary: {before} -> {after} bytes, {added} unique new bytes relative to this path\n"
    ));
    Ok(result)
}
