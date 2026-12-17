//! Local tip edits can carry a small immutable pack alongside their delta.
//! The same journal frame witnesses both. Ordinary writers consolidate the
//! active suffix into the normal store before taking a snapshot or uploading.
use super::*;

const BUDGET: usize = 64 << 10;

#[derive(Default)]
pub(super) struct Small {
    chunks: BTreeMap<String, String>,
    packs: BTreeMap<String, Vec<u8>>,
    pending: Vec<String>,
    bytes: usize,
}

impl Small {
    pub fn locate(&self, id: &str) -> Option<String> {
        self.chunks.get(id).cloned()
    }
    pub fn pack(&self, name: &str) -> Option<Vec<u8>> {
        self.packs.get(name).cloned()
    }
    fn register(&mut self, pack: Vec<u8>) -> Result<String> {
        let r = Reader::open(&pack)?;
        let name = format!("{}.{:032x}.xorb", r.id, 0);
        for id in r.ids() {
            self.chunks.insert(id.to_string(), name.clone());
        }
        self.packs.insert(name.clone(), pack);
        Ok(name)
    }
    pub fn stage(&mut self, raw_size: usize, pack: &[u8]) -> Result<bool> {
        if self.pending.len() >= 128 || raw_size > BUDGET - self.bytes {
            return Ok(false);
        }
        let name = self.register(pack.to_vec())?;
        self.bytes += raw_size;
        self.pending.push(name);
        Ok(true)
    }
    pub fn payload(&self, compressed: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.pending.is_empty() {
            out.extend(b"DLT1");
        } else {
            out.extend(b"DLT2");
            out.extend(u32::try_from(self.pending.len())?.to_le_bytes());
            for name in &self.pending {
                let bytes = &self.packs[name];
                out.extend(u32::try_from(bytes.len())?.to_le_bytes());
                out.extend(bytes);
            }
        }
        out.extend(compressed);
        Ok(out)
    }
    pub fn published(&mut self) {
        self.pending.clear();
        self.bytes = 0;
    }
    pub fn replay<'a>(&mut self, mut input: &'a [u8]) -> Result<&'a [u8]> {
        fn length(input: &mut &[u8]) -> Result<usize> {
            let (n, tail) = input.split_at_checked(4).context("truncated pack length")?;
            *input = tail;
            Ok(u32::from_le_bytes(n.try_into()?) as usize)
        }
        let count = length(&mut input)?;
        ensure!((1..=128).contains(&count), "invalid journal pack count");
        let initial = input.len();
        for _ in 0..count {
            let n = length(&mut input)?;
            let (pack, tail) = input
                .split_at_checked(n)
                .context("truncated journal pack")?;
            ensure!(
                initial - tail.len() <= 2 * BUDGET,
                "journal pack budget exceeded"
            );
            self.register(pack.to_vec())?;
            input = tail;
        }
        ensure!(!input.is_empty(), "missing delta");
        Ok(input)
    }
    pub fn flush(&mut self, store: &Store) -> Result<()> {
        if self.packs.is_empty() {
            return Ok(());
        }
        let mut writer = Writer::new(false, &[])?;
        let mut bytes = 0;
        for (name, pack) in &self.packs {
            let r = Reader::open(pack)?;
            for id in r.ids() {
                if self.chunks[&id.to_string()] != *name || store.index.get(&id.0)?.is_some() {
                    continue;
                }
                let data = r.read(id, None)?;
                bytes += data.len();
                writer.add(&data, None)?;
                if bytes >= 8 << 20 {
                    store.put(&writer.finish().1)?;
                    writer = Writer::new(false, &[])?;
                    bytes = 0;
                }
            }
        }
        if bytes > 0 {
            store.put(&writer.finish().1)?;
        }
        *self = Self::default();
        Ok(())
    }
}
