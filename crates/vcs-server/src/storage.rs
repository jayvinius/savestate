//! Pack servers own only immutable content. They never interpret repository
//! history, grants or membership and have no access to voter credentials.
pub mod heal;
use super::*;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, thread, time::Duration};
use vcs_store::{BinaryStorage, StoragePool, decode, digest};

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Endpoint {
    addr: String,
    cert: String,
    token: String,
}
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Pool {
    pub id: String,
    copies: usize,
    nodes: Vec<Endpoint>,
    // Slots are one-based and never reused, including after later expansion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draining: Option<usize>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    retired: BTreeSet<usize>,
}
impl Pool {
    pub fn load(path: &Path) -> Result<Self> {
        Self::parse(&fs::read(path)?)
    }
    pub fn len(&self) -> usize {
        self.nodes.len() - self.retired.len() - usize::from(self.draining.is_some())
    }
    pub fn slot(&self) -> usize {
        self.draining.unwrap_or(0)
    }
    pub fn retired(&self) -> usize {
        self.retired.len()
    }
    // An append or final cutover preserves every eligible write destination.
    // Only starting a drain invalidates outstanding pack acknowledgements.
    pub fn write_epoch(&self) -> u64 {
        (self.retired.len() + usize::from(self.draining.is_some())) as u64
    }
    fn active(&self) -> impl Iterator<Item = &Endpoint> {
        self.nodes.iter().enumerate().filter_map(|(i, n)| {
            let slot = i + 1;
            (Some(slot) != self.draining && !self.retired.contains(&slot)).then_some(n)
        })
    }
    fn fallback(&self) -> Option<&Endpoint> {
        self.draining.map(|i| &self.nodes[i - 1])
    }
    pub fn drain(&self, addr: &str) -> Result<Self> {
        let slot = self
            .nodes
            .iter()
            .position(|n| n.addr == addr)
            .context("unknown storage address")?
            + 1;
        if self.retired.contains(&slot) || self.draining == Some(slot) {
            return Ok(self.clone());
        }
        ensure!(
            self.draining.is_none(),
            "another storage server is draining"
        );
        ensure!(
            self.len() > self.copies,
            "too few remaining servers for the copy count"
        );
        let mut next = self.clone();
        next.draining = Some(slot);
        Ok(next)
    }
    pub fn finish(&self) -> Option<Self> {
        let mut next = self.clone();
        next.retired.insert(next.draining.take()?);
        Some(next)
    }
    pub fn valid_after(&self, old: &Self) -> bool {
        if self.id != old.id || self.copies != old.copies || !self.nodes.starts_with(&old.nodes) {
            return false;
        }
        if self.retired == old.retired && self.draining == old.draining {
            return true;
        }
        if self.nodes.len() != old.nodes.len() {
            return false;
        }
        if let Some(n) = self.fallback() {
            return old.drain(&n.addr).is_ok_and(|p| p == *self);
        }
        old.finish().as_ref() == Some(self)
    }
    pub fn inherit_retirements(&mut self, old: &Self) {
        self.retired = old.retired.clone();
        self.draining = old.draining;
    }
    pub fn probe_extension(&self, old: &Self) -> Result<()> {
        ensure!(self.valid_after(old), "only append storage nodes");
        for n in &self.nodes[old.nodes.len()..] {
            let status = n
                .client()?
                .head(format!("https://{}/storage-ready", n.addr))
                .timeout(Duration::from_secs(5))
                .header("x-storage-key", &n.token)
                .send()
                .with_context(|| format!("storage server unreachable {}", n.addr))?
                .status();
            ensure!(
                status == StatusCode::NO_CONTENT,
                "storage server did not confirm readiness {}",
                n.addr
            );
        }
        Ok(())
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let p: Self = decode(bytes)?;
        ensure!(
            p.retired
                .iter()
                .chain(p.draining.iter())
                .all(|i| (1..=p.nodes.len()).contains(i))
                && p.draining.is_none_or(|i| !p.retired.contains(&i))
                && p.copies >= 2
                && p.copies <= p.len(),
            "invalid replication factor"
        );
        ensure!(
            p.nodes
                .iter()
                .map(|n| &n.cert)
                .collect::<BTreeSet<_>>()
                .len()
                == p.nodes.len(),
            "duplicate storage identity"
        );
        ensure!(
            p.nodes
                .iter()
                .map(|n| &n.addr)
                .collect::<BTreeSet<_>>()
                .len()
                == p.nodes.len(),
            "duplicate storage address"
        );
        Ok(p)
    }
    fn order(&self, id: &str) -> Vec<&Endpoint> {
        let mut order: Vec<_> = self.active().collect();
        order.sort_by_cached_key(|n| {
            digest("pack-placement", format!("{}:{id}", n.addr).as_bytes())
        });
        order
    }
}
fn private(path: &Path) -> Result<()> {
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(path)?;
    Ok(())
}

pub fn configure(root: &Path, copies: Option<usize>, addresses: &[String]) -> Result<()> {
    let file = root.join("storage.cbor");
    let mut pool = if let Some(n) = copies {
        ensure!(
            n >= 2 && n <= addresses.len(),
            "storage-init DIR COPIES HOST:PORT... (at least two copies)"
        );
        Pool {
            id: random(),
            copies: n,
            nodes: vec![],
            draining: None,
            retired: BTreeSet::new(),
        }
    } else {
        Pool::load(&file)?
    };
    ensure!(!addresses.is_empty(), "specify storage endpoints");
    let mut seen: BTreeSet<_> = pool.nodes.iter().map(|n| n.addr.clone()).collect();
    for addr in addresses {
        let (host, port) = addr.rsplit_once(':').context("expected HOST:PORT")?;
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                && port.parse::<u16>()? > 0
                && seen.insert(addr.clone()),
            "invalid or duplicate address"
        );
    }
    if copies.is_some() {
        private(root)?;
    }
    for addr in addresses {
        let host = addr.rsplit_once(':').unwrap().0;
        let cert = rcgen::generate_simple_self_signed(vec![host.to_owned()])?;
        let node = Endpoint {
            addr: addr.clone(),
            cert: cert.cert.pem(),
            token: format!("{}{}", random(), random()),
        };
        let dest = root.join(format!("store{}", pool.nodes.len() + 1));
        private(&dest)?;
        private(&dest.join("packs"))?;
        atomic(&dest.join("node.cbor"), &encode(&node)?)?;
        atomic(
            &dest.join("key.pem"),
            cert.key_pair.serialize_pem().as_bytes(),
        )?;
        pool.nodes.push(node);
        println!("{} {addr}", dest.display());
    }
    atomic(&file, &encode(&pool)?)?;
    println!(
        "Storage requires {} copies across {} servers",
        pool.copies,
        pool.nodes.len()
    );
    println!("Private pool configuration {}", file.display());
    Ok(())
}

const BACKGROUND: &str = "x-storage-maintenance";

#[derive(Clone, Default)]
struct Traffic {
    active: tokio::sync::watch::Sender<usize>,
    maintenance: Arc<tokio::sync::Mutex<()>>,
}

struct Foreground(tokio::sync::watch::Sender<usize>);
impl Drop for Foreground {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

impl Traffic {
    fn begin(&self) -> Foreground {
        self.active.send_modify(|count| *count += 1);
        Foreground(self.active.clone())
    }

    async fn background(&self) -> tokio::sync::OwnedMutexGuard<()> {
        let slot = self.maintenance.clone().lock_owned().await;
        let mut activity = self.active.subscribe();
        // Keep healing even on a continuously busy server. Foreground requests
        // never acquire the maintenance lock or wait for this grace period.
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            activity.wait_for(|count| *count == 0),
        )
        .await;
        slot
    }
}

#[derive(Clone)]
struct Disk {
    traffic: Traffic,
    root: PathBuf,
    token: String,
}
fn ticket(secret: &str, id: &str, expires: u64) -> Result<String> {
    Ok(format!(
        "{expires}.{}",
        receipt(secret, "storage-read-v1", expires, id)?
    ))
}
fn authorized(secret: &str, id: &str, token: &str) -> bool {
    let Some(expires) = token
        .split_once('.')
        .and_then(|(s, _)| s.parse::<u64>().ok())
    else {
        return false;
    };
    let time = now();
    expires >= time
        && expires <= time + 360
        && ticket(secret, id, expires).is_ok_and(|t| t == token)
}
async fn object(
    State(disk): State<Disk>,
    Route(id): Route<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let allowed = method == axum::http::Method::GET
        && headers
            .get("x-pack-read")
            .and_then(|t| t.to_str().ok())
            .is_some_and(|t| authorized(&disk.token, &id, t));
    if !allowed
        && headers
            .get("x-storage-key")
            .is_none_or(|v| v.as_bytes() != disk.token.as_bytes())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if vcs_store::hash(&id).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let maintenance = !allowed && headers.contains_key(BACKGROUND);
    let priority = if maintenance {
        (Some(disk.traffic.background().await), None)
    } else {
        (None, Some(disk.traffic.begin()))
    };
    let path = disk.root.join(format!("{id}.xorb"));
    let result = tokio::task::spawn_blocking(move || -> Result<Response> {
        let _priority = priority;
        if method == axum::http::Method::PUT {
            let r = Reader::open(&body)?;
            ensure!(r.id.to_string() == id);
            for chunk in r.ids() {
                r.read(chunk, None)?;
            }
            atomic(&path, &body)?;
            return Ok(StatusCode::CREATED.into_response());
        }
        if !path.try_exists()? {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
        let bytes = fs::read(path)?;
        ensure!(Reader::open(&bytes)?.id.to_string() == id, "damaged pack");
        if let Some(range) = headers.get("range") {
            let (a, b) = range
                .to_str()?
                .strip_prefix("bytes=")
                .context("bad range")?
                .split_once('-')
                .context("range")?;
            let (a, b) = (a.parse::<usize>()?, b.parse::<usize>()?);
            ensure!(a <= b && b < bytes.len());
            let value = format!("bytes {a}-{b}/{}", bytes.len());
            return Ok((
                StatusCode::PARTIAL_CONTENT,
                [("content-range", value)],
                Bytes::from(bytes).slice(a..=b),
            )
                .into_response());
        }
        Ok(Bytes::from(bytes).into_response())
    })
    .await;
    match result {
        Ok(Ok(r)) => r,
        _ => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}
async fn ready(State(disk): State<Disk>, headers: HeaderMap) -> StatusCode {
    if headers
        .get("x-storage-key")
        .is_none_or(|v| v.as_bytes() != disk.token.as_bytes())
    {
        return StatusCode::FORBIDDEN;
    }
    if matches!(
        tokio::task::spawn_blocking(move || -> Result<()> {
            use std::io::Write;
            let mut test = tempfile::NamedTempFile::new_in(&disk.root)?;
            test.write_all(b"stacksave storage readiness")?;
            test.as_file().sync_all()?;
            test.close()?;
            vcs_store::sync(&disk.root)
        })
        .await,
        Ok(Ok(()))
    ) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INSUFFICIENT_STORAGE
    }
}
pub async fn serve(root: &Path, bind: Option<&str>) -> Result<()> {
    let n: Endpoint = decode(&fs::read(root.join("node.cbor"))?)?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        n.cert.into_bytes(),
        fs::read(root.join("key.pem"))?,
    )
    .await?;
    let app = Router::new()
        .route("/storage-ready", axum::routing::head(ready))
        .route("/packs/{id}", axum::routing::get(object).put(object))
        .layer(DefaultBodyLimit::max(128 << 20))
        .with_state(Disk {
            traffic: Traffic::default(),
            root: root.join("packs"),
            token: n.token,
        });
    let address = tokio::net::lookup_host(bind.unwrap_or(&n.addr))
        .await?
        .next()
        .context("unknown storage host")?;
    axum_server::bind_rustls(address, tls)
        .serve(app.into_make_service())
        .await?;
    Ok(())
}
impl Endpoint {
    fn probe(&self, client: &reqwest::blocking::Client, id: &str) -> Option<StatusCode> {
        client
            .head(format!("https://{}/packs/{id}", self.addr))
            .header("x-storage-key", &self.token)
            .send()
            .ok()
            .map(|r| r.status())
    }
    fn client(&self) -> Result<reqwest::blocking::Client> {
        self.transfer_client(false)
    }
    fn transfer_client(&self, maintenance: bool) -> Result<reqwest::blocking::Client> {
        let mut headers = HeaderMap::new();
        if maintenance {
            headers.insert(BACKGROUND, "1".parse()?);
        }
        Ok(reqwest::blocking::Client::builder()
            .default_headers(headers)
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(self.cert.as_bytes())?)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(120))
            .build()?)
    }
    fn get(&self, client: &reqwest::blocking::Client, id: &str) -> Result<Vec<u8>> {
        let r = client
            .get(format!("https://{}/packs/{id}", self.addr))
            .header("x-storage-key", &self.token)
            .send()?
            .error_for_status()?;
        let mut b = vec![];
        use std::io::Read;
        r.take((128 << 20) + 1).read_to_end(&mut b)?;
        ensure!(Reader::open(&b)?.id.to_string() == id, "wrong pack");
        Ok(b)
    }
    fn put(&self, client: &reqwest::blocking::Client, id: &str, bytes: Bytes) -> Result<()> {
        let r = client
            .put(format!("https://{}/packs/{id}", self.addr))
            .header("x-storage-key", &self.token)
            .body(bytes)
            .send()?;
        ensure!(r.status() == StatusCode::CREATED, "storage write refused");
        Ok(())
    }
}
impl BinaryStorage for Pool {
    fn grants(&self, id: &str, expires: u64) -> Result<Vec<vcs_store::ReadGrant>> {
        let mut order = self.order(id);
        order[..self.copies].rotate_left(vcs_store::nonce()[0] as usize % self.copies);
        order.extend(self.fallback());
        order
            .into_iter()
            .map(|node| {
                Ok(vcs_store::ReadGrant {
                    addr: node.addr.clone(),
                    certificate: node.cert.clone(),
                    ticket: ticket(&node.token, id, expires)?,
                })
            })
            .collect()
    }
    fn fetch(&self, id: &str) -> Result<Vec<u8>> {
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    let mut order = self.order(id);
                    order[..self.copies].rotate_left(vcs_store::nonce()[0] as usize % self.copies);
                    order.extend(self.fallback());
                    for n in order {
                        if let Ok(bytes) = n.client().and_then(|client| n.get(&client, id)) {
                            return Ok(bytes);
                        }
                    }
                    bail!("no verified storage copy for {id}")
                })
                .join()
                .map_err(|_| anyhow::anyhow!("storage reader stopped"))?
        })
    }
    fn replicate(&self, id: &str, bytes: &[u8]) -> Result<()> {
        ensure!(Reader::open(bytes)?.id.to_string() == id);
        let data = Bytes::copy_from_slice(bytes);
        // This synchronous trait also runs inside a Tokio runtime.
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?
                        .block_on(self.write_copies(id, data))
                })
                .join()
                .map_err(|_| anyhow::anyhow!("storage writer stopped"))?
        })
    }
}
impl Pool {
    // Start only the preferred replicas. Allow one extra transfer when a
    // peer lags. Dropping the JoinSet cancels surplus client requests.
    async fn write_copies(&self, id: &str, data: Bytes) -> Result<()> {
        let mut nodes = self.order(id).into_iter();
        let mut pending = tokio::task::JoinSet::new();
        let mut remaining = self.copies;
        let mut extra = false;
        while remaining > 0 {
            while pending.len() < remaining + usize::from(extra) {
                let Some(node) = nodes.next().cloned() else {
                    break;
                };
                let body = data.clone();
                let url = format!("https://{}/packs/{id}", node.addr);
                pending.spawn(async move {
                    let response = reqwest::Client::builder()
                        .tls_built_in_root_certs(false)
                        .add_root_certificate(reqwest::Certificate::from_pem(node.cert.as_bytes())?)
                        .redirect(reqwest::redirect::Policy::none())
                        .connect_timeout(Duration::from_secs(2))
                        .timeout(Duration::from_secs(120))
                        .build()?
                        .put(url)
                        .header("x-storage-key", node.token)
                        .body(body)
                        .send()
                        .await?;
                    Ok::<_, reqwest::Error>(response.status())
                });
            }
            if pending.len() < remaining {
                bail!(
                    "insufficient storage replicas for {id}, need {} durable copies",
                    self.copies
                );
            }
            // Wait for at least one durable write to establish the normal
            // transfer time for this pack before racing a slow peer.
            let next = if !extra && remaining < self.copies && nodes.len() > 0 {
                match tokio::time::timeout(Duration::from_millis(250), pending.join_next()).await {
                    Ok(r) => r,
                    Err(_) => {
                        extra = true;
                        continue;
                    }
                }
            } else {
                pending.join_next().await
            };
            if matches!(next, Some(Ok(Ok(StatusCode::CREATED)))) {
                remaining -= 1;
            }
        }
        Ok(())
    }
}
// HEAD runs the same full container verification as GET on the storage
// host. Only status and headers cross the network during an audit.
pub async fn audit(store: &Store) -> Result<()> {
    let pool = Pool::load(&store.root.join("storage.cbor"))?;
    let mut ids = BTreeSet::new();
    for name in store.packs()? {
        if store
            .root
            .join("xorbs")
            .join(format!("{name}.ref"))
            .try_exists()?
        {
            let id = name.split('.').next().context("missing pack digest")?;
            vcs_store::hash(id)?;
            ids.insert(id.to_owned());
        }
    }
    tokio::task::spawn_blocking(move || -> Result<()> {
        let clients = pool
            .active()
            .map(|n| n.transfer_client(true))
            .collect::<Result<Vec<_>>>()?;
        let mut degraded = 0;
        let mut missing = 0;
        for id in &ids {
            let mut good = 0;
            for (n, client) in pool.active().zip(&clients) {
                if n.probe(client, id) == Some(StatusCode::OK) {
                    good += 1;
                }
            }
            if good < pool.copies {
                eprintln!("{id} verified {good} of {} required copies", pool.copies);
                degraded += 1;
                missing += usize::from(good == 0);
            }
        }
        println!(
            "Checked {} packs, {degraded} below target, {missing} unavailable",
            ids.len()
        );
        ensure!(degraded == 0, "storage below replication target");
        Ok(())
    })
    .await?
}
pub fn attach(store: &mut Store, id: &str) -> Result<()> {
    let p = Pool::load(&store.root.join("storage.cbor"))?;
    ensure!(p.id == id, "wrong storage pool");
    store.pool = Some(Arc::new(p) as StoragePool);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn repair_yields_to_checkouts_without_starvation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let disk = Disk {
            root: tmp.path().to_owned(),
            token: random(),
            traffic: Traffic::default(),
        };
        let mut writer = vcs_format::xorb::Writer::new(false, &[])?;
        writer.add(b"repair during checkout", None)?;
        let (id, data) = writer.finish();
        let id = id.to_string();
        let mut headers = HeaderMap::new();
        headers.insert("x-storage-key", disk.token.parse()?);
        headers.insert(BACKGROUND, "1".parse()?);
        let busy = disk.traffic.begin();
        let repair = object(
            State(disk.clone()),
            Route(id.clone()),
            axum::http::Method::PUT,
            headers.clone(),
            Bytes::from(data),
        );
        tokio::pin!(repair);
        assert!(
            tokio::time::timeout(Duration::from_millis(40), &mut repair)
                .await
                .is_err()
        );
        assert!(!disk.root.join(format!("{id}.xorb")).exists());
        let mut existing = vcs_format::xorb::Writer::new(false, &[])?;
        existing.add(b"checked out while repair waits", None)?;
        let (other, expected) = existing.finish();
        let other = other.to_string();
        atomic(&disk.root.join(format!("{other}.xorb")), &expected)?;
        let mut grant = HeaderMap::new();
        grant.insert(
            "x-pack-read",
            ticket(&disk.token, &other, now() + 60)?.parse()?,
        );
        let direct = object(
            State(disk.clone()),
            Route(other),
            axum::http::Method::GET,
            grant,
            Bytes::new(),
        );
        let response = tokio::select! {
            result = direct => result,
            _ = &mut repair => panic!("repair overtook foreground checkout"),
        };
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await?
                .as_ref(),
            expected
        );
        drop(busy);
        assert_eq!(repair.await.status(), StatusCode::CREATED);
        let _busy = disk.traffic.begin();
        let audit = object(
            State(disk.clone()),
            Route(id),
            axum::http::Method::HEAD,
            headers,
            Bytes::new(),
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), audit)
                .await?
                .status(),
            StatusCode::OK
        );
        Ok(())
    }

    #[tokio::test]
    async fn slow_preferred_disk_does_not_hold_up_two_durable_copies() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("pool");
        let mut listeners = Vec::new();
        let mut addresses = Vec::new();
        for _ in 0..3 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            listener.set_nonblocking(true)?;
            addresses.push(listener.local_addr()?.to_string());
            listeners.push(listener);
        }
        configure(&root, Some(2), &addresses)?;
        let pool = Pool::load(&root.join("storage.cbor"))?;
        let mut writer = vcs_format::xorb::Writer::new(false, &[])?;
        writer.add(b"slow disk test", None)?;
        let (id, data) = writer.finish();
        let id = id.to_string();
        let slow = pool.order(&id)[0];
        let stalled = Arc::new(AtomicBool::new(false));
        let mut paths = Vec::new();
        let mut servers = tokio::task::JoinSet::new();
        for (i, (listener, endpoint)) in listeners.into_iter().zip(&pool.nodes).enumerate() {
            let dir = root.join(format!("store{}", i + 1));
            let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
                endpoint.cert.clone().into_bytes(),
                fs::read(dir.join("key.pem"))?,
            )
            .await?;
            let app = if endpoint == slow {
                let signal = stalled.clone();
                Router::new().route(
                    "/packs/{id}",
                    axum::routing::put(move |_: Bytes| async move {
                        signal.store(true, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        StatusCode::SERVICE_UNAVAILABLE
                    }),
                )
            } else {
                paths.push(dir.join("packs").join(format!("{id}.xorb")));
                Router::new()
                    .route("/packs/{id}", axum::routing::put(object))
                    .with_state(Disk {
                        traffic: Traffic::default(),
                        root: dir.join("packs"),
                        token: endpoint.token.clone(),
                    })
            };
            servers
                .spawn(axum_server::from_tcp_rustls(listener, tls).serve(app.into_make_service()));
        }
        let start = std::time::Instant::now();
        let expected = data.clone();
        tokio::task::spawn_blocking(move || pool.replicate(&id, &data)).await??;
        let elapsed = start.elapsed();
        assert!(stalled.load(Ordering::SeqCst));
        assert_eq!(paths.len(), 2);
        for path in paths {
            assert_eq!(fs::read(path)?, expected);
        }
        println!("Two confirmed packs during 3s stall in {elapsed:?}");
        assert!(elapsed < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn retirement_preserves_copy_count_and_fences_old_uploads() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("pool");
        let file = root.join("storage.cbor");
        configure(&root, Some(2), &["a:1".into(), "b:2".into(), "c:3".into()])?;
        let original = Pool::load(&file)?;
        let draining = original.drain("b:2")?;
        let done = draining.finish().unwrap();
        assert!(draining.valid_after(&original) && done.valid_after(&draining));
        assert!(!done.valid_after(&original) && !original.valid_after(&done));
        assert_eq!(original.write_epoch(), 0);
        assert_ne!(original.write_epoch(), draining.write_epoch());
        assert_eq!(done.write_epoch(), draining.write_epoch());
        assert_eq!(draining.order("id").len(), 2);
        assert!(draining.order("id").iter().all(|n| n.addr != "b:2"));
        assert_eq!(
            draining.grants("id", now() + 300)?.last().unwrap().addr,
            "b:2"
        );
        assert!(
            done.grants("id", now() + 300)?
                .iter()
                .all(|g| g.addr != "b:2")
        );
        assert!(draining.drain("c:3").is_err() && done.drain("c:3").is_err());
        configure(&root, None, &["d:4".into()])?;
        let mut expanded = Pool::load(&file)?;
        assert!(!expanded.valid_after(&done));
        expanded.inherit_retirements(&done);
        assert!(expanded.valid_after(&done));
        assert_eq!(expanded.len(), 3);
        assert_eq!(expanded.drain("d:4")?.write_epoch(), 2);
        assert!(expanded.order("id").iter().all(|n| n.addr != "b:2"));
        Ok(())
    }
    #[tokio::test]
    async fn grants_are_read_only_scoped_and_expiring() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let disk = Disk {
            traffic: Traffic::default(),
            root: tmp.path().to_owned(),
            token: random(),
        };
        let mut w = vcs_format::xorb::Writer::new(false, &[])?;
        let chunk = w.add(b"small frame", None)?;
        w.add(b"second frame", None)?;
        let (id, b) = w.finish();
        let id = id.to_string();
        let range = Reader::open(&b)?.frame_range(chunk)?;
        let token = ticket(&disk.token, &id, now() + 300)?;
        assert!(!authorized(
            &disk.token,
            &id,
            &ticket(&disk.token, &id, now() - 1)?
        ));
        assert!(!authorized(&disk.token, &"0".repeat(64), &token));
        assert!(!authorized(&random(), &id, &token));
        let mut headers = HeaderMap::new();
        headers.insert("x-pack-read", token.parse()?);
        let write = object(
            State(disk.clone()),
            Route(id.clone()),
            axum::http::Method::PUT,
            headers.clone(),
            Bytes::copy_from_slice(&b),
        )
        .await;
        assert_eq!(write.status(), StatusCode::FORBIDDEN);
        atomic(&tmp.path().join(format!("{id}.xorb")), &b)?;
        headers.insert(
            "range",
            format!("bytes={}-{}", range.start, range.end - 1).parse()?,
        );
        let read = object(
            State(disk),
            Route(id),
            axum::http::Method::GET,
            headers,
            Bytes::new(),
        )
        .await;
        assert_eq!(read.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            axum::body::to_bytes(read.into_body(), 1024).await?.as_ref(),
            &b[range]
        );
        Ok(())
    }
}
