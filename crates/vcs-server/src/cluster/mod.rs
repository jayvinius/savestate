//! A quorum of independently hosted voters. Each member owns an independent repository.
//! The leader validates requests; only committed effects reach the repository.
pub(super) mod events;
pub(super) mod expand;
mod log;
mod replace;
use raft::eraftpb::ConfChange;
use replace::{Roster, slot};
mod worker;
use super::*;
use prost::Message as _;
use raft::eraftpb::Message;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Clone, Serialize, Deserialize)]
struct Config {
    id: u64,
    peers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage: Option<String>,
    token: String,
    seq: u64,
    hash: String,
}
fn valid_width(n: usize) -> bool {
    n >= 3 && n % 2 == 1
}
impl Config {
    fn slot(&self, id: u64) -> u64 {
        slot(id, self.peers.len())
    }
    fn identity(&self) -> Result<String> {
        Ok(vcs_store::digest("vcs.voter", &encode(self)?))
    }
}
pub fn attach_storage(s: &mut Store) -> Result<()> {
    let cfg: Config = vcs_store::decode(&fs::read(s.root.join("cluster.cbor"))?)?;
    if let Some(id) = cfg.storage {
        log::restore_pool(&s.root, &id)?;
        storage::attach(s, &id)?;
    }
    Ok(())
}
pub fn bootstrap(
    store: &Store,
    dest: &Path,
    peers: &[String],
    pool: Option<storage::Pool>,
) -> Result<()> {
    ensure!(
        valid_width(peers.len()) && peers.iter().collect::<BTreeSet<_>>().len() == peers.len(),
        "specify an odd number of distinct HOST:PORT endpoints (at least three)"
    );
    ensure!(
        !dest.exists() && !store.root.join("rollback").exists(),
        "use a fresh destination and healthy seed"
    );
    let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
    for addr in peers {
        let (host, port) = addr.rsplit_once(':').context("HOST:PORT required")?;
        ensure!(
            port.parse::<u16>()? > 0
                && !host.is_empty()
                && host
                    .bytes()
                    .all(|x| x.is_ascii_alphanumeric() || b".-".contains(&x)),
            "invalid address"
        );
        if !names.contains(&host.to_string()) {
            names.push(host.into());
        }
    }
    let key = rcgen::KeyPair::from_pem(&fs::read_to_string(store.root.join("key.pem"))?)?;
    let cert = rcgen::CertificateParams::new(names)?
        .self_signed(&key)?
        .pem();
    let mut seed = vec![];
    if let Some(p) = &pool {
        use vcs_store::BinaryStorage;
        for name in store.packs()? {
            let bytes = store.pack(&name)?;
            let r = Reader::open(&bytes)?;
            p.replicate(&r.id.to_string(), &bytes)?;
            seed.push(vcs_store::PackIndex::new(name, &bytes)?);
        }
    }
    fs::create_dir(dest)?;
    let token = format!("{}{}", random(), random());
    for (i, addr) in peers.iter().enumerate() {
        let root = dest.join(format!("node{}", i + 1));
        snapshot(store, &root)?;
        fs::remove_file(root.join("COMPLETE"))?;
        atomic(&root.join("cert.pem"), cert.as_bytes())?;
        if let Some(p) = &pool {
            atomic(&root.join("storage.cbor"), &encode(p)?)?;
            if !seed.is_empty() {
                let mut s = Store::open(&root)?;
                storage::attach(&mut s, &p.id)?;
                for index in &seed {
                    s.reference(index)?;
                    fs::remove_file(root.join("xorbs").join(&index.name))?;
                }
                s.clean()?;
            }
        }
        let cfg = Config {
            storage: pool.as_ref().map(|p| p.id.clone()),
            id: i as u64 + 1,
            peers: peers.to_vec(),
            token: token.clone(),
            seq: store.head.seq,
            hash: store.head.hash.to_string(),
        };
        log::Log::create(&root, &cfg)?;
        atomic(&root.join("cluster.cbor"), &encode(&cfg)?)?;
        println!("node{} {addr}", i + 1);
    }
    atomic(&dest.join("cert.pem"), cert.as_bytes())?;
    println!(
        "Remote {}",
        peers
            .iter()
            .map(|x| format!("https://{x}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    Ok(())
}

type Answer = oneshot::Sender<bool>;
enum Input {
    Peer(Box<Message>),
    Read(Answer),
    Propose(Vec<u8>, Answer),
    Change(ConfChange, Answer),
    Lost(u64),
}
pub type Group = Option<Arc<Cluster>>;
pub struct Cluster {
    pub(super) storage_pool: Mutex<Option<Arc<storage::Pool>>>,
    pub(super) health: Mutex<storage::heal::Health>,
    config: Config,
    client: reqwest::Client,
    leader: AtomicU64,
    applied: AtomicU64,
    tx: mpsc::SyncSender<Input>,
    writer: tokio::sync::Mutex<()>,
    transfers: Arc<tokio::sync::Semaphore>,
    events: Queue,
    roster: Mutex<Roster>,
    replacing: tokio::sync::Mutex<()>,
}
impl Cluster {
    pub fn start(root: &Path, srv: Shared) -> Result<Arc<Self>> {
        let cfg: Config = vcs_store::decode(&fs::read(root.join("cluster.cbor"))?)?;
        ensure!(cfg.id > 0, "invalid voter ID");
        let db = log::Log::open(root, &cfg)?;
        let roster = db.roster()?;
        ensure!(
            roster.contains(cfg.id) || roster.joining() == Some(cfg.id),
            "retired voter"
        );
        let (tx, rx) = mpsc::sync_channel(128);
        let (events, receiver) = tokio::sync::mpsc::channel(128);
        let client = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(&fs::read(
                root.join("cert.pem"),
            )?)?)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(30))
            .build()?;
        let this = Arc::new(Self {
            client: client.clone(),
            health: Default::default(),
            storage_pool: Mutex::new(if cfg.storage.is_some() {
                Some(Arc::new(storage::Pool::load(&root.join("storage.cbor"))?))
            } else {
                None
            }),
            config: cfg,
            roster: Mutex::new(roster),
            replacing: tokio::sync::Mutex::new(()),
            leader: AtomicU64::new(0),
            applied: AtomicU64::new(0),
            tx,
            writer: tokio::sync::Mutex::new(()),
            transfers: Arc::new(tokio::sync::Semaphore::new(4)),
            events,
        });
        events::start(&this, srv.clone(), receiver);
        let mut links = std::collections::BTreeMap::new();
        for (i, addr) in this.config.peers.iter().enumerate() {
            let id = i as u64 + 1;
            if id == this.config.slot(this.config.id) {
                continue;
            }
            let (send, mut recv) = tokio::sync::mpsc::channel::<Message>(8);
            links.insert(id, send);
            let url = format!("https://{addr}/internal/raft");
            let client = client.clone();
            let group = this.clone();
            tokio::spawn(async move {
                while let Some(msg) = recv.recv().await {
                    let target = msg.to;
                    let response = client
                        .post(&url)
                        .header("x-studio-peer", &group.config.token)
                        .body(msg.encode_to_vec())
                        .send()
                        .await;
                    if !response.is_ok_and(|r| r.status().is_success()) {
                        let _ = group.tx.try_send(Input::Lost(target));
                    }
                }
            });
        }
        let group = this.clone();
        std::thread::Builder::new()
            .name("consensus".into())
            .spawn(move || {
                if let Err(e) = worker::run(group, db, srv, links, rx) {
                    eprintln!("consensus stopped: {e:#}");
                    std::process::exit(70);
                }
            })?;
        if this.config.storage.is_some() {
            storage::heal::start(this.clone(), root)?;
        }
        Ok(this)
    }
    pub(super) fn pool(&self) -> Option<Arc<storage::Pool>> {
        self.storage_pool.lock().unwrap().clone()
    }
    pub fn address(&self) -> &str {
        &self.config.peers[self.config.slot(self.config.id) as usize - 1]
    }
    async fn ask(&self, op: impl FnOnce(Answer) -> Input) -> bool {
        let (tx, rx) = oneshot::channel();
        if self.tx.try_send(op(tx)).is_err() {
            return false;
        }
        matches!(
            tokio::time::timeout(Duration::from_secs(8), rx).await,
            Ok(Ok(true))
        )
    }
    pub async fn barrier(&self) -> bool {
        let active = self.roster.lock().unwrap().contains(self.config.id);
        active && self.ask(Input::Read).await
    }
    pub(super) fn is_leader(&self) -> bool {
        self.leader.load(Ordering::Acquire) == self.config.id
    }
    pub async fn write(&self, server: Shared, op: String, b: Bytes, sig: String) -> Response {
        if !self.is_leader() {
            return unavailable();
        }
        if op == "reviews/events" && b.len() <= 256 << 10 {
            let (reply, rx) = oneshot::channel();
            if self
                .events
                .try_send(Item {
                    op,
                    body: b,
                    signature: sig,
                    reply,
                })
                .is_err()
            {
                return unavailable();
            }
            return match rx.await {
                Ok(Ok(bytes)) => binary(bytes),
                Ok(Err(e)) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
                Err(_) => unavailable(),
            };
        }
        // Signatures, chunk negotiation and the upload session are checked
        // before sending any data to storage. Recheck them after transfer:
        // the session may have expired or been cancelled in the meantime.
        let pooled = op == "uploads/xorb" && self.config.storage.is_some();
        let mut index = None;
        let mut epoch = 0;
        if pooled {
            let Ok(permit) = self.transfers.clone().try_acquire_owned() else {
                return unavailable();
            };
            if !self.barrier().await {
                return unavailable();
            }
            epoch = self.pool().unwrap().write_epoch();
            let srv = server.clone();
            let bytes = b.clone();
            let signature = sig.clone();
            index = match tokio::task::spawn_blocking(move || -> Result<_> {
                let _permit = permit;
                let pool = {
                    let mut s = srv.lock().unwrap();
                    let (_, edits) = s.plan_write("uploads/xorb", &bytes, &signature)?;
                    if edits.is_empty() {
                        return Ok(None);
                    }
                    ensure!(edits.len() == 1);
                    s.store.pool.clone().context("missing storage pool")?
                };
                let (_, data) = unframe(&bytes)?;
                let id = Reader::open(data)?.id.to_string();
                pool.replicate(&id, data)?;
                Ok(Some(vcs_store::PackIndex::new(
                    format!("{id}.{:032x}.xorb", 0),
                    data,
                )?))
            })
            .await
            {
                Ok(Ok(value)) => value,
                Ok(Err(e)) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
                Err(_) => return unavailable(),
            };
        }
        let _guard = self.writer.lock().await;
        if !self.is_leader() || !self.barrier().await {
            return unavailable();
        }
        if pooled && self.pool().unwrap().write_epoch() != epoch {
            return unavailable();
        }
        let prepare = tokio::task::spawn_blocking(move || -> Result<_> {
            let (reply, mut edits) = server.lock().unwrap().plan_write(&op, &b, &sig)?;
            if edits.is_empty() {
                return Ok((reply, None));
            }
            let (_, data) = unframe(&b)?;
            ensure!(
                data.is_empty() || matches!(op.as_str(), "uploads/xorb" | "uploads/part"),
                "unexpected payload"
            );
            let content = if pooled {
                ensure!(edits.len() == 1 && index.is_some(), "missing durable pack");
                edits[0].remember_pack(index.context("missing pack")?, epoch)?;
                &[][..]
            } else {
                data
            };
            let meta = encode(&edits)?;
            ensure!(meta.len() <= 60 << 20, "transaction too large");
            let mut payload = (meta.len() as u32).to_le_bytes().to_vec();
            payload.extend(meta);
            payload.extend(content);
            Ok((reply, Some((payload, server.clone()))))
        })
        .await;
        let (reply, proposal) = match prepare {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
            _ => return unavailable(),
        };
        if let Some((payload, server)) = proposal {
            if !self.ask(|ch| Input::Propose(payload, ch)).await {
                return unavailable();
            }
            let s = server.lock().unwrap();
            match s.committed_reply(&reply) {
                Ok(data) => binary(data),
                Err(_) => unavailable(),
            }
        } else {
            binary(reply)
        }
    }
}
fn binary(data: Vec<u8>) -> Response {
    ([("content-type", "application/cbor")], data).into_response()
}
pub fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "no quorum or wrong leader; retry another member",
    )
        .into_response()
}
pub async fn status(axum::Extension(group): axum::Extension<Group>) -> Response {
    let Some(g) = group else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let roster = g.roster.lock().unwrap();
    let members = roster
        .active()
        .iter()
        .enumerate()
        .map(|(i, id)| format!("voter{}={id}", i + 1))
        .collect::<Vec<_>>()
        .join(" ");
    let quorum = roster.voters().len() / 2 + 1;
    let retiring = roster.vacant.unwrap_or(0);
    let (nodes, draining, retired) = g
        .pool()
        .map(|p| (p.len(), p.slot(), p.retired()))
        .unwrap_or_default();
    let health = if g.config.storage.is_some() && g.is_leader() {
        g.health.lock().unwrap().fields()
    } else {
        String::new()
    };
    format!(
        "node={} leader={} applied={} {members} retiring={retiring} quorum={quorum} storage_nodes={nodes} storage_draining={draining} storage_retired={retired}{health}",
        g.config.id,
        g.leader.load(Ordering::Acquire),
        g.applied.load(Ordering::Acquire)
    )
    .into_response()
}
pub async fn peer(
    axum::Extension(group): axum::Extension<Group>,
    headers: HeaderMap,
    b: Bytes,
) -> StatusCode {
    let Some(g) = group else {
        return StatusCode::NOT_FOUND;
    };
    if headers
        .get("x-studio-peer")
        .is_none_or(|v| v.as_bytes() != g.config.token.as_bytes())
    {
        return StatusCode::FORBIDDEN;
    }
    let Ok(msg) = Message::decode(b) else {
        return StatusCode::BAD_REQUEST;
    };
    if msg.to != g.config.id
        || msg.from == 0
        || g.config.slot(msg.from) == g.config.slot(g.config.id)
    {
        return StatusCode::BAD_REQUEST;
    }
    if g.tx.try_send(Input::Peer(Box::new(msg))).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    StatusCode::OK
}

pub fn doctor(s: &Store) -> Result<()> {
    let cfg: Config = vcs_store::decode(&fs::read(s.root.join("cluster.cbor"))?)?;
    let log = log::Log::open(&s.root, &cfg)?;
    log.verify(s)?;
    let roster = log.roster()?;
    ensure!(
        roster.contains(cfg.id) || roster.joining() == Some(cfg.id),
        "retired voter"
    );
    Ok(())
}

impl Server {
    fn plan_write(&mut self, op: &str, b: &[u8], sig: &str) -> Result<(Vec<u8>, Vec<Edit>)> {
        ensure!(
            !self.preparing && self.pending.is_empty(),
            "write already pending"
        );
        self.preparing = true;
        let result = self.apply(op, b, sig);
        self.preparing = false;
        let edits = std::mem::take(&mut self.pending);
        Ok((result?, edits))
    }
}
