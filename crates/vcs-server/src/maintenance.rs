//! Snapshot boundaries, pack pins and compaction publication.
use super::*;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};
use vcs_store::Candidate;

#[derive(Default)]
pub struct Maintenance {
    collecting: bool,
    backup: Option<BTreeSet<String>>,
    leases: BTreeMap<String, Instant>,
}
impl Maintenance {
    pub fn lease(&mut self, names: &[String]) {
        let now = Instant::now();
        self.leases.retain(|_, until| *until > now);
        for name in names {
            self.leases
                .insert(name.clone(), now + Duration::from_secs(300));
        }
    }
    fn pinned(&self, name: &str) -> bool {
        self.backup.as_ref().is_some_and(|set| set.contains(name))
            || self.leases.get(name).is_some_and(|t| *t > Instant::now())
    }
}

pub(crate) struct Boundary {
    root: PathBuf,
    seq: u64,
    chain: String,
    files: Vec<(String, Vec<u8>)>,
    packs: BTreeSet<String>,
    pool: Option<vcs_store::StoragePool>,
    meta: Vec<PathBuf>,
}
impl Boundary {
    pub(crate) fn capture(store: &Store) -> Result<Self> {
        let mut files = vec![];
        for file in [
            "journal",
            "commit.witness.a",
            "commit.witness.b",
            "cert.pem",
            "key.pem",
        ] {
            let p = store.root.join(file);
            if p.exists() {
                files.push((file.to_string(), fs::read(p)?));
            }
        }
        let mut meta = vec![];
        for e in fs::read_dir(store.root.join("meta"))? {
            let p = e?.path();
            if p.extension().is_some_and(|ext| ext == "mpack") {
                meta.push(p)
            }
        }
        Ok(Self {
            root: store.root.clone(),
            seq: store.head.seq,
            chain: store.head.hash.to_string(),
            files,
            packs: store.packs()?.into_iter().collect(),
            pool: store.pool.clone(),
            meta,
        })
    }
    pub(crate) fn copy(&self, to: &Path) -> Result<()> {
        self.write(to, false)
    }
    pub(crate) fn stage(&self, to: &Path) -> Result<()> {
        self.write(to, true)
    }
    fn write(&self, to: &Path, voter: bool) -> Result<()> {
        ensure!(!to.exists(), "destination exists");
        if voter {
            let parent = to.parent().context("missing destination parent")?;
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if !parent.exists() {
                builder.create(parent)?;
            }
            ensure!(
                parent.symlink_metadata()?.is_dir(),
                "invalid replacements directory"
            );
            builder.create(to)?;
            atomic(&to.join("STAGING"), b"voter recovery incomplete")?;
        }
        fs::create_dir_all(to.join("xorbs"))?;
        fs::create_dir_all(to.join("meta"))?;
        if voter && self.pool.is_some() {
            atomic(
                &to.join("storage.cbor"),
                &fs::read(self.root.join("storage.cbor"))?,
            )?;
        }
        for name in &self.packs {
            let reference = PathBuf::from("xorbs").join(format!("{name}.ref"));
            if voter && self.root.join(&reference).is_file() {
                atomic(&to.join(&reference), &fs::read(self.root.join(&reference))?)?;
                continue;
            }
            let b = Store::load_pack(&self.root, name, self.pool.as_ref())?;
            let reader = Reader::open(&b)?;
            for id in reader.ids() {
                reader.read(id, None)?;
            }
            atomic(&to.join("xorbs").join(name), &b)?;
        }
        for p in &self.meta {
            let bytes = fs::read(p)?;
            ensure!(
                Some(vcs_store::digest("vcs.state", &bytes).as_str())
                    == p.file_stem().and_then(|v| v.to_str()),
                "metadata checksum"
            );
            atomic(&to.join("meta").join(p.file_name().unwrap()), &bytes)?;
        }
        for (name, data) in &self.files {
            atomic(&to.join(name), data)?
        }
        if !voter {
            atomic(&to.join("COMPLETE"), self.chain.as_bytes())?;
        }
        vcs_store::sync(
            to.parent()
                .unwrap()
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from("."))
                .as_path(),
        )
    }
}
pub fn snapshot(s: &Store, to: &Path) -> Result<()> {
    Boundary::capture(s)?.copy(to)
}
fn backup(shared: &Shared) -> Result<String> {
    let snap = {
        let mut srv = shared.lock().unwrap();
        ensure!(
            srv.maintenance.backup.is_none(),
            "backup already in progress"
        );
        let snap = Boundary::capture(&srv.store)?;
        srv.maintenance.backup = Some(snap.packs.clone());
        snap
    };
    let to = snap.root.join("backups").join(random());
    let result = snap.copy(&to);
    let mut srv = shared.lock().unwrap();
    srv.maintenance.backup = None;
    result?;
    ensure!(!srv.poisoned && !srv.store.root.join("rollback").exists());
    let path = to.canonicalize()?.display().to_string();
    // A backup is local to this voter. Recording its path in replicated
    // state would give other voters a nonexistent backup and fork the journal.
    if srv.store.root.join("cluster.cbor").exists() {
        atomic(
            &srv.store.root.join("local-backup.cbor"),
            &encode(&(snap.seq, &path))?,
        )?;
        return Ok(path);
    }
    let mut h = srv.state.clone();
    h.backup_seq = snap.seq;
    h.backup_path = path.clone();
    h.chain
        .insert(srv.store.head.seq, srv.store.head.hash.to_string());
    srv.poisoned = true;
    srv.store.commit(&h)?;
    srv.state = h;
    srv.poisoned = false;
    Ok(path)
}
pub(super) fn collect(shared: &Shared) -> Result<String> {
    let (root, names, mark) = {
        let mut srv = shared.lock().unwrap();
        ensure!(!srv.maintenance.collecting, "GC already active");
        let names = srv.store.packs()?;
        srv.maintenance.collecting = true;
        (srv.store.root.clone(), names, srv.state.live())
    };
    let result = (|| -> Result<String> {
        let mut count = 0usize;
        for name in names {
            let Some(candidate) = Candidate::prepare(&root, name.clone(), &mark)? else {
                continue;
            };
            let srv = shared.lock().unwrap();
            ensure!(!srv.poisoned && !srv.state.frozen && !root.join("rollback").exists());
            if srv.maintenance.pinned(&name) {
                continue;
            }
            // Include all intervening publications and negotiations, even
            // references to chunks that were unreachable at mark time.
            count += srv.store.retire(candidate, &srv.state.live())? as usize;
        }
        Ok(count.to_string())
    })();
    shared.lock().unwrap().maintenance.collecting = false;
    result
}
pub fn dispatch(shared: Shared, op: &str, b: &[u8], sig: &str) -> Result<Vec<u8>> {
    if op == "xorbs" {
        return download(&shared, b, sig);
    }
    let bytes = shared.lock().unwrap().apply(op, b, sig)?;
    let message = match op {
        "admin/backup" => backup(&shared)?,
        "admin/gc" => collect(&shared)?,
        _ => return Ok(bytes),
    };
    let mut r: Reply = vcs_store::decode(&bytes)?;
    let s = shared.lock().unwrap();
    r.message = message;
    r.seq = s.store.head.seq;
    r.chain = s.store.head.hash.to_string();
    r.proof = receipt(&s.secret, &r.incarnation, r.seq, &r.chain)?;
    encode(&r)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_during_backup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut s = Store::open(&tmp.path().join("source"))?;
        let payload = s.ingest(&vec![7; 64000])?;
        s.commit(&payload)?;
        let snap = Boundary::capture(&s)?;
        let next = s.ingest(&vec![9; 65000])?;
        s.commit(&next)?;
        let target = tmp.path().join("copy");
        snap.copy(&target)?;
        let restored = Store::open(&target)?;
        let chunks: Vec<(String, u64)> = restored.state()?;
        assert_eq!(chunks, payload);
        assert_eq!(restored.head.seq, 1);
        assert_eq!(restored.read(&chunks)?, vec![7; 64000]);
        assert!(restored.locate(&next[0].0)?.is_none());
        Ok(())
    }
}

#[derive(Debug)]
pub struct MissingBackup;
impl std::fmt::Display for MissingBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "back up this pin before eviction and connect to the member holding that backup"
        )
    }
}
impl std::error::Error for MissingBackup {}

pub fn covers_pin(s: &Store, h: &Hub, pin_seq: u64) -> Result<()> {
    let (seq, path): (u64, String) = if s.root.join("cluster.cbor").exists() {
        let local = fs::read(s.root.join("local-backup.cbor")).map_err(|_| MissingBackup)?;
        vcs_store::decode(&local)?
    } else {
        (h.backup_seq, h.backup_path.clone())
    };
    if path.is_empty() || seq < pin_seq {
        return Err(MissingBackup.into());
    }
    let manifest =
        fs::read_to_string(Path::new(&path).join("COMPLETE")).map_err(|_| MissingBackup)?;
    ensure!(
        if seq == s.head.seq {
            manifest == s.head.hash.to_string()
        } else {
            h.chain.get(&seq) == Some(&manifest)
        },
        "backup chain mismatch"
    );
    Ok(())
}
