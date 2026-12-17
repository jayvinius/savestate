//! Durable membership and application cursor. The log retains the whole suffix
//! after bootstrap, so a lagging member can recover without snapshot transfer.
use super::*;
use raft::{
    GetEntriesContext, RaftState, Storage, StorageError,
    eraftpb::{Entry, HardState, Snapshot},
};
use rusqlite::{Connection, params};

pub struct Log(Connection, std::path::PathBuf, usize);

fn io(e: impl std::fmt::Display) -> raft::Error {
    raft::Error::Store(StorageError::Other(Box::new(std::io::Error::other(
        e.to_string(),
    ))))
}
impl Log {
    pub fn create(root: &Path, cfg: &Config) -> Result<()> {
        let db = Connection::open(root.join("raft.db"))?;
        db.execute_batch("PRAGMA synchronous=FULL;
            CREATE TABLE raft (pk INTEGER PRIMARY KEY CHECK(pk=1), identity TEXT, hard BLOB, applied INTEGER, seq INTEGER, hash TEXT);
            CREATE TABLE entries (idx INTEGER PRIMARY KEY, term INTEGER, entry BLOB);")?;
        db.execute(
            "INSERT INTO raft VALUES (1,?1,?2,0,?3,?4)",
            params![
                cfg.identity()?,
                HardState::default().encode_to_vec(),
                i64::try_from(cfg.seq)?,
                cfg.hash
            ],
        )?;
        Ok(())
    }
    pub fn open(root: &Path, cfg: &Config) -> Result<Self> {
        ensure!(valid_width(cfg.peers.len()), "invalid peer count");
        let db = Connection::open_with_flags(
            root.join("raft.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")?;
        let identity: String = db.query_row("SELECT identity FROM raft", [], |r| r.get(0))?;
        ensure!(identity == cfg.identity()?, "voter identity mismatch");
        db.execute_batch("CREATE TABLE IF NOT EXISTS packs (idx INTEGER PRIMARY KEY, name TEXT NOT NULL, bytes INTEGER NOT NULL)")?;
        // Only new or pre-membership databases inherit the initial voter IDs.
        // A missing roster on an upgraded voter is a fault, never a reset.
        match db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? {
            0 => {
                ensure!(
                    cfg.id > 0 && cfg.id <= cfg.peers.len() as u64,
                    "replacement has no membership version"
                );
                let tx = db.unchecked_transaction()?;
                tx.execute_batch("CREATE TABLE membership (id INTEGER PRIMARY KEY CHECK(id=1), roster BLOB NOT NULL); PRAGMA user_version=1;")?;
                tx.execute(
                    "INSERT INTO membership VALUES(1,?1)",
                    [encode(&Roster::initial(cfg.peers.len()))?],
                )?;
                tx.commit()?;
            }
            1 => {}
            2 if cfg.storage.is_some() => ensure!(
                db.table_exists(None, "pool_inventory")?,
                "missing pack inventory"
            ),
            _ => bail!("unsupported membership format"),
        }
        if cfg.storage.is_some() && !db.table_exists(None, "pool_inventory")? {
            // Seed once on bootstrap or upgrade. Future names are recorded
            // atomically with the applied cursor, including interrupted commits.
            let tx = db.unchecked_transaction()?;
            tx.execute_batch("CREATE TABLE pool_inventory(name TEXT PRIMARY KEY NOT NULL); PRAGMA user_version=2;")?;
            for entry in fs::read_dir(root.join("xorbs"))? {
                let name = entry?.file_name();
                if let Some(name) = name.to_str().and_then(|s| s.strip_suffix(".ref")) {
                    ensure!(name.ends_with(".xorb"));
                    tx.execute("INSERT INTO pool_inventory VALUES(?1)", [name])?;
                }
            }
            tx.commit()?;
        }
        Ok(Self(db, root.to_owned(), cfg.peers.len()))
    }
    pub fn roster(&self) -> Result<Roster> {
        let bytes: Vec<u8> =
            self.0
                .query_row("SELECT roster FROM membership WHERE id=1", [], |r| r.get(0))?;
        let roster: Roster = vcs_store::decode(&bytes)?;
        roster.check()?;
        ensure!(roster.width() == self.2, "peer and roster sizes differ");
        Ok(roster)
    }
    pub fn membership(&self, index: u64, roster: &Roster) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        ensure!(
            tx.execute(
                "UPDATE membership SET roster=?1 WHERE id=1",
                [encode(roster)?]
            )? == 1
        );
        ensure!(
            tx.execute(
                "UPDATE raft SET applied=?1 WHERE applied=?2",
                params![i64::try_from(index)?, i64::try_from(index - 1)?]
            )? == 1
        );
        tx.commit()?;
        Ok(())
    }
    pub fn cursor(&self) -> Result<(u64, u64, String)> {
        Ok(self
            .0
            .query_row("SELECT applied, seq, hash FROM raft", [], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get(2)?,
                ))
            })?)
    }
    pub fn applied(
        &self,
        entry: &Entry,
        seq: u64,
        hash: String,
        pack: Option<(usize, String)>,
        reference: Option<&str>,
    ) -> Result<()> {
        let idx = i64::try_from(entry.index)?;
        let tx = self.0.unchecked_transaction()?;
        if let Some(name) = reference {
            tx.execute("INSERT OR IGNORE INTO pool_inventory VALUES(?1)", [name])?;
        }
        // The immutable pack and its journal witness are durable now. Keep a
        // reference in the replay log instead of a second copy of every asset.
        if let Some((cut, name)) = pack {
            let mut small = entry.clone();
            small.data.truncate(cut);
            tx.execute(
                "UPDATE entries SET entry=?1 WHERE idx=?2",
                params![small.encode_to_vec(), idx],
            )?;
            tx.execute(
                "INSERT INTO packs VALUES (?1,?2,?3)",
                params![idx, name, i64::try_from(entry.data.len() - cut)?],
            )?;
        }
        tx.execute(
            "UPDATE raft SET applied=?1, seq=?2, hash=?3",
            params![idx, i64::try_from(seq)?, hash],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn save(&self, entries: &[Entry], hard: Option<&HardState>) -> Result<()> {
        if entries.is_empty() && hard.is_none() {
            return Ok(());
        }
        let tx = self.0.unchecked_transaction()?;
        if let Some(first) = entries.first() {
            ensure!(
                first.index > self.initial_state()?.hard_state.commit,
                "attempt to overwrite committed log"
            );
            tx.execute(
                "DELETE FROM entries WHERE idx>=?1",
                [i64::try_from(first.index)?],
            )?;
            for e in entries {
                tx.execute(
                    "INSERT INTO entries VALUES (?1,?2,?3)",
                    params![
                        i64::try_from(e.index)?,
                        i64::try_from(e.term)?,
                        e.encode_to_vec()
                    ],
                )?;
            }
        }
        if let Some(h) = hard {
            tx.execute("UPDATE raft SET hard=?1", [h.encode_to_vec()])?;
        }
        tx.commit()?;
        Ok(())
    }
}
impl Storage for Log {
    fn initial_state(&self) -> raft::Result<RaftState> {
        let raw: Vec<u8> = self
            .0
            .query_row("SELECT hard FROM raft", [], |r| r.get(0))
            .map_err(io)?;
        Ok(RaftState::new(
            HardState::decode(raw.as_slice()).map_err(io)?,
            (self.roster().map_err(io)?.voters(), vec![]).into(),
        ))
    }
    fn entries(
        &self,
        low: u64,
        high: u64,
        limit: impl Into<Option<u64>>,
        _: GetEntriesContext,
    ) -> raft::Result<Vec<Entry>> {
        let mut stmt = self
            .0
            .prepare_cached("SELECT entry,name,bytes FROM entries LEFT JOIN packs USING(idx) WHERE idx>=?1 AND idx<?2 ORDER BY idx")
            .map_err(io)?;
        let mut rows = stmt
            .query(params![
                i64::try_from(low).map_err(io)?,
                i64::try_from(high).map_err(io)?
            ])
            .map_err(io)?;
        let mut out = Vec::new();
        let mut size = 0u64;
        let max = limit.into().unwrap_or(u64::MAX);
        while let Some(row) = rows.next().map_err(io)? {
            let raw: Vec<u8> = row.get(0).map_err(io)?;
            let len = row.get::<_, Option<i64>>(2).map_err(io)?.unwrap_or(0) as u64;
            size = size.saturating_add(raw.len() as u64).saturating_add(len);
            if !out.is_empty() && size > max {
                return Ok(out);
            }
            let mut entry = Entry::decode(raw.as_slice()).map_err(io)?;
            if let Some(name) = row.get::<_, Option<String>>(1).map_err(io)? {
                let data = Store::read_pack(&self.1, &name).map_err(io)?;
                if data.len() as u64 != len {
                    return Err(io("pack size changed"));
                }
                entry.data.extend(data);
            }
            if entry.index != low + out.len() as u64 {
                return Err(StorageError::Unavailable.into());
            }
            out.push(entry);
        }
        if out.len() as u64 != high - low {
            return Err(StorageError::Unavailable.into());
        }
        Ok(out)
    }
    fn term(&self, index: u64) -> raft::Result<u64> {
        if index == 0 {
            return Ok(0);
        }
        self.0
            .query_row(
                "SELECT term FROM entries WHERE idx=?1",
                [i64::try_from(index).map_err(io)?],
                |r| r.get::<_, i64>(0).map(|v| v as u64),
            )
            .map_err(|e| {
                if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                    StorageError::Unavailable.into()
                } else {
                    io(e)
                }
            })
    }
    fn first_index(&self) -> raft::Result<u64> {
        Ok(1)
    }
    fn last_index(&self) -> raft::Result<u64> {
        self.0
            .query_row("SELECT coalesce(max(idx),0) FROM entries", [], |r| {
                r.get::<_, i64>(0).map(|v| v as u64)
            })
            .map_err(io)
    }
    fn snapshot(&self, _: u64, _: u64) -> raft::Result<Snapshot> {
        Err(StorageError::SnapshotTemporarilyUnavailable.into())
    }
}

// Pin a WAL read transaction while holding the same lock as journal apply.
// Copy its immutable view after releasing that lock so the pair keeps writing.
pub(super) struct Seed {
    db: Connection,
    applied: u64,
    hard: HardState,
}
impl Seed {
    pub fn capture(s: &Store, roster: Roster) -> Result<Self> {
        let db = Connection::open_with_flags(
            s.root.join("raft.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.execute_batch("BEGIN DEFERRED")?;
        let (applied, seq, hash, hard, bytes): (i64, i64, String, Vec<u8>, Vec<u8>) = db
            .query_row(
                "SELECT applied,seq,hash,hard,roster FROM raft CROSS JOIN membership",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        ensure!(
            vcs_store::decode::<Roster>(&bytes)? == roster && roster.vacant.is_some(),
            "membership changed"
        );
        ensure!(
            u64::try_from(seq)? == s.head.seq && hash == s.head.hash.to_string(),
            "voter and repository disagree"
        );
        let mut hard = HardState::decode(hard.as_slice())?;
        let applied = u64::try_from(applied)?;
        ensure!(hard.commit >= applied && applied > 0);
        // New voter has never voted. Only carry the fully applied prefix.
        hard.vote = 0;
        hard.commit = applied;
        Ok(Self { db, applied, hard })
    }
    pub fn copy(self, dir: &Path, config: &Config) -> Result<()> {
        let mut dest = Connection::open(dir.join("raft.db"))?;
        let backup = rusqlite::backup::Backup::new(&self.db, &mut dest)?;
        backup.run_to_completion(256, Duration::from_millis(1), None)?;
        drop(backup);
        drop(self.db);
        dest.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;",
        )?;
        let tx = dest.transaction()?;
        tx.execute(
            "DELETE FROM entries WHERE idx>?1",
            [i64::try_from(self.applied)?],
        )?;
        ensure!(
            tx.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))?
                == i64::try_from(self.applied)?,
            "incomplete log"
        );
        tx.execute(
            "UPDATE raft SET identity=?1,hard=?2",
            params![config.identity()?, self.hard.encode_to_vec()],
        )?;
        tx.commit()?;
        ensure!(
            dest.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? == "ok",
            "bad replacement database"
        );
        dest.close().map_err(|(_, err)| err)?;
        vcs_store::sync(dir)
    }
}

impl Log {
    pub(super) fn verify(&self, s: &Store) -> Result<()> {
        let (applied, seq, chain) = self.cursor()?;
        let hard = self.initial_state()?.hard_state;
        ensure!(
            applied <= hard.commit && hard.commit <= self.last_index()?,
            "invalid committed range"
        );
        ensure!(
            (seq == s.head.seq && chain == s.head.hash.to_string())
                || (seq + 1 == s.head.seq && applied < hard.commit),
            "journal and voter disagree"
        );
        if s.pool.is_some() {
            let mut refs = self.0.prepare("SELECT name FROM pool_inventory")?;
            let mut rows = refs.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                ensure!(
                    s.pack_index(&name)?.is_some(),
                    "missing committed reference {name}"
                );
            }
        }
        let mut roster = Roster::initial(self.2);
        let mut last_term = 0;
        let mut stmt = self.0.prepare(
            "SELECT idx,term,entry,name,bytes FROM entries LEFT JOIN packs USING(idx) ORDER BY idx",
        )?;
        let mut rows = stmt.query([])?;
        let mut idx = 0;
        while let Some(row) = rows.next()? {
            idx += 1u64;
            let raw: Vec<u8> = row.get(2)?;
            let e = Entry::decode(raw.as_slice())?;
            ensure!(
                idx == e.index
                    && i64::try_from(idx)? == row.get::<_, i64>(0)?
                    && last_term <= e.term
                    && i64::try_from(e.term)? == row.get::<_, i64>(1)?
                    && e.term <= hard.term,
                "invalid raft entry {idx}"
            );
            last_term = e.term;
            if let Some(name) = row.get::<_, Option<String>>(3)? {
                ensure!(
                    idx <= applied && Path::new(&name).file_name() == Some(name.as_ref()),
                    "invalid pack reference"
                );
                ensure!(
                    i64::try_from(fs::metadata(s.root.join("xorbs").join(name))?.len())?
                        == row.get::<_, i64>(4)?,
                    "invalid pack size"
                );
            }
            if idx <= applied && e.get_entry_type() == raft::eraftpb::EntryType::EntryConfChange {
                roster = roster.changed(&ConfChange::decode(e.data.as_slice())?)?;
            }
        }
        ensure!(
            roster == self.roster()?,
            "membership diverged from committed log"
        );
        Ok(())
    }
}

// The cursor and the pointer to the authoritative pool change commit together.
// storage.cbor is a crash-recoverable cache after the first online expansion.
impl Log {
    pub(super) fn expand(&self, index: u64) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS active_pool (pk INTEGER PRIMARY KEY CHECK(pk=1), idx INTEGER NOT NULL)")?;
        let i = i64::try_from(index)?;
        tx.execute("INSERT OR REPLACE INTO active_pool VALUES(1,?1)", [i])?;
        ensure!(
            tx.execute(
                "UPDATE raft SET applied=?1 WHERE applied=?2",
                params![i, i - 1]
            )? == 1
        );
        tx.commit()?;
        Ok(())
    }
}
pub(super) fn restore_pool(root: &Path, id: &str) -> Result<()> {
    let db = Connection::open_with_flags(
        root.join("raft.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    if !db.table_exists(None, "active_pool")? {
        return Ok(());
    }
    let (idx,bytes):(i64,Vec<u8>)=db.query_row("SELECT p.idx,e.entry FROM active_pool p JOIN entries e ON e.idx=p.idx CROSS JOIN raft WHERE p.idx<=raft.applied",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let entry = Entry::decode(bytes.as_slice())?;
    ensure!(entry.index == u64::try_from(idx)?);
    let data = entry
        .data
        .strip_prefix(expand::PREFIX)
        .context("missing committed pool record")?;
    ensure!(storage::Pool::parse(data)?.id == id, "wrong committed pool");
    let path = root.join("storage.cbor");
    if !path.try_exists()? || fs::read(&path)? != data {
        atomic(&path, data)?;
    }
    Ok(())
}
