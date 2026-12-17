//! Path-based cuts keep unrelated edits from shifting all following leaves.
use super::*;
use serde::{Deserializer, Serializer};
use vcs_store::metadata;

fn persist(tree: &Tree) -> Result<String> {
    let mut pages = vec![];
    let mut leaf = BTreeMap::new();
    for (path, blob) in tree {
        leaf.insert(path, blob);
        if leaf.len() >= 512
            || (leaf.len() >= 64 && vcs_core::hash_domain("vcs.page", path.as_bytes()).0[0] < 2)
        {
            pages.push((*leaf.last_key_value().unwrap().0, metadata::put(&leaf)?));
            leaf.clear();
        }
    }
    if !leaf.is_empty() {
        pages.push((*leaf.last_key_value().unwrap().0, metadata::put(&leaf)?));
    }
    metadata::put(&pages)
}
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Index {
    Legacy(Vec<Id>),
    Indexed(Vec<(String, Id)>),
}
impl Index {
    fn keys(self) -> Vec<Id> {
        match self {
            Self::Legacy(keys) => keys,
            Self::Indexed(rows) => rows.into_iter().map(|(_, id)| id).collect(),
        }
    }
}
pub(crate) fn read(dir: &std::path::Path, id: &str) -> Result<BTreeMap<String, Blob>> {
    let pages = metadata::load::<Index>(dir, id)?.keys();
    let mut out = BTreeMap::new();
    for key in pages {
        let page: BTreeMap<String, Blob> = metadata::load(dir, &key)?;
        for (k, v) in page {
            ensure!(out.insert(k, v).is_none(), "duplicate path");
        }
    }
    Ok(out)
}
#[derive(Serialize, Deserialize)]
struct Child(String, Id, #[serde(with = "child")] Tree);
mod child {
    use super::*;
    pub fn serialize<S: Serializer>(tree: &Tree, s: S) -> Result<S::Ok, S::Error> {
        if tree.reference().is_none() && tree.parts().is_none() && tree.len() <= 16 {
            tree.serialize(s)
        } else {
            super::serialize(tree, s)
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Tree, D::Error> {
        super::deserialize(d)
    }
}
pub fn serialize<S: Serializer>(tree: &Tree, s: S) -> Result<S::Ok, S::Error> {
    if let Some(dir) = metadata::directory() {
        if let Some(parts) = tree.parts() {
            let nodes = parts
                .iter()
                .map(|(k, child)| Ok(Child(k.clone(), tree_id(child)?, child.clone())))
                .collect::<Result<Vec<_>>>()
                .map_err(serde::ser::Error::custom)?;
            return nodes.serialize(s);
        }
        let root = if let Some((source, id)) = tree.reference().filter(|(src, _)| src == &dir) {
            let _ = source;
            id.clone()
        } else {
            if tree.is_empty() {
                return tree.serialize(s);
            }
            let id = persist(tree).map_err(serde::ser::Error::custom)?;
            tree.remember(dir, id.clone());
            id
        };
        if metadata::collecting() && metadata::mark(&root) {
            let keys = metadata::get::<Index>(&root)
                .map_err(serde::ser::Error::custom)?
                .keys();
            for key in keys {
                metadata::mark(&key);
            }
        }
        if let Some(hash) = tree.hash_cache().get() {
            return (root, hash).serialize(s);
        }
        return root.serialize(s);
    }
    tree.serialize(s)
}
pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Tree, D::Error> {
    if !metadata::active() {
        return Tree::deserialize(d);
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OnDisk {
        Root(String),
        Cached(Id, Id),
        Children(Vec<Child>),
        Legacy(Tree),
    }
    match OnDisk::deserialize(d)? {
        OnDisk::Root(id) => Ok(Tree::deferred(metadata::directory().unwrap(), id)),
        OnDisk::Cached(root, id) => {
            let tree = Tree::deferred(metadata::directory().unwrap(), root);
            let _ = tree.hash_cache().set(id);
            Ok(tree)
        }
        OnDisk::Legacy(t) => Ok(t),
        OnDisk::Children(parts) => {
            let mut dirs = BTreeMap::new();
            for Child(name, id, node) in parts {
                let _ = node.hash_cache().set(id);
                if dirs.insert(name, node).is_some() {
                    return Err(serde::de::Error::custom("duplicate tree bucket"));
                }
            }
            Tree::from_parts(dirs).map_err(serde::de::Error::custom)
        }
    }
}

#[test]
fn storage_reuses_pages_and_wire_is_self_contained() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = Store::open(dir.path())?;
    let mut c = Commit::default();
    for i in 0..3000 {
        c.tree.insert(format!("file-{i}"), Blob::preview(&[1])?);
    }
    s.commit(&c)?;
    let count = || std::fs::read_dir(dir.path().join("meta")).unwrap().count();
    let before = count();
    c.tree.insert("file-19".into(), Blob::preview(&[2])?);
    s.commit(&c)?;
    assert_eq!(count() - before, 3);
    let loaded = s.state::<Commit>()?;
    assert_eq!(loaded.tree.lookup("file-19")?, c.tree.get("file-19"));
    assert_eq!(loaded.tree.lookup("zz")?, None);
    assert_eq!(loaded, c);
    s.checkpoint(&loaded)?;
    assert_eq!(s.state::<Commit>()?.tree.load()?, c.tree.load()?);
    assert_eq!(vcs_store::decode::<Commit>(&encode(&c)?)?, c);
    Ok(())
}
