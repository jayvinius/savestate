//! Single-writer repository. Immutable packs precede journal publication
//! or share the local edit frame that references them.
//! Both LMDB environments can be reconstructed without trusting their contents.
pub mod metadata;
mod small;
use anyhow::{Context, Result, ensure};
use heed::{Database, Env, EnvOpenOptions, types::Bytes};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use vcs_core::{Hash32, Value, hash_domain};
use vcs_format::{
    records::{Chain, Witness},
    xorb::{Reader, Writer, filename},
};

pub fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>> {
    let mut out = vec![];
    ciborium::into_writer(v, &mut out)?;
    Ok(out)
}
pub fn decode<T: DeserializeOwned>(b: &[u8]) -> Result<T> {
    Ok(ciborium::from_reader(b)?)
}
pub fn nonce() -> [u8; 16] {
    let mut n = [0; 16];
    getrandom::fill(&mut n).unwrap();
    n
}
pub fn random() -> String {
    hex::encode(nonce())
}
pub fn digest(domain: &str, b: &[u8]) -> String {
    hash_domain(domain, b).to_string()
}
pub fn hash(s: &str) -> Result<Hash32> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(s, &mut bytes)?;
    Ok(Hash32(bytes))
}
pub fn sync(p: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(p)?.sync_all()?;
    Ok(())
}
pub fn atomic(p: &Path, b: &[u8]) -> Result<()> {
    let dir = p.parent().context("missing parent")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(b)?;
    tmp.as_file().sync_all()?;
    tmp.persist(p)?;
    sync(dir)
}
struct Map(Env, Database<Bytes, Bytes>);
impl Map {
    fn open(p: &Path) -> Result<Self> {
        fs::create_dir_all(p)?;
        // SAFETY: local repository writer lock held for the environment lifetime;
        // no external file edits or resize permitted while open.
        let map_size = 1 << 30;
        #[cfg(test)]
        let map_size = if crash::selected("mapfull") && p.ends_with("control.lmdb") {
            1 << 20
        } else {
            map_size
        };
        let env = unsafe { EnvOpenOptions::new().map_size(map_size).open(p)? };
        let mut t = env.write_txn()?;
        let db = env.create_database(&mut t, None)?;
        t.commit()?;
        Ok(Self(env, db))
    }
    fn get(&self, k: &[u8]) -> Result<Option<Vec<u8>>> {
        let t = self.0.read_txn()?;
        Ok(self.1.get(&t, k)?.map(Vec::from))
    }
    fn set(&self, k: &[u8], v: &[u8]) -> Result<()> {
        let mut t = self.0.write_txn()?;
        self.1.put(&mut t, k, v)?;
        t.commit()?;
        Ok(())
    }
}
/// Short-lived access to a single pack on a pinned storage endpoint.
#[derive(Serialize, serde::Deserialize, Clone)]
pub struct ReadGrant {
    pub addr: String,
    pub certificate: String,
    pub ticket: String,
}
#[derive(Serialize, serde::Deserialize)]
pub struct PackIndex {
    pub name: String,
    pub size: u64,
    pub frames: BTreeMap<String, (u64, u64)>,
}
impl PackIndex {
    pub fn new(name: String, bytes: &[u8]) -> Result<Self> {
        let r = Reader::open(bytes)?;
        ensure!(name.starts_with(&r.id.to_string()));
        let mut frames = BTreeMap::new();
        for id in r.ids() {
            let range = r.frame_range(id)?;
            frames.insert(id.to_string(), (range.start as u64, range.end as u64));
        }
        Ok(Self {
            name,
            size: bytes.len() as u64,
            frames,
        })
    }
}
/// External immutable packs. Replay requires only local references and chunk IDs.
pub trait BinaryStorage: Send + Sync {
    fn grants(&self, id: &str, expires: u64) -> Result<Vec<ReadGrant>>;
    fn fetch(&self, id: &str) -> Result<Vec<u8>>;
    fn replicate(&self, id: &str, bytes: &[u8]) -> Result<()>;
}
pub type StoragePool = std::sync::Arc<dyn BinaryStorage>;

pub struct Store {
    pub pool: Option<StoragePool>,
    pub root: PathBuf,
    pub head: Chain,
    pub incarnation: [u8; 16],
    control: Map,
    index: Map,
    deltas: Vec<Vec<u8>>,
    _lock: File,
    inspecting: bool,
    recording: bool,
    small: std::sync::Mutex<small::Small>,
    index_invalidated: std::sync::atomic::AtomicBool,
}
impl Store {
    pub fn open(p: &Path) -> Result<Self> {
        Self::open_inner(p, false, false)
    }
    /// Inspect a clean repository under the same exclusive writer lock. Leave
    /// the watcher epoch intact. An interrupted writer still forces recovery.
    pub fn inspect(p: &Path) -> Result<Self> {
        Self::open_inner(p, true, false)
    }
    /// Local CLI tip edits only. Pending chunks become durable with commit_delta.
    pub fn open_record(p: &Path) -> Result<Self> {
        Self::open_inner(p, false, true)
    }
    fn open_inner(p: &Path, inspect: bool, recording: bool) -> Result<Self> {
        fs::create_dir_all(p.join("xorbs"))?;
        fs::create_dir_all(p.join("meta"))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(p.join("writer.lock"))?;
        // Allow a foreground command to overlap a short agent refresh.
        let start = std::time::Instant::now();
        loop {
            match fs2::FileExt::try_lock_exclusive(&lock) {
                Ok(()) => break,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed().as_secs() < 2 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(e) => return Err(e).context("repository busy"),
            }
        }
        let clean = p.join("control.clean");
        let rebuild = !clean.exists() || !p.join("index.lmdb/data.mdb").exists();
        let inspecting = inspect && !rebuild;
        if !inspecting && clean.exists() {
            fs::remove_file(clean)?;
        }
        let mut s = Self {
            pool: None,
            root: p.into(),
            head: Chain::GENESIS,
            incarnation: [0; 16],
            control: Map::open(&p.join("control.lmdb"))?,
            index: Map::open(&p.join("index.lmdb"))?,
            deltas: vec![],
            _lock: lock,
            inspecting,
            recording,
            small: Default::default(),
            index_invalidated: Default::default(),
        };
        let journal = p.join("journal");
        if !journal.exists() {
            ensure!(
                !p.join("commit.witness.a").exists() && !p.join("commit.witness.b").exists(),
                "missing journal"
            );
            atomic(&journal, &[])?;
            s.incarnation = nonce();
            Witness::publish(p, s.head, s.incarnation)?;
        }
        let w = Witness::load(p)?;
        s.incarnation = w.incarnation;
        let bytes = fs::read(&journal)?;
        let mut rest = bytes.as_slice();
        if let Some(tail) = rest.strip_prefix(b"SCP1") {
            ensure!(tail.len() > 40, "short checkpoint");
            s.head = Chain {
                seq: u64::from_le_bytes(tail[..8].try_into()?),
                hash: Hash32(tail[8..40].try_into()?),
            };
            ensure!(s.head.seq < w.head.seq, "unwitnessed checkpoint");
            rest = &tail[40..];
        }
        let mut latest = None;
        let mut suffix = vec![];
        while !rest.is_empty() {
            let payload = match s.head.replay(&mut rest) {
                Ok(p) => p,
                Err(e)
                    if s.head.seq >= w.head.seq
                        && e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    let file = OpenOptions::new().write(true).open(&journal)?;
                    file.set_len((bytes.len() - rest.len()) as u64)?;
                    file.sync_all()?;
                    break;
                }
                Err(e) => return Err(e.into()),
            };
            if s.head.seq == w.head.seq {
                ensure!(s.head == w.head, "journal fork")
            }
            if let Value::Bytes(bytes) = decode(payload)? {
                if bytes.starts_with(b"DLT1") || bytes.starts_with(b"DLT2") {
                    ensure!(latest.is_some(), "delta without base snapshot");
                    suffix.push(bytes);
                    continue;
                }
            }
            suffix.clear();
            latest = Some(payload);
        }
        ensure!(s.head.seq >= w.head.seq, "truncated journal");
        if s.head.seq > w.head.seq {
            Witness::publish(p, s.head, s.incarnation)?;
        }
        if let Some(b) = latest {
            if s.control.get(b"state")?.as_deref() != Some(b) {
                s.control.set(b"state", b)?
            }
        }
        if rebuild {
            s.rebuild()?
        }
        let mut small = small::Small::default();
        for payload in suffix {
            let delta = if let Some(tail) = payload.strip_prefix(b"DLT2") {
                small.replay(tail)?
            } else {
                &payload[4..]
            };
            s.deltas.push(delta.to_vec());
        }
        if !recording && !inspect {
            small.flush(&s)?;
        }
        s.small = std::sync::Mutex::new(small);
        Ok(s)
    }
    pub fn clean(&self) -> Result<()> {
        if self.inspecting {
            return Ok(());
        }
        // Invalidation before index changes is durable. Losing this marker merely
        // forces index recovery. Never skip the journal or witness flush.
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        tmp.write_all(&self.head.hash.0)?;
        tmp.persist(self.root.join("control.clean"))?;
        self.index_invalidated
            .store(false, std::sync::atomic::Ordering::Release);
        Ok(())
    }
    pub fn state<T: DeserializeOwned + Default>(&self) -> Result<T> {
        ensure!(
            self.deltas.is_empty(),
            "incremental journal requires its replay handler"
        );
        self.snapshot_state()
    }
    pub fn replay<T: DeserializeOwned + Default>(
        &self,
        mut apply: impl FnMut(&mut T, &[u8]) -> Result<()>,
    ) -> Result<T> {
        let mut state = self.snapshot_state()?;
        for entry in &self.deltas {
            let bytes = zstd::decode_all(entry.as_slice())?;
            apply(&mut state, &bytes)?;
        }
        Ok(state)
    }
    fn snapshot_state<T: DeserializeOwned + Default>(&self) -> Result<T> {
        if self.head.seq == 0 {
            return Ok(T::default());
        }
        let b = self.control.get(b"state")?.context("missing state")?;
        let Value::Bytes(payload) = decode(&b)? else {
            anyhow::bail!("invalid journal")
        };
        if let Some(pointer) = payload.strip_prefix(b"MPK1") {
            ensure!(pointer.len() == 32);
            let id = hex::encode(pointer);
            let bytes = fs::read(self.root.join("meta").join(format!("{id}.mpack")))?;
            ensure!(digest("vcs.state", &bytes) == id, "control pack mismatch");
            let records = vcs_format::records::unpack(&bytes)?;
            ensure!(records.len() == 1 && records[0].0 == 1);
            let Value::Bytes(compressed) = decode(records[0].1)? else {
                anyhow::bail!("invalid state")
            };
            let decoder = zstd::stream::Decoder::new(compressed.as_slice())?;
            Ok(metadata::scoped(&self.root, || {
                ciborium::from_reader(decoder)
            })?)
        } else {
            decode(&payload)
        }
    }
    pub fn commit<T: Serialize>(&mut self, state: &T) -> Result<()> {
        ensure!(!self.inspecting, "read-only inspection");
        self.small.lock().unwrap().flush(self)?;
        // Publish the immutable snapshot before the small journal reference.
        let mut compressor = zstd::stream::Encoder::new(Vec::new(), 1)?;
        compressor.window_log(24)?;
        metadata::scoped(&self.root, || ciborium::into_writer(state, &mut compressor))?;
        let payload = vcs_core::encode(Value::Bytes(compressor.finish()?))?;
        let mut pack = vcs_format::records::PACK_HEADER.to_vec();
        pack.extend(vcs_format::records::metadata(1, &payload)?);
        let id = digest("vcs.state", &pack);
        atomic(&self.root.join("meta").join(format!("{id}.mpack")), &pack)?;
        #[cfg(test)]
        crash::point("metadata");
        let mut pointer = b"MPK1".to_vec();
        pointer.extend(hash(&id)?.0);
        let b = vcs_core::encode(Value::Bytes(pointer))?;
        self.append_record(&b)?;
        self.control.set(b"state", &b)?;
        self.deltas.clear();
        #[cfg(test)]
        crash::point("control");
        Ok(())
    }
    pub fn delta_count(&self) -> usize {
        self.deltas.len()
    }
    pub fn commit_delta(&mut self, bytes: &[u8]) -> Result<()> {
        ensure!(!self.inspecting, "read-only inspection");
        ensure!(self.head.seq > 0, "snapshot required");
        let compressed = zstd::bulk::compress(bytes, 1)?;
        let payload = self.small.lock().unwrap().payload(&compressed)?;
        self.append_record(&vcs_core::encode(Value::Bytes(payload))?)?;
        self.small.get_mut().unwrap().published();
        self.deltas.push(compressed);
        Ok(())
    }
    pub fn last_delta_matches(&self, expected: &[u8]) -> Result<bool> {
        match self.deltas.last() {
            Some(bytes) => Ok(zstd::decode_all(bytes.as_slice())? == expected),
            None => Ok(false),
        }
    }
    fn append_record(&mut self, b: &[u8]) -> Result<()> {
        let mut next = self.head;
        let frame = next.append(b)?;
        let mut log = OpenOptions::new()
            .append(true)
            .open(self.root.join("journal"))?;
        #[cfg(test)]
        if crash::selected("torn") {
            log.write_all(&frame[..frame.len() / 2])?;
            crash::point("torn");
        }
        log.write_all(&frame)?;
        log.sync_all()?;
        #[cfg(test)]
        crash::point("journal");
        self.head = next;
        Witness::publish(&self.root, next, self.incarnation)?;
        #[cfg(test)]
        {
            crash::point("witness");
            if crash::selected("mapfull") {
                let err = self.control.set(b"full", &vec![0; 2 << 20]).unwrap_err();
                assert!(matches!(
                    err.downcast_ref::<heed::Error>(),
                    Some(heed::Error::Mdb(heed::MdbError::MapFull))
                ));
                crash::point("mapfull");
            }
        }
        Ok(())
    }
    pub fn checkpoint<T: Serialize>(&mut self, state: &T) -> Result<usize> {
        let prior = self.head;
        let mut live = metadata::collect(|| self.commit(state))?;
        let b = self.control.get(b"state")?.context("missing control")?;
        let Value::Bytes(ptr) = decode(&b)? else {
            anyhow::bail!("bad checkpoint")
        };
        live.insert(hex::encode(&ptr[4..]));
        let mut header = b"SCP1".to_vec();
        header.extend(prior.seq.to_le_bytes());
        header.extend(prior.hash.0);
        let mut next = prior;
        header.extend(next.append(&b)?);
        ensure!(next == self.head);
        #[cfg(test)]
        crash::point("before-rotation");
        atomic(&self.root.join("journal"), &header)?;
        #[cfg(test)]
        crash::point("after-rotation");
        let mut removed = 0;
        for item in fs::read_dir(self.root.join("meta"))? {
            let path = item?.path();
            if path.extension().is_some_and(|x| x == "mpack")
                && path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .is_some_and(|id| hash(id).is_ok() && !live.contains(id))
            {
                fs::remove_file(path)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
    pub fn packs(&self) -> Result<Vec<String>> {
        let mut v = vec![];
        for entry in fs::read_dir(self.root.join("xorbs"))? {
            let e = entry?;
            let name = e
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("pack name"))?;
            let physical = name.strip_suffix(".ref").unwrap_or(&name);
            if physical.ends_with(".xorb") {
                ensure!(e.file_type()?.is_file());
                v.push(physical.to_owned())
            }
        }
        v.sort();
        v.dedup();
        Ok(v)
    }
    pub fn pack(&self, name: &str) -> Result<Vec<u8>> {
        if let Some(b) = self.small.lock().unwrap().pack(name) {
            return Ok(b);
        }
        Self::load_pack(&self.root, name, self.pool.as_ref())
    }
    pub fn read_pack(root: &Path, name: &str) -> Result<Vec<u8>> {
        Self::load_pack(root, name, None)
    }
    fn validate_name(name: &str) -> Result<()> {
        ensure!(
            name.is_ascii()
                && name.len() == 102
                && name.ends_with(".xorb")
                && name.as_bytes()[64] == b'.'
                && name[..64].bytes().all(|b| b.is_ascii_hexdigit())
                && name.as_bytes()[65..97].iter().all(u8::is_ascii_hexdigit),
            "invalid pack name"
        );
        Ok(())
    }
    pub fn load_pack(root: &Path, name: &str, pool: Option<&StoragePool>) -> Result<Vec<u8>> {
        Self::validate_name(name)?;
        let path = root.join("xorbs").join(name);
        let b = if root
            .join("xorbs")
            .join(format!("{name}.ref"))
            .try_exists()?
        {
            pool.context("external storage unavailable")?
                .fetch(&name[..64])?
        } else {
            fs::read(path)?
        };
        ensure!(
            Reader::open(&b)?.id.to_string() == name[..64],
            "pack mismatch"
        );
        Ok(b)
    }
    // The clean marker certifies the chunk index. Its removal must reach
    // disk before any pack or index mutation. Metadata-only edits do neither.
    fn invalidate_index(&self) -> Result<()> {
        use std::sync::atomic::Ordering;
        if !self.index_invalidated.load(Ordering::Acquire) {
            let marker = self.root.join("control.clean");
            if marker.try_exists()? {
                fs::remove_file(marker)?;
            }
            sync(&self.root)?;
            self.index_invalidated.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn index_pack(&self, name: &str, b: &[u8]) -> Result<()> {
        let reader = Reader::open(b)?;
        let mut t = self.index.0.write_txn()?;
        for id in reader.ids() {
            self.index.1.put(&mut t, &id.0, name.as_bytes())?
        }
        t.commit()?;
        Ok(())
    }
    fn index_reference(&self, index: &PackIndex) -> Result<()> {
        let mut tx = self.index.0.write_txn()?;
        for (id, (a, b)) in &index.frames {
            ensure!(
                a < b && *b <= index.size && index.size <= 128 << 20,
                "invalid frame interval"
            );
            self.index
                .1
                .put(&mut tx, &hash(id)?.0, index.name.as_bytes())?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn reference(&self, index: &PackIndex) -> Result<()> {
        ensure!(
            self.pool.is_some() && !self.inspecting,
            "missing binary storage"
        );
        Self::validate_name(&index.name)?;
        self.invalidate_index()?;
        let encoded = encode(index)?;
        let checksum = digest("pack-reference", &encoded);
        atomic(
            &self.root.join("xorbs").join(format!("{}.ref", index.name)),
            &encode(&(checksum, encoded))?,
        )?;
        self.index_reference(index)
    }
    pub fn pack_index(&self, name: &str) -> Result<Option<PackIndex>> {
        Self::validate_name(name)?;
        let record = self.root.join("xorbs").join(format!("{name}.ref"));
        if !record.try_exists()? {
            return Ok(None);
        }
        let (checksum, encoded): (String, Vec<u8>) = decode(&fs::read(record)?)?;
        ensure!(
            digest("pack-reference", &encoded) == checksum,
            "invalid pack reference"
        );
        let index: PackIndex = decode(&encoded)?;
        ensure!(index.name == name, "reference name mismatch");
        Ok(Some(index))
    }
    pub fn rebuild(&self) -> Result<()> {
        ensure!(!self.inspecting, "read-only inspection");
        self.invalidate_index()?;
        let mut t = self.index.0.write_txn()?;
        self.index.1.clear(&mut t)?;
        t.commit()?;
        for n in self.packs()? {
            if let Some(index) = self.pack_index(&n)? {
                self.index_reference(&index)?;
            } else {
                self.index_pack(&n, &self.pack(&n)?)?
            }
        }
        Ok(())
    }
    pub fn locate(&self, id: &str) -> Result<Option<String>> {
        if let Some(name) = self.small.lock().unwrap().locate(id) {
            return Ok(Some(name));
        }
        Ok(self
            .index
            .get(&hash(id)?.0)?
            .map(String::from_utf8)
            .transpose()?)
    }
    pub fn put(&self, b: &[u8]) -> Result<String> {
        ensure!(!self.inspecting, "read-only inspection");
        self.invalidate_index()?;
        let r = Reader::open(b)?;
        for id in r.ids() {
            r.read(id, None)?;
        }
        let name = if self.root.join("cluster.cbor").exists() {
            format!("{}.{:032x}.xorb", r.id, 0)
        } else {
            filename(r.id)?
        };
        atomic(&self.root.join("xorbs").join(&name), b)?;
        #[cfg(test)]
        crash::point("xorb");
        self.index_pack(&name, b)?;
        Ok(name)
    }
    pub fn ingest(&self, data: &[u8]) -> Result<Vec<(String, u64)>> {
        let mut chunks = vec![];
        let mut w = Writer::new(false, &[])?;
        let mut size = 0;
        for (range, id) in vcs_chunk::chunks(data) {
            let key = id.to_string();
            chunks.push((key.clone(), range.len() as u64));
            if self.locate(&key)?.is_none() {
                size += range.len();
                w.add(&data[range], None)?;
                if size >= 16 << 20 {
                    self.put(&w.finish().1)?;
                    w = Writer::new(false, &[])?;
                    size = 0
                }
            }
        }
        if size > 0 {
            let bytes = w.finish().1;
            if !(self.recording
                && data.len() <= 64 << 10
                && self.small.lock().unwrap().stage(size, &bytes)?)
            {
                self.put(&bytes)?;
            }
        }
        Ok(chunks)
    }
    pub fn read(&self, chunks: &[(String, u64)]) -> Result<Vec<u8>> {
        let mut groups = BTreeMap::<String, Vec<_>>::new();
        let mut total = 0usize;
        for (id, len) in chunks {
            ensure!((1..=1048576).contains(len));
            groups
                .entry(self.locate(id)?.context("missing chunk")?)
                .or_default()
                .push((total, hash(id)?, *len as usize));
            total = total.checked_add(*len as usize).context("size overflow")?;
        }
        let mut out = vec![];
        out.try_reserve_exact(total)?;
        out.resize(total, 0);
        for (name, items) in groups {
            let bytes = self.pack(&name)?;
            let reader = Reader::open(&bytes)?;
            for (at, id, len) in items {
                let v = reader.read(id, None)?;
                ensure!(v.len() == len);
                out[at..at + len].copy_from_slice(&v)
            }
        }
        Ok(out)
    }
    pub fn scrub(&self) -> Result<()> {
        for n in self.packs()? {
            let b = self.pack(&n)?;
            if let Some(index) = self.pack_index(&n)? {
                let actual = PackIndex::new(n, &b)?;
                ensure!(
                    actual.size == index.size && actual.frames == index.frames,
                    "pack reference differs from verified content"
                );
            }
            let r = Reader::open(&b)?;
            for id in r.ids() {
                r.read(id, None)?;
            }
        }
        Ok(())
    }
    /// Replacement must be durable before the old physical name is moved
    /// out of the active namespace. The caller serializes the final mark check.
    pub fn retire(&self, candidate: Candidate, current: &BTreeSet<String>) -> Result<bool> {
        ensure!(!self.inspecting, "read-only inspection");
        self.invalidate_index()?;
        if !candidate.discard.is_disjoint(current) {
            return Ok(false);
        }
        if let Some(bytes) = candidate.replacement {
            self.put(&bytes)?;
        }
        let name = candidate.name;
        let packs = self.root.join("xorbs");
        let trash = self.root.join("trash");
        fs::create_dir_all(&trash)?;
        let mut t = self.index.0.write_txn()?;
        for id in candidate.discard {
            let key = hash(&id)?;
            if self.index.1.get(&t, &key.0)? == Some(name.as_bytes()) {
                self.index.1.delete(&mut t, &key.0)?;
            }
        }
        t.commit()?;
        fs::rename(packs.join(&name), trash.join(&name))?;
        sync(&packs)?;
        sync(&trash)?;
        fs::remove_file(trash.join(&name))?;
        Ok(true)
    }
    pub fn gc(&self, live: &BTreeSet<String>) -> Result<usize> {
        for id in live {
            ensure!(self.locate(id)?.is_some(), "missing live chunk")
        }
        let mut removed = 0;
        for n in self.packs()? {
            if let Some(candidate) = Candidate::prepare(&self.root, n, live)? {
                removed += self.retire(candidate, live)? as usize;
            }
        }
        Ok(removed)
    }
}

/// Prepared off the publication lock. Private fields prevent callers from
/// constructing an unchecked list of chunks to discard.
pub struct Candidate {
    name: String,
    discard: BTreeSet<String>,
    replacement: Option<Vec<u8>>,
}
impl Candidate {
    pub fn prepare(root: &Path, name: String, mark: &BTreeSet<String>) -> Result<Option<Self>> {
        let b = Store::read_pack(root, &name)?;
        let r = Reader::open(&b)?;
        let (keep, drop): (Vec<_>, Vec<_>) = r.ids().partition(|i| mark.contains(&i.to_string()));
        if drop.is_empty() {
            return Ok(None);
        }
        let replacement = if keep.is_empty() {
            None
        } else {
            let mut w = Writer::new(true, &[])?;
            for id in keep {
                w.add(&r.read(id, None)?, None)?;
            }
            Some(w.finish().1)
        };
        Ok(Some(Self {
            name,
            discard: drop.into_iter().map(|x| x.to_string()).collect(),
            replacement,
        }))
    }
}

#[cfg(test)]
mod crash {
    use super::*;
    use std::process::{Command, exit};
    pub fn selected(name: &str) -> bool {
        std::env::var("VCS_TEST_STOP").as_deref() == Ok(name)
    }
    pub fn point(name: &str) {
        if selected(name) {
            exit(77)
        }
    }

    #[test]
    fn subprocess() -> Result<()> {
        let Some(root) = std::env::var_os("VCS_TEST_ROOT") else {
            return Ok(());
        };
        if std::env::var_os("VCS_TEST_SMALL").is_some() {
            if selected("xorb") {
                Store::open(Path::new(&root))?;
            } else {
                let mut s = Store::open_record(Path::new(&root))?;
                let chunks = s.ingest(&[99; 9542])?;
                s.commit_delta(&encode(&chunks)?)?;
            }
            panic!("journal interruption did not fire");
        }
        let mut store = Store::open(Path::new(&root))?;
        let chunks = store.ingest(&vec![99; 200000])?;
        if std::env::var_os("VCS_TEST_DELTA").is_some() {
            store.commit_delta(&encode(&chunks)?)?;
        } else if selected("before-rotation") || selected("after-rotation") {
            store.checkpoint(&chunks)?;
        } else {
            store.commit(&chunks)?;
        }
        panic!("test interruption did not fire")
    }

    #[test]
    fn journal_pack_restart() -> Result<()> {
        for stop in ["torn", "journal", "witness", "xorb"] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let expected = if stop == "torn" { 1 } else { 99 };
            {
                let mut s = Store::open_record(root)?;
                s.commit(&Vec::<(String, u64)>::new())?;
                let chunks = s.ingest(&[if stop == "xorb" { 99 } else { 1 }; 9542])?;
                s.commit_delta(&encode(&chunks)?)?;
                s.clean()?;
                assert!(s.packs()?.is_empty());
            }
            let status = Command::new(std::env::current_exe()?)
                .args(["--exact", "crash::subprocess"])
                .env("VCS_TEST_STOP", stop)
                .env("VCS_TEST_ROOT", root)
                .env("VCS_TEST_SMALL", "1")
                .status()?;
            assert_eq!(status.code(), Some(77));
            for inspect in [true, false, false] {
                let mut s = if inspect {
                    Store::inspect(root)?
                } else {
                    Store::open(root)?
                };
                let chunks: Vec<(String, u64)> = s.replay(|state, b| {
                    *state = decode(b)?;
                    Ok(())
                })?;
                assert_eq!(s.read(&chunks)?, vec![expected; 9542]);
                if !inspect {
                    s.checkpoint(&chunks)?;
                    s.rebuild()?;
                    s.scrub()?;
                    assert_eq!(s.read(&chunks)?, vec![expected; 9542]);
                }
                s.clean()?;
            }
        }
        Ok(())
    }
    #[test]
    fn repeated_index_publication() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path())?;
        store.commit(&1)?;
        let marker = dir.path().join("control.clean");
        for i in 1..4 {
            store.clean()?;
            store.commit_delta(&[i])?;
            assert!(marker.exists());
            store.ingest(&vec![i; 2048])?;
            assert!(!marker.exists());
        }
        Ok(())
    }
    #[test]
    fn delta_restart() -> Result<()> {
        for stop in ["torn", "journal", "witness"] {
            let dir = tempfile::tempdir()?;
            {
                let mut s = Store::open(dir.path())?;
                let old = s.ingest(&vec![1; 200000])?;
                s.commit(&old)?;
                s.clean()?;
            }
            let status = Command::new(std::env::current_exe()?)
                .args(["--exact", "crash::subprocess"])
                .env("VCS_TEST_STOP", stop)
                .env("VCS_TEST_ROOT", dir.path())
                .env("VCS_TEST_DELTA", "1")
                .status()?;
            assert_eq!(status.code(), Some(77));
            let mut s = Store::open(dir.path())?;
            let chunks: Vec<(String, u64)> = s.replay(|state, b| {
                *state = decode(b)?;
                Ok(())
            })?;
            assert_eq!(
                s.read(&chunks)?,
                vec![if stop == "torn" { 1 } else { 99 }; 200000]
            );
            assert_eq!(s.state::<Vec<(String, u64)>>().is_err(), stop != "torn");
            s.checkpoint(&chunks)?;
            assert_eq!(s.state::<Vec<(String, u64)>>()?, chunks);
        }
        Ok(())
    }

    #[test]
    fn restart_matrix() -> Result<()> {
        for stop in [
            "xorb",
            "metadata",
            "torn",
            "journal",
            "witness",
            "control",
            "mapfull",
            "before-rotation",
            "after-rotation",
        ] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            {
                let mut s = Store::open(root)?;
                let chunks = s.ingest(&vec![1; 200000])?;
                s.commit(&chunks)?;
                s.clean()?;
            }
            let status = Command::new(std::env::current_exe()?)
                .args(["--exact", "crash::subprocess", "--nocapture"])
                .env("VCS_TEST_STOP", stop)
                .env("VCS_TEST_ROOT", root)
                .status()?;
            assert_eq!(status.code(), Some(77), "{stop}");
            let s = Store::open(root)?;
            let committed = matches!(
                stop,
                "journal"
                    | "witness"
                    | "control"
                    | "mapfull"
                    | "before-rotation"
                    | "after-rotation"
            );
            assert_eq!(s.head.seq, if committed { 2 } else { 1 }, "{stop}");
            let chunks: Vec<(String, u64)> = s.state()?;
            assert_eq!(
                s.read(&chunks)?,
                vec![if committed { 99 } else { 1 }; 200000]
            );
            s.scrub()?;
        }
        Ok(())
    }
}
