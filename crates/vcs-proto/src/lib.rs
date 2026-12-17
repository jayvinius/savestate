use anyhow::{Result, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use vcs_dag::{Commit, Id};
use vcs_store::{encode, random};
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct AgentGrant {
    pub role: String,
    pub expires: u64,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Task {
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub layers: Vec<(String, usize)>,
    pub id: String,
    pub owner: String,
    pub title: String,
    pub paths: Vec<String>,
    pub expires: u64,
    pub version: String,
    pub reviewer: String,
    pub tip: String,
    pub revision: String,
    pub verdict: String,
    pub note: String,
    pub closed: bool,
    pub stream: String,
}
pub type Locks = Map<String, (Id, u64)>;
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Session {
    #[serde(default)]
    pub parts: Vec<(Id, u64)>,
    #[serde(default)]
    pub stream: String,
    pub owner: Id,
    #[serde(default)]
    pub device: Id,
    #[serde(default)]
    pub wanted: Set<Id>,
    pub base: Id,
    pub chunks: Set<Id>,
    pub expires: u64,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Anchor {
    pub path: String,
    pub line: usize,
    pub content: String,
    pub blob: Id,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Event {
    #[serde(default)]
    pub anchor: Option<Anchor>,
    pub user: Id,
    pub version: Id,
    pub action: String,
    pub text: String,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Stream {
    pub head: Commit,
    pub history: Vec<Commit>,
    pub labels: Map<String, Id>,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Hub {
    #[serde(default)]
    pub agents: Map<String, AgentGrant>,
    #[serde(default)]
    pub tasks: Map<String, Task>,
    #[serde(default)]
    pub streams: Map<String, Stream>,
    #[serde(default)]
    pub shelves: Map<String, vcs_dag::Selection>,
    #[serde(default)]
    pub review_stream: Map<String, String>,
    pub main: Commit,
    pub history: Vec<Commit>,
    #[serde(default)]
    pub labels: Map<String, Id>,
    pub users: Map<Id, String>,
    #[serde(default)]
    pub retired: Set<Id>,
    #[serde(default)]
    pub lock_devices: Map<Id, Id>,
    pub locks: Locks,
    pub generation: u64,
    pub reviews: Map<Id, Vec<Commit>>,
    pub events: Map<Id, Vec<Event>>,
    pub sessions: Map<Id, Session>,
    pub pins: Map<Id, (Id, Commit)>,
    #[serde(default)]
    pub pin_meta: Map<Id, (Id, u64)>,
    #[serde(default)]
    pub backup_path: String,
    pub receipts: Map<Id, (Id, Reply)>,
    #[serde(default)]
    pub ring: std::collections::VecDeque<(u64, Locks)>,
    pub seen: Map<Id, u64>,
    pub chain: Map<u64, Id>,
    pub frozen: bool,
    pub backup_seq: u64,
}
impl Hub {
    pub fn enrollable(&self, user: &str) -> bool {
        !user.is_empty()
            && user.len() <= 64
            && user.bytes().all(|x| x.is_ascii_alphanumeric())
            && !self.users.contains_key(user)
            && !self.retired.contains(user)
    }
    pub fn offboard(&mut self, user: &str) -> Result<()> {
        ensure!(
            user != "admin" && self.users.remove(user).is_some(),
            "unknown or protected user"
        );
        self.retired.insert(user.into());
        self.lock_devices
            .retain(|k, _| self.locks.get(k).is_some_and(|v| v.0 != user));
        self.locks.retain(|_, v| v.0 != user);
        self.sessions.retain(|_, v| v.owner != user);
        self.generation += 1;
        self.record_locks();
        Ok(())
    }

    pub fn record_locks(&mut self) {
        if self.ring.len() >= 128 {
            self.ring.pop_front();
        }
        self.ring.push_back((self.generation, self.locks.clone()));
    }
    pub fn lock_updates(&self, last: Option<u64>) -> Vec<(u64, Locks)> {
        match last {
            Some(n) if n == self.generation => vec![],
            Some(n) if n < self.generation && self.ring.front().is_some_and(|e| e.0 <= n + 1) => {
                self.ring.iter().filter(|e| e.0 > n).cloned().collect()
            }
            _ => vec![(self.generation, self.locks.clone())],
        }
    }
    pub fn live(&self) -> Set<Id> {
        let mut live = Set::new();
        let mut seen = Set::new();
        let mut visit = |c: &Commit, live: &mut Set<Id>| {
            c.tree.mark_chunks(&mut seen, live);
            for b in c.conflicts.values().flatten().flatten() {
                live.extend(b.chunks.iter().map(|x| x.0.clone()));
            }
        };
        visit(&self.main, &mut live);
        for stream in self.streams.values() {
            visit(&stream.head, &mut live);
            for c in &stream.history {
                visit(c, &mut live)
            }
        }
        for shelf in self.shelves.values() {
            shelf.live(&mut live)
        }
        for c in self
            .history
            .iter()
            .chain(self.reviews.values().flatten())
            .chain(self.pins.values().map(|x| &x.1))
        {
            visit(c, &mut live)
        }
        for s in self.sessions.values().filter(|s| s.expires >= now()) {
            live.extend(s.parts.iter().map(|x| x.0.clone()));
            live.extend(s.chunks.iter().cloned())
        }
        live
    }
    pub fn approvals(&self) -> Approvals<'_> {
        Approvals {
            hub: self,
            parents: Default::default(),
        }
    }
    pub fn approved(&self, c: &Commit) -> Result<bool> {
        Ok(self.approvals().status(c)? != ApprovalStatus::Pending)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalStatus {
    Pending,
    Current,
    Carried,
}

/// One immutable lookup context per review, inbox or landing request. Build
/// the revision index only if a prior approval needs a rebase comparison.
pub struct Approvals<'a> {
    hub: &'a Hub,
    parents: std::cell::OnceCell<std::collections::HashMap<Id, &'a Commit>>,
}
impl<'a> Approvals<'a> {
    pub fn parent(&self, c: &Commit) -> Result<Option<&'a Commit>> {
        if self.parents.get().is_none() {
            let h = self.hub;
            let mut parents = std::collections::HashMap::new();
            for revision in std::iter::once(&h.main)
                .chain(&h.history)
                .chain(
                    h.streams
                        .values()
                        .flat_map(|s| std::iter::once(&s.head).chain(&s.history)),
                )
                .chain(h.reviews.values().flatten())
            {
                parents.insert(revision.id()?, revision);
            }
            let _ = self.parents.set(parents);
        }
        Ok(self.parents.get().and_then(|p| p.get(&c.parent).copied()))
    }
    fn unchanged(&self, old: &Commit, current: &Commit) -> Result<bool> {
        if old.message != current.message
            || old.author != current.author
            || !old.conflicts.is_empty()
            || !current.conflicts.is_empty()
        {
            return Ok(false);
        }
        let (Some(a), Some(b)) = (self.parent(old)?, self.parent(current)?) else {
            return Ok(false);
        };
        if a.tree.lookup(".stackpolicy")? != b.tree.lookup(".stackpolicy")? {
            return Ok(false);
        }
        let paths = vcs_dag::changes(&a.tree, &old.tree);
        if paths != vcs_dag::changes(&b.tree, &current.tree) {
            return Ok(false);
        }
        for k in paths {
            if a.tree.lookup(&k)? != b.tree.lookup(&k)?
                || old.tree.lookup(&k)? != current.tree.lookup(&k)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub fn status(&self, c: &Commit) -> Result<ApprovalStatus> {
        use ApprovalStatus::*;
        let h = self.hub;
        let (Some(versions), Some(events)) = (h.reviews.get(&c.change), h.events.get(&c.change))
        else {
            return Ok(Pending);
        };
        if versions.last() != Some(c) {
            return Ok(Pending);
        }
        let id = c.id()?;
        let mut users = Map::new();
        // Identical commit IDs can recur after an edit and a revert. Bind each
        // vote to its submission so intervening changes cannot revive it.
        let mut submitted = 0;
        for e in events {
            match e.action.as_str() {
                "approve" if h.users.contains_key(&e.user) => {
                    users.insert(&e.user, (&e.version, submitted));
                }
                "submit" => {
                    submitted += 1;
                }
                "revoke" => {
                    users.remove(&e.user);
                }
                "abandon" => users.clear(),
                _ => {}
            }
        }
        // A reviewer who submitted this revision cannot supply its approval.
        for e in events
            .iter()
            .filter(|e| e.action == "submit" && e.version == id)
        {
            users.remove(&e.user);
        }
        if users.is_empty() {
            return Ok(Pending);
        }
        // Older imported histories may have no submission events. Only
        // attribute a vote to the first occurrence in that case.
        if submitted != versions.len() {
            for (version, ordinal) in users.values_mut() {
                *ordinal = 0;
                for (index, revision) in versions.iter().enumerate() {
                    if revision.id()? == **version {
                        *ordinal = index + 1;
                        break;
                    }
                }
            }
        }
        let voted = |version: &Id, ordinal| users.values().any(|v| v == &(version, ordinal));
        if voted(&id, versions.len()) {
            return Ok(Current);
        }
        let mut current = c;
        for (index, old) in versions.iter().enumerate().rev().skip(1) {
            if !self.unchanged(old, current)? {
                break;
            }
            let previous = old.id()?;
            if voted(&previous, index + 1) {
                return Ok(Carried);
            }
            current = old;
        }
        Ok(Pending)
    }
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct ReviewBaseline {
    pub digest: Id,
    pub layers: Vec<(Id, usize)>,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baselines: Vec<ReviewBaseline>,
    #[serde(default)]
    pub stream: String,
    #[serde(default)]
    pub removed: Vec<Vec<String>>,
    #[serde(default)]
    pub shelf: Option<vcs_dag::Selection>,
    pub user: Id,
    pub nonce: Id,
    pub device: Id,
    pub time: u64,
    pub incarnation: Id,
    pub seen: u64,
    pub chain: Id,
    pub proof: Id,
    pub base: Id,
    pub paths: Vec<String>,
    pub grants: Map<String, u64>,
    pub stack: Vec<Commit>,
    pub key: Id,
    pub text: String,
    pub session: Id,
    pub force: bool,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Term {
    pub key: String,
    pub start: u64,
    pub end: u64,
    pub size: u64,
    pub chunks: Vec<Id>,
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct ReviewLayer {
    pub change: Id,
    pub revision: Id,
    pub message: String,
    pub author: String,
    pub version: usize,
    pub approved: bool,
    #[serde(default)]
    pub carried: bool,
    pub files: Vec<String>,
    pub patch: String,
    pub events: Vec<Event>,
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Reply {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_deletes: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub downloads: Map<String, Vec<vcs_store::ReadGrant>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub since_review: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<ReviewLayer>,
    #[serde(default)]
    pub reviewed_revision: Option<Id>,
    #[serde(default)]
    pub shelf: Option<vcs_dag::Selection>,
    pub terms: Vec<Term>,
    pub incarnation: Id,
    pub seq: u64,
    pub chain: Id,
    pub proof: Id,
    pub main: Option<Commit>,
    pub keys: Vec<String>,
    pub locks: Locks,
    pub message: String,
    pub patch: String,
    pub stack: Vec<Commit>,
    pub events: Vec<Event>,
}
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn keypair() -> (String, String) {
    let key = SigningKey::from_bytes(blake3::hash(random().as_bytes()).as_bytes());
    (
        hex::encode(key.to_bytes()),
        hex::encode(key.verifying_key().to_bytes()),
    )
}
fn message(op: &str, b: &[u8]) -> Result<Vec<u8>> {
    encode(&(op, blake3::hash(b).as_bytes()))
}
pub fn sign(op: &str, b: &[u8], secret: &str) -> Result<String> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(secret, &mut bytes)?;
    Ok(hex::encode(
        SigningKey::from_bytes(&bytes)
            .sign(&message(op, b)?)
            .to_bytes(),
    ))
}
pub fn validate_key(public: &str) -> Result<()> {
    let mut key = [0; 32];
    hex::decode_to_slice(public, &mut key)?;
    ensure!(
        !VerifyingKey::from_bytes(&key)?.is_weak() && public == hex::encode(key),
        "invalid public key"
    );
    Ok(())
}
pub fn verify(op: &str, b: &[u8], sig: &str, public: &str) -> Result<()> {
    let mut key = [0; 32];
    hex::decode_to_slice(public, &mut key)?;
    let sig = Signature::from_slice(&hex::decode(sig)?)?;
    ensure!(
        VerifyingKey::from_bytes(&key)?
            .verify_strict(&message(op, b)?, &sig)
            .is_ok(),
        "invalid signature"
    );
    Ok(())
}

pub fn frame(req: &Request, data: &[u8]) -> Result<Vec<u8>> {
    let bytes = encode(req)?;
    let mut b = (bytes.len() as u32).to_le_bytes().to_vec();
    b.extend(bytes);
    b.extend(data);
    Ok(b)
}
pub fn unframe(b: &[u8]) -> Result<(Request, &[u8])> {
    ensure!(b.len() >= 4);
    let n = u32::from_le_bytes(b[..4].try_into()?) as usize;
    ensure!(n <= b.len() - 4);
    Ok((vcs_store::decode(&b[4..4 + n])?, &b[4 + n..]))
}

pub fn receipt(secret: &str, inc: &str, seq: u64, chain: &str) -> Result<String> {
    let key = blake3::derive_key("stacksave.receipt", secret.as_bytes());
    Ok(blake3::keyed_hash(&key, &encode(&(inc, seq, chain))?).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resync() {
        let mut h = Hub::default();
        for i in 1..=150 {
            h.generation = i;
            h.record_locks()
        }
        assert_eq!(h.ring.len(), 128);
        assert_eq!(h.lock_updates(Some(120)).len(), 30);
        assert_eq!(h.lock_updates(Some(0))[0].0, 150);
        assert!(h.lock_updates(Some(150)).is_empty());
    }
    #[test]
    fn only_unrelated_rebases_preserve_approval() -> Result<()> {
        use ApprovalStatus::*;
        use vcs_dag::Blob;
        for (path, expected) in [
            ("other.gd", Carried),
            ("player.gd", Pending),
            (".stackpolicy", Pending),
        ] {
            let mut h = Hub::default();
            h.users.insert("bob".into(), "key".into());
            let mut base = Commit::new(&h.main, "base".into())?;
            base.tree
                .insert("player.gd".into(), Blob::preview(b"initial")?);
            let mut old = Commit::new(&base, "motion".into())?;
            old.tree.insert("player.gd".into(), Blob::preview(b"new")?);
            let mut new_base = base.clone();
            new_base
                .tree
                .insert(path.into(), Blob::preview(b"changed")?);
            let mut top = old.clone();
            top.parent = new_base.id()?;
            top.tree = new_base.tree.clone();
            top.tree.insert("player.gd".into(), Blob::preview(b"new")?);
            let key = top.change.clone();
            h.streams.insert(
                "release".into(),
                Stream {
                    head: new_base,
                    history: vec![base],
                    ..Default::default()
                },
            );
            h.review_stream.insert(key.clone(), "release".into());
            h.events.insert(
                key.clone(),
                vec![Event {
                    action: "approve".into(),
                    version: old.id()?,
                    user: "bob".into(),
                    ..Default::default()
                }],
            );
            h.reviews.insert(key.clone(), vec![old, top.clone()]);
            assert_eq!(h.approvals().status(&top)?, expected, "{path}");
            h.events.get_mut(&key).unwrap().push(Event {
                action: "submit".into(),
                version: top.id()?,
                user: "bob".into(),
                ..Default::default()
            });
            assert_eq!(h.approvals().status(&top)?, Pending);
        }
        Ok(())
    }
    #[test]
    fn approval_across_rebase_and_revocation() -> Result<()> {
        let mut h = Hub::default();
        h.users.insert("reviewer".into(), "key".into());
        let base = h.main.clone();
        let old = Commit::new(&base, "same change".into())?;
        let mut top = old.clone();
        let id = top.change.clone();
        h.history.push(base);
        for i in 0..3 {
            let prior = top.clone();
            h.reviews.entry(id.clone()).or_default().push(prior);
            h.main.message = i.to_string();
            h.history.push(h.main.clone());
            top.parent = h.main.id()?;
        }
        h.reviews.get_mut(&id).unwrap().push(top.clone());
        for action in ["approve", "revoke"] {
            h.events.entry(id.clone()).or_default().push(Event {
                version: old.id()?,
                user: "reviewer".into(),
                action: action.into(),
                ..Default::default()
            });
            assert_eq!(h.approved(&top)?, action == "approve");
        }
        Ok(())
    }
}
