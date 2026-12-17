//! One validated, replayable effect per successful request. No clocks, random
//! choices, filesystem access or policy decisions during metadata replay.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vcs_dag::Selection;

#[derive(Serialize, Deserialize)]
pub(super) struct Edit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<RemoteFrames>,
    pub previous: (u64, String),
    pub time: u64,
    pub request: String,
    pub signature: String,
    pub reply: Reply,
    pub stream: String,
    pub effect: Effect,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Effect {
    Agent(String, String, AgentGrant),
    Task(Box<Task>),
    Branch(String),
    Enroll(String, String),
    Offboard(String),
    Label(String, String),
    Shelf(String, String, Selection),
    Begin(String, String, String, String),
    Cancel(String),
    Part(String, bool, Vec<(String, u64)>),
    Chunks(String, Vec<String>, Vec<String>),
    Submit(String, String, Vec<(Commit, Vec<String>)>),
    Land(Vec<String>),
    Lock(BTreeMap<String, String>),
    Event(String, Event),
    Approvals(Vec<(String, Event)>),
    Pin(String, String),
    Unpin(String),
}

pub(super) fn head<'a>(h: &'a Hub, stream: &str) -> Result<&'a Commit> {
    if stream.is_empty() {
        Ok(&h.main)
    } else {
        Ok(&h.streams.get(stream).context("unknown stream")?.head)
    }
}

impl Edit {
    pub fn apply(&self, h: &mut Hub) -> Result<()> {
        let stream = &self.stream;
        let r = &self.reply;
        match &self.effect {
            Effect::Agent(user, key, grant) => {
                // Legacy readers expecting a bare Ed25519 key must fail closed
                // if they encounter a snapshot with an unknown role table.
                h.users.insert(user.clone(), format!("agent:{key}"));
                h.agents.insert(user.clone(), grant.clone());
            }
            Effect::Task(task) => {
                h.tasks.insert(task.id.clone(), (**task).clone());
            }
            Effect::Enroll(user, key) => {
                h.users.insert(user.clone(), key.clone());
            }
            Effect::Offboard(user) => h.offboard(user)?,
            Effect::Branch(name) => {
                h.streams.insert(
                    name.clone(),
                    Stream {
                        head: h.main.clone(),
                        history: h.history.clone(),
                        labels: h.labels.clone(),
                    },
                );
            }
            Effect::Label(name, id) => {
                let labels = if stream.is_empty() {
                    &mut h.labels
                } else {
                    &mut h.streams.get_mut(stream).context("missing stream")?.labels
                };
                labels.insert(name.clone(), id.clone());
            }
            Effect::Shelf(session, name, value) => {
                h.sessions.remove(session);
                h.shelves.insert(name.clone(), value.clone());
            }
            Effect::Begin(id, owner, device, base) => {
                h.sessions.retain(|_, s| s.expires > self.time);
                h.sessions
                    .entry(id.clone())
                    .or_insert_with(|| Session {
                        owner: owner.clone(),
                        device: device.clone(),
                        base: base.clone(),
                        stream: stream.clone(),
                        ..Default::default()
                    })
                    .expires = self.time + 86400;
            }
            Effect::Cancel(id) => {
                h.sessions.remove(id);
            }
            Effect::Part(id, first, parts) => {
                let sess = h.sessions.get_mut(id).context("missing session")?;
                if *first {
                    sess.parts.clear();
                }
                sess.parts.extend_from_slice(parts);
                sess.expires = self.time + 86400;
            }
            Effect::Chunks(id, wanted, available) => {
                let sess = h.sessions.get_mut(id).context("missing session")?;
                sess.wanted.extend(wanted.iter().cloned());
                for key in available {
                    sess.wanted.remove(key);
                    sess.chunks.insert(key.clone());
                }
                sess.expires = self.time + 86400;
            }
            Effect::Submit(id, author, stack) => {
                h.sessions.remove(id);
                let mut prior = head(h, stream)?.tree.clone();
                for (patch, removed) in stack {
                    prior = prior.patched(&patch.tree, removed)?;
                    let mut c = patch.clone();
                    c.tree = prior.clone();
                    let key = c.change.clone();
                    h.review_stream.insert(key.clone(), stream.clone());
                    let versions = h.reviews.entry(key.clone()).or_default();
                    if versions.last() != Some(&c) {
                        let version = c.id()?;
                        versions.push(c);
                        h.events.entry(key).or_default().push(Event {
                            version,
                            user: author.clone(),
                            action: "submit".into(),
                            ..Default::default()
                        });
                    }
                }
            }
            Effect::Land(keys) => {
                let (tip, history) = if stream.is_empty() {
                    (&mut h.main, &mut h.history)
                } else {
                    let s = h.streams.get_mut(stream).context("missing stream")?;
                    (&mut s.head, &mut s.history)
                };
                for key in keys {
                    let c = h
                        .reviews
                        .get(key)
                        .and_then(|v| v.last())
                        .context("missing landed review")?;
                    history.push(std::mem::replace(tip, c.clone()));
                }
            }
            Effect::Lock(devices) => {
                h.locks = r.locks.clone();
                h.lock_devices = devices.clone();
                h.generation += 1;
                h.record_locks();
            }
            Effect::Approvals(items) => {
                for (key, e) in items {
                    h.events.entry(key.clone()).or_default().push(e.clone());
                }
            }
            Effect::Event(key, e) => h.events.entry(key.clone()).or_default().push(e.clone()),
            Effect::Pin(device, user) => {
                let c = head(h, stream)?.clone();
                h.pin_meta
                    .insert(r.message.clone(), (device.clone(), self.previous.0 + 1));
                h.pins.insert(r.message.clone(), (user.clone(), c));
            }
            Effect::Unpin(key) => {
                h.pin_meta.remove(key);
                h.pins.remove(key);
            }
        }
        // Requests expire after five minutes. Amortize receipt pruning.
        if self.previous.0.is_multiple_of(1024) && !h.seen.contains_key(&self.request) {
            h.seen
                .retain(|_, t| t.saturating_add(7 * 86400) > self.time);
            h.receipts.retain(|id, _| h.seen.contains_key(id));
        }
        h.seen.insert(self.request.clone(), self.time);
        h.receipts
            .insert(self.request.clone(), (self.signature.clone(), r.clone()));
        h.chain.insert(self.previous.0, self.previous.1.clone());
        Ok(())
    }
}
pub(super) fn replay(h: &mut Hub, bytes: &[u8]) -> Result<()> {
    let edits: Vec<Edit> = vcs_store::decode(bytes)?;
    for edit in edits {
        edit.apply(h)?;
    }
    Ok(())
}

// The sorted chunk IDs are already in Effect::Chunks. Only their frame
// boundaries need to cross the consensus log alongside that ordered list.
#[derive(Serialize, Deserialize)]
pub(super) struct RemoteFrames {
    #[serde(default)]
    pub epoch: u64,
    pub name: String,
    size: u64,
    frames: Vec<(u64, u64)>,
}
impl Edit {
    pub fn remember_pack(&mut self, index: vcs_store::PackIndex, epoch: u64) -> Result<()> {
        let Effect::Chunks(_, wanted, ids) = &self.effect else {
            bail!("invalid pack reference")
        };
        ensure!(
            wanted.is_empty() && index.frames.keys().eq(ids.iter()),
            "inconsistent pack index"
        );
        self.external = Some(RemoteFrames {
            epoch,
            name: index.name,
            size: index.size,
            frames: index.frames.into_values().collect(),
        });
        Ok(())
    }
    pub fn install_content(&self, store: &Store, data: &[u8]) -> Result<()> {
        if let Some(index) = &self.external {
            let Effect::Chunks(_, wanted, ids) = &self.effect else {
                bail!("invalid pack reference")
            };
            ensure!(data.is_empty() && wanted.is_empty() && ids.len() == index.frames.len());
            store.reference(&vcs_store::PackIndex {
                name: index.name.clone(),
                size: index.size,
                frames: ids
                    .iter()
                    .cloned()
                    .zip(index.frames.iter().copied())
                    .collect(),
            })?;
            return store.clean();
        }
        match &self.effect {
            Effect::Chunks(_, _, _) if !data.is_empty() => {
                store.put(data)?;
            }
            Effect::Part(_, _, parts) => {
                ensure!(store.ingest(data)? == *parts, "upload chunk mismatch")
            }
            _ => ensure!(data.is_empty(), "unexpected content"),
        }
        if !data.is_empty() {
            // At this point the immutable packs and their index are durable.
            // An uncommitted orphan is harmless and can be collected later.
            store.clean()?;
        }
        Ok(())
    }
}
