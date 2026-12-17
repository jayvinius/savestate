//! Hash tree entries in directory order. The serialized workspace is a
//! convenience index; paths, cache hints and pack positions do not enter IDs.
use super::*;
#[derive(Default)]
struct Directory<'a> {
    children: BTreeMap<&'a str, Entry<'a>>,
}
enum Entry<'a> {
    File(&'a Blob),
    Stored(&'a Tree),
    Dir(Directory<'a>),
}
fn bytes(id: &str) -> Result<Value> {
    Ok(Value::Bytes(hash(id)?.0.to_vec()))
}
impl<'a> Directory<'a> {
    fn insert(&mut self, k: &'a str, b: &'a Blob) -> Result<()> {
        let mut node = self;
        let mut parts = k.split('/').peekable();
        while let Some(name) = parts.next() {
            ensure!(!matches!(name, "" | "." | ".."), "invalid tree entry");
            if parts.peek().is_none() {
                ensure!(
                    node.children.insert(name, Entry::File(b)).is_none(),
                    "duplicate entry"
                );
                break;
            }
            let Entry::Dir(sub) = node
                .children
                .entry(name)
                .or_insert_with(|| Entry::Dir(Self::default()))
            else {
                anyhow::bail!("file/directory collision")
            };
            node = sub;
        }
        Ok(())
    }
    fn id(&self) -> Result<Id> {
        let mut entries = vec![];
        for (name, entry) in &self.children {
            let name = Value::Text(name.to_string());
            let fields = match entry {
                Entry::Stored(child) => vec![4.into(), name, bytes(&tree_id(child)?)?],
                Entry::Dir(child) => vec![4.into(), name, bytes(&child.id()?)?],
                Entry::File(b) => match b.chunks.as_slice() {
                    [] => vec![
                        0.into(),
                        name,
                        b.executable.into(),
                        Value::Bytes(b.inline.clone()),
                    ],
                    [(id, n)] => vec![1.into(), name, b.executable.into(), bytes(id)?, (*n).into()],
                    _ => vec![
                        2.into(),
                        name,
                        b.executable.into(),
                        bytes(&b.manifest)?,
                        b.size().into(),
                    ],
                },
            };
            entries.push(Value::Array(fields));
        }
        let v = Value::Map(vec![(0.into(), Value::Array(entries))]);
        Ok(digest(domain::TREE, &vcs_core::encode(v)?))
    }
}
// The empty key is an internal bucket for files directly in this
// directory. Hash those files in canonical order alongside child directories.
pub(crate) fn partition_id(parts: &BTreeMap<String, Tree>) -> Result<Id> {
    let mut root = Directory::default();
    for (name, child) in parts {
        if name.is_empty() {
            for (k, b) in child.load()? {
                ensure!(!k.contains('/'), "expected direct file");
                root.insert(k, b)?;
            }
        } else {
            ensure!(
                !name.contains('/') && !matches!(name.as_str(), "." | ".."),
                "invalid directory"
            );
            ensure!(
                root.children.insert(name, Entry::Stored(child)).is_none(),
                "file/directory collision"
            );
        }
    }
    root.id()
}
pub fn tree_id(t: &Tree) -> Result<Id> {
    if let Some(id) = t.hash_cache().get() {
        return Ok(id.clone());
    }
    t.load()?;
    let mut root = Directory::default();
    for (k, b) in t {
        ensure!(k.split('/').count() <= 128, "tree too deep");
        root.insert(k, b)?;
    }
    let id = root.id()?;
    let _ = t.hash_cache().set(id.clone());
    Ok(id)
}
impl Commit {
    pub fn canonical(&self) -> Result<Vec<u8>> {
        let change = if self.change.is_empty() {
            vec![0; 16]
        } else {
            hex::decode(&self.change)?
        };
        ensure!(change.len() == 16);
        let parents = if self.parent.is_empty() {
            vec![]
        } else {
            vec![bytes(&self.parent)?]
        };
        let root = if self.conflicts.is_empty() {
            Value::Array(vec![0.into(), bytes(&tree_id(&self.tree)?)?])
        } else {
            let mut ids = vec![];
            for i in 0..3 {
                let mut t = self.tree.clone();
                for (k, sides) in &self.conflicts {
                    assign(&mut t, k.clone(), sides[i].clone());
                }
                ids.push(tree_id(&t)?)
            }
            let base = ids.remove(0);
            ids.sort();
            Value::Array(vec![
                1.into(),
                Value::Array(vec![bytes(&ids[0])?, bytes(&ids[1])?]),
                Value::Array(vec![bytes(&base)?]),
            ])
        };
        let signature = Value::Map(vec![
            (0.into(), Value::Text(self.author.clone())),
            (1.into(), Value::Text(String::new())),
            (2.into(), self.created_ms.into()),
            (3.into(), 0.into()),
        ]);
        let value = Value::Map(vec![
            (0.into(), Value::Bytes(change)),
            (1.into(), Value::Array(parents)),
            (2.into(), root),
            (3.into(), signature.clone()),
            (4.into(), signature),
            (5.into(), Value::Text(self.message.clone())),
            (6.into(), Value::Map(vec![])),
        ]);
        Ok(vcs_core::encode(value)?)
    }
}

#[test]
fn independent_objects() -> Result<()> {
    assert_eq!(
        Commit::default().canonical()?,
        include_bytes!("../../../vectors/genesis.cbor").as_slice()
    );
    let chunks: Vec<_> = (0..3000u32)
        .map(|n| (digest(domain::CHUNK, &n.to_le_bytes()), n as u64 + 1))
        .collect();
    assert_eq!(
        &hash(&prolly(&chunks)?)?.0,
        include_bytes!("../../../vectors/prolly.bin")
    );
    Ok(())
}
