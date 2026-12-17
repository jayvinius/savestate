use super::*;
use std::{
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{Arc, OnceLock},
};
type Map = BTreeMap<String, Blob>;
#[derive(Clone, Debug, Default)]
pub struct Tree(Arc<Inner>);
#[derive(Clone, Debug, Default)]
struct Inner {
    leaves: OnceLock<Option<Vec<Leaf>>>,
    parts: OnceLock<BTreeMap<String, Tree>>,
    data: OnceLock<Map>,
    source: OnceLock<(PathBuf, String)>,
    hash: OnceLock<String>,
}
#[derive(Clone, Debug)]
struct Leaf {
    last: String,
    id: Id,
    data: OnceLock<Arc<Map>>,
}
impl Tree {
    /// Assemble already-snapshotted directories without walking their descendants.
    pub fn directories(children: BTreeMap<String, Tree>) -> Result<Self> {
        ensure!(!children.contains_key(""), "empty directory name");
        Self::from_parts(children)
    }
    pub(crate) fn from_parts(children: BTreeMap<String, Tree>) -> Result<Self> {
        let tree = Self::new();
        for child in children.values() {
            if child.reference().is_none() && child.parts().is_none() {
                ensure!(!child.is_empty(), "empty subtree");
            }
        }
        let _ = tree.0.hash.set(objects::partition_id(&children)?);
        let _ = tree.0.parts.set(children);
        Ok(tree)
    }
    /// Group large working trees so a single script edit can reuse asset
    /// directories. Files in the directory itself share one leaf.
    pub fn partition(self) -> Result<Self> {
        if self.parts().is_some()
            || self.reference().is_some()
            || self.len() < 1024
            || !self.keys().any(|k| k.contains('/'))
        {
            return Ok(self);
        }
        let mut buckets = BTreeMap::<String, Map>::new();
        for (k, b) in &self {
            ensure!(k.split('/').count() <= 128, "tree too deep");
            let (dir, path) = k.split_once('/').unwrap_or(("", k));
            ensure!(!dir.is_empty() || path == k, "invalid path");
            buckets
                .entry(dir.to_owned())
                .or_default()
                .insert(path.to_owned(), b.clone());
        }
        let mut children = BTreeMap::new();
        for (name, files) in buckets {
            children.insert(name, Tree::from(files).partition()?);
        }
        Self::from_parts(children)
    }
    pub(crate) fn shared(&self, other: &Tree) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(crate) fn parts(&self) -> Option<&BTreeMap<String, Tree>> {
        self.0.parts.get()
    }
    pub fn lookup(&self, path: &str) -> Result<Option<&Blob>> {
        if let Some(parts) = self.parts() {
            let (prefix, k) = path.split_once('/').unwrap_or(("", path));
            if let Some(child) = parts.get(prefix) {
                return child.lookup(k);
            }
            return Ok(None);
        }
        if let Some(map) = self.0.data.get() {
            return Ok(map.get(path));
        }
        if let Some((dir, id)) = self.reference() {
            if self.0.leaves.get().is_none() {
                let index = match vcs_store::metadata::load(dir, id)? {
                    pages::Index::Legacy(_) => None,
                    pages::Index::Indexed(rows) => Some(
                        rows.into_iter()
                            .map(|(last, id)| Leaf {
                                last,
                                id,
                                data: OnceLock::new(),
                            })
                            .collect(),
                    ),
                };
                let _ = self.0.leaves.set(index);
            }
            if let Some(Some(leaves)) = self.0.leaves.get() {
                let i = leaves.partition_point(|p| p.last.as_str() < path);
                let Some(leaf) = leaves.get(i) else {
                    return Ok(None);
                };
                if leaf.data.get().is_none() {
                    let map: Map = vcs_store::metadata::load(dir, &leaf.id)?;
                    ensure!(
                        map.last_key_value().map(|(k, _)| k) == Some(&leaf.last),
                        "invalid page boundary"
                    );
                    let _ = leaf.data.set(Arc::new(map));
                }
                return Ok(leaf.data.get().unwrap().get(path));
            }
        }
        Ok(self.load()?.get(path))
    }
    pub fn mark_chunks(&self, seen: &mut BTreeSet<String>, live: &mut BTreeSet<Id>) {
        if let Some((_, id)) = self.reference() {
            if !seen.insert(id.clone()) {
                return;
            }
        }
        if let Some(parts) = self.parts() {
            for child in parts.values() {
                child.mark_chunks(seen, live)
            }
        } else {
            for b in self.values() {
                live.extend(b.chunks.iter().map(|x| x.0.clone()))
            }
        }
    }
    pub fn new() -> Self {
        Self::default()
    }
    pub(crate) fn deferred(dir: PathBuf, id: String) -> Self {
        // Repeated history entries share one lazy root without retaining dropped stores.
        type Roots = BTreeMap<(PathBuf, Id), std::sync::Weak<Inner>>;
        thread_local! {static ROOTS:std::cell::RefCell<Roots>=const{std::cell::RefCell::new(Roots::new())};}
        ROOTS.with_borrow_mut(|cache| {
            let key = (dir, id);
            if let Some(inner) = cache.get(&key).and_then(|v| v.upgrade()) {
                return Self(inner);
            }
            if cache.len() >= 65536 {
                cache.clear();
            }
            let tree = Self::new();
            let _ = tree.0.source.set(key.clone());
            cache.insert(key, Arc::downgrade(&tree.0));
            tree
        })
    }
    pub(crate) fn remember(&self, dir: PathBuf, id: String) {
        let _ = self.0.source.set((dir, id));
    }
    pub(crate) fn reference(&self) -> Option<&(PathBuf, String)> {
        self.0.source.get()
    }
    pub(crate) fn hash_cache(&self) -> &OnceLock<String> {
        &self.0.hash
    }
    pub fn load(&self) -> Result<&Map> {
        if let Some(m) = self.0.data.get() {
            return Ok(m);
        }
        let entries = match self.reference() {
            Some((dir, id)) => pages::read(dir, id)?,
            None => {
                let mut map = Map::new();
                if let Some(parts) = self.parts() {
                    for (name, child) in parts {
                        for (k, b) in child.load()? {
                            map.insert(
                                if name.is_empty() {
                                    k.clone()
                                } else {
                                    format!("{name}/{k}")
                                },
                                b.clone(),
                            );
                        }
                    }
                }
                map
            }
        };
        Ok(self.0.data.get_or_init(|| entries))
    }
    pub fn into_keys(self) -> impl Iterator<Item = String> {
        self.keys().cloned().collect::<Vec<_>>().into_iter()
    }
}
impl<const N: usize> From<[(String, Blob); N]> for Tree {
    fn from(a: [(String, Blob); N]) -> Self {
        Map::from(a).into()
    }
}
impl From<Map> for Tree {
    fn from(data: Map) -> Self {
        Self(Arc::new(Inner {
            data: data.into(),
            ..Inner::default()
        }))
    }
}
impl Deref for Tree {
    type Target = Map;
    fn deref(&self) -> &Map {
        self.load()
            .expect("unreadable tree page, refusing partial history")
    }
}
impl DerefMut for Tree {
    fn deref_mut(&mut self) -> &mut Map {
        self.load().expect("unreadable tree");
        let inner = Arc::make_mut(&mut self.0);
        inner.source.take();
        inner.leaves.take();
        inner.parts.take();
        inner.hash.take();
        inner.data.get_mut().unwrap()
    }
}
impl PartialEq for Tree {
    fn eq(&self, b: &Self) -> bool {
        if self.shared(b) || (self.reference().is_some() && self.reference() == b.reference()) {
            return true;
        }
        if let (Some(left), Some(right)) = (self.parts(), b.parts()) {
            return left == right;
        }
        **self == **b
    }
}
impl Eq for Tree {}
impl<'a> IntoIterator for &'a Tree {
    type Item = (&'a String, &'a Blob);
    type IntoIter = std::collections::btree_map::Iter<'a, String, Blob>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl Serialize for Tree {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.load().map_err(serde::ser::Error::custom)?.serialize(s)
    }
}
impl<'de> Deserialize<'de> for Tree {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Map::deserialize(d)?.into())
    }
}
impl FromIterator<(String, Blob)> for Tree {
    fn from_iter<I: IntoIterator<Item = (String, Blob)>>(iter: I) -> Self {
        Map::from_iter(iter).into()
    }
}

impl Tree {
    /// Update just the affected directory roots when the stored representation
    /// permits it. Legacy flat trees split on their next large update.
    pub fn patched(&self, edits: &Tree, removed: &[String]) -> Result<Self> {
        if edits.is_empty() && removed.is_empty() {
            return Ok(self.clone());
        }
        if let Some(parts) = self.parts() {
            let mut next = parts.clone();
            let mut grouped = BTreeMap::<&str, (Tree, Vec<String>)>::new();
            for k in removed {
                let (dir, path) = k.split_once('/').unwrap_or(("", k));
                ensure!(!dir.is_empty() || path == k, "invalid path");
                grouped.entry(dir).or_default().1.push(path.into());
            }
            for (k, b) in edits {
                let (dir, path) = k.split_once('/').unwrap_or(("", k));
                ensure!(!dir.is_empty() || path == k, "invalid path");
                grouped
                    .entry(dir)
                    .or_default()
                    .0
                    .insert(path.into(), b.clone());
            }
            for (dir, (added, deleted)) in grouped {
                let child = next
                    .remove(dir)
                    .unwrap_or_default()
                    .patched(&added, &deleted)?;
                let empty = if let Some(sub) = child.parts() {
                    sub.is_empty()
                } else {
                    child.is_empty()
                };
                if !empty {
                    next.insert(dir.into(), child);
                }
            }
            return Self::from_parts(next);
        }
        let mut next = self.clone();
        next.load()?;
        for k in removed {
            ensure!(next.remove(k).is_some(), "unknown removed path {k}");
        }
        for (k, b) in edits {
            next.insert(k.clone(), b.clone());
        }
        next.partition()
    }
}
#[test]
fn patch_preserves_unrelated_subtrees() -> Result<()> {
    let old = Blob::preview(b"old")?;
    let new = Blob::preview(b"new")?;
    let root = Tree::directories(BTreeMap::from([
        ("code".into(), Tree::from([("file".into(), old.clone())])),
        ("art".into(), Tree::from([("file".into(), old.clone())])),
    ]))?;
    let patch = Tree::from([("code/file".into(), new.clone())]);
    let updated = root.patched(&patch, &[])?;
    assert!(root.0.data.get().is_none() && updated.0.data.get().is_none());
    assert!(Arc::ptr_eq(
        &root.parts().unwrap()["art"].0,
        &updated.parts().unwrap()["art"].0
    ));
    assert_eq!(
        tree_id(&updated)?,
        tree_id(&Tree::from([
            ("code/file".into(), new),
            ("art/file".into(), old)
        ]))?
    );
    assert!(
        updated
            .patched(&Tree::new(), &["bogus/file".into()])
            .is_err()
    );
    let after = updated.patched(&Tree::new(), &["code/file".into()])?;
    assert!(!after.parts().unwrap().contains_key("code"));
    Ok(())
}

#[test]
fn mixed_tree_round_trip_and_direct_file_patch() -> Result<()> {
    let mut flat = Tree::new();
    for i in 0..2050 {
        flat.insert(
            format!("world/z{}/file{i}", i % 5),
            Blob::preview(&[i as u8])?,
        );
    }
    flat.insert("player.gd".into(), Blob::preview(b"player")?);
    flat.insert("z.gd".into(), Blob::preview(b"last")?);
    let tree = flat.clone().partition()?;
    assert_eq!(tree_id(&tree)?, tree_id(&flat)?);
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let c = Commit {
        tree,
        ..Default::default()
    };
    store.commit(&c)?;
    let loaded = store.state::<Commit>()?;
    let edited = loaded.tree.patched(
        &Tree::from([("player.gd".into(), Blob::preview(b"new")?)]),
        &["z.gd".into()],
    )?;
    assert_eq!(
        changes(&loaded.tree, &edited),
        BTreeSet::from(["player.gd".into(), "z.gd".into()])
    );
    assert!(edited.parts().unwrap()["world"].0.data.get().is_none());
    assert!(edited.lookup("z.gd")?.is_none());
    assert_eq!(edited.lookup("player.gd")?.unwrap().inline, b"new");
    assert_eq!(loaded.tree, flat);
    let mut next = flat;
    next.remove("z.gd");
    next.insert("player.gd".into(), Blob::preview(b"new")?);
    assert_eq!(tree_id(&edited)?, tree_id(&next)?);
    assert_eq!(edited, next);
    Ok(())
}
