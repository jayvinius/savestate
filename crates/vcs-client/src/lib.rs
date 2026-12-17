mod direct;
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use vcs_dag::{Commit, Local};
use vcs_format::xorb::{Reader, Writer};
use vcs_proto::*;
use vcs_store::{Store, decode, random};
pub struct Remote {
    http: reqwest::blocking::Client,
    urls: Vec<String>,
    preferred: std::sync::atomic::AtomicUsize,
    pub user: String,
    secret: String,
}
impl Remote {
    pub fn new(url: &str) -> Result<Self> {
        let user = std::env::var("STACK_USER").unwrap_or_else(|_| "admin".into());
        let path = std::env::var("STACK_KEY").context("set STACK_KEY to your private key file")?;
        Self::with_identity(url, user, Path::new(&path))
    }
    pub fn with_identity(url: &str, user: String, key: &Path) -> Result<Self> {
        let urls: Vec<_> = url
            .split(',')
            .map(|x| x.trim_end_matches('/').to_owned())
            .collect();
        for endpoint in &urls {
            let u = reqwest::Url::parse(endpoint)?;
            ensure!(
                u.scheme() == "https"
                    && u.host().is_some()
                    && u.query().is_none()
                    && u.fragment().is_none()
                    && u.username().is_empty()
                    && u.password().is_none(),
                "expected HTTPS hub URL"
            );
        }
        let start = usize::from(vcs_store::nonce()[0]) % urls.len();

        let path = std::env::var("STACK_CA").context("set STACK_CA to the pinned cert.pem")?;
        let cert = reqwest::Certificate::from_pem(&fs::read(path)?)?;
        let http = reqwest::blocking::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(cert)
            .min_tls_version(reqwest::tls::Version::TLS_1_3)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(180))
            .build()?;
        Ok(Self {
            http,
            urls,
            preferred: start.into(),
            user,
            secret: fs::read_to_string(key)?.trim().to_owned(),
        })
    }
    fn bind(&self, l: &Local, mut q: Request) -> Result<Request> {
        if q.stream.is_empty() {
            q.stream = l.pending.stream.clone()
        } else if q.stream == "main" {
            q.stream.clear()
        }
        q.user = self.user.clone();
        q.device = l.device.clone();
        q.nonce = random();
        q.time = now();
        q.incarnation = l.incarnation.clone();
        q.seen = l.seen;
        q.chain = l.chain.clone();
        q.proof = l.proof.clone();
        q.grants = l.locks.clone();
        if q.base.is_empty() {
            q.base = l.view.stack[0].id()?
        }
        Ok(q)
    }
    pub fn endpoint(&self) -> &str {
        &self.urls[self.preferred.load(std::sync::atomic::Ordering::Relaxed)]
    }
    /// Per-endpoint observations. A separate signed read is needed to
    /// distinguish an isolated peer's local state from a working quorum.
    pub fn voter_status(&self) -> BTreeMap<String, Option<BTreeMap<String, u64>>> {
        fn read(c: &reqwest::blocking::Client, url: &str) -> Result<BTreeMap<String, u64>> {
            let status = c
                .get(format!("{url}/cluster/status"))
                .timeout(std::time::Duration::from_secs(3))
                .send()?
                .error_for_status()?
                .text()?;
            let mut fields = BTreeMap::new();
            for pair in status.split_ascii_whitespace() {
                let (k, v) = pair.split_once('=').context("invalid status")?;
                ensure!(fields.insert(k.into(), v.parse()?).is_none());
            }
            ensure!(
                [
                    "node", "leader", "applied", "voter1", "voter2", "voter3", "retiring"
                ]
                .iter()
                .all(|k| fields.contains_key(*k))
            );
            if fields.contains_key("storage_interval") {
                ensure!(
                    [
                        "storage_running",
                        "storage_failed",
                        "storage_last",
                        "storage_checked",
                        "storage_repaired",
                        "storage_degraded",
                        "storage_unavailable"
                    ]
                    .iter()
                    .all(|k| fields.contains_key(*k)),
                    "incomplete storage status"
                );
            }
            let n = fields
                .keys()
                .filter(|k: &&String| k.starts_with("voter"))
                .count();
            ensure!(
                n >= 3 && n % 2 == 1 && (1..=n).all(|i| fields.contains_key(&format!("voter{i}")))
            );
            let active = (1..=n)
                .filter(|i| fields[&format!("voter{i}")] != 0)
                .count();
            ensure!(active == n - usize::from(fields["retiring"] != 0));
            let quorum = active as u64 / 2 + 1;
            ensure!(*fields.entry("quorum".into()).or_insert(quorum) == quorum);
            Ok(fields)
        }
        std::thread::scope(|scope| {
            let probes = self
                .urls
                .iter()
                .map(|url| (url, scope.spawn(move || read(&self.http, url))))
                .collect::<Vec<_>>();
            probes
                .into_iter()
                .map(|(url, probe)| (url.clone(), probe.join().ok().and_then(Result::ok)))
                .collect()
        })
    }
    // Retries reuse the exact nonce and signature, even across a leadership change.
    fn request(
        &self,
        build: impl Fn(&str) -> reqwest::blocking::RequestBuilder,
    ) -> Result<reqwest::blocking::Response> {
        use std::{
            sync::atomic::Ordering,
            time::{Duration, Instant},
        };
        let start = Instant::now();
        let mut retries = 0;
        loop {
            let first = self.preferred.load(Ordering::Relaxed);
            let mut missing_backup = None;
            for offset in 0..self.urls.len() {
                let i = (first + offset) % self.urls.len();
                match build(&self.urls[i]).send() {
                    // Pin coverage depends on this voter's local backup.
                    Ok(r) if r.status() == 412 => missing_backup = Some(r),
                    Ok(r) if r.status() != 503 || self.urls.len() == 1 => {
                        self.preferred.store(i, Ordering::Relaxed);
                        return Ok(r);
                    }
                    Err(e) if self.urls.len() == 1 && retries > 0 => return Err(e.into()),
                    _ => {}
                }
            }
            if let Some(reply) = missing_backup {
                return Ok(reply);
            }
            ensure!(
                start.elapsed() < Duration::from_secs(10),
                "no reachable quorum; check the connection and retry"
            );
            retries += 1;
            std::thread::sleep(Duration::from_millis((50 * retries).min(400)));
        }
    }
    fn send(&self, l: &Local, op: &str, q: Request, data: &[u8]) -> Result<Vec<u8>> {
        let b = frame(&self.bind(l, q)?, data)?;
        let sig = sign(op, &b, &self.secret)?;
        let resp = self.request(|url| {
            let req = self.http.post(format!("{url}/v1/repos/studio/{op}"));
            // A multi-terabyte seed can outlast an ordinary RPC.
            let req = if op == "admin/replace-voter" {
                req.timeout(std::time::Duration::from_secs(86400))
            } else {
                req
            };
            req.header("x-signature", &sig)
                .header("content-type", "application/cbor")
                .body(b.clone())
        })?;
        ensure!(
            resp.version() == reqwest::Version::HTTP_2,
            "expected HTTP/2"
        );
        ensure!(resp.status().is_success(), "{}", resp.text()?);
        Ok(resp.bytes()?.to_vec())
    }
    pub fn call(&self, l: &mut Local, op: &str, q: Request, data: &[u8]) -> Result<Reply> {
        let r: Reply = decode(&self.send(l, op, q, data)?)?;
        ensure!(
            r.seq >= l.seen && (l.incarnation.is_empty() || r.incarnation == l.incarnation),
            "rollback"
        );
        l.incarnation = r.incarnation.clone();
        l.seen = r.seq;
        l.chain = r.chain.clone();
        l.proof = r.proof.clone();
        Ok(r)
    }
    pub fn submit(&self, s: &Store, l: &mut Local) -> Result<()> {
        let mut stack = vec![];
        let mut removed = vec![];
        let mut ids = BTreeSet::new();
        for pair in l.view.stack.windows(2) {
            let mut delta = pair[1].clone();
            let mut deleted = vec![];
            delta.tree = Default::default();
            for k in vcs_dag::changes(&pair[0].tree, &pair[1].tree) {
                if let Some(b) = pair[1].tree.lookup(&k)? {
                    delta.tree.insert(k, b.clone());
                } else {
                    deleted.push(k)
                }
            }
            delta.live(&mut ids);
            removed.push(deleted);
            stack.push(delta);
        }
        let (session, sent) = self.upload(s, l, ids)?;
        let body = vcs_store::encode(&(stack, removed))?;
        for (i, part) in body.chunks(8 << 20).enumerate() {
            self.call(
                l,
                "uploads/part",
                Request {
                    session: session.clone(),
                    key: i.to_string(),
                    ..Default::default()
                },
                part,
            )?;
        }
        self.call(
            l,
            "uploads/commit",
            Request {
                session,
                text: "delta-v1".into(),
                ..Default::default()
            },
            &[],
        )?;
        println!("uploaded {sent} pack bytes, {} delta bytes", body.len());
        Ok(())
    }
    pub fn share(
        &self,
        s: &Store,
        l: &mut Local,
        name: &str,
        shelf: vcs_dag::Selection,
    ) -> Result<()> {
        let mut ids = BTreeSet::new();
        shelf.live(&mut ids);
        let (session, _) = self.upload(s, l, ids)?;
        self.call(
            l,
            "shelves/share",
            Request {
                session,
                key: name.into(),
                shelf: Some(shelf),
                ..Default::default()
            },
            &[],
        )?;
        Ok(())
    }
    fn upload(&self, s: &Store, l: &mut Local, ids: BTreeSet<String>) -> Result<(String, usize)> {
        let sid = self
            .call(l, "uploads/begin", Request::default(), &[])?
            .message;
        let mut packs = BTreeMap::<String, BTreeSet<String>>::new();
        for group in ids.into_iter().collect::<Vec<_>>().chunks(10000) {
            let r = self.call(
                l,
                "uploads/negotiate",
                Request {
                    session: sid.clone(),
                    paths: group.to_vec(),
                    ..Default::default()
                },
                &[],
            )?;
            for id in r.keys {
                packs
                    .entry(s.locate(&id)?.context("local data unavailable")?)
                    .or_default()
                    .insert(id);
            }
        }
        let mut sent = 0;
        for (name, keys) in packs {
            let bytes = s.pack(&name)?;
            let r = Reader::open(&bytes)?;
            let payload = if r.ids().all(|id| keys.contains(&id.to_string())) {
                bytes
            } else {
                let mut w = Writer::new(false, &[])?;
                for id in r.ids().filter(|x| keys.contains(&x.to_string())) {
                    w.add(&r.read(id, None)?, None)?;
                }
                w.finish().1
            };
            sent += payload.len();
            self.call(
                l,
                "uploads/xorb",
                Request {
                    session: sid.clone(),
                    ..Default::default()
                },
                &payload,
            )?;
        }
        Ok((sid, sent))
    }
    pub fn download(&self, l: &Local, key: &str) -> Result<Vec<u8>> {
        let b = self.send(
            l,
            "xorbs",
            Request {
                key: key.into(),
                ..Default::default()
            },
            &[],
        )?;
        ensure!(key.starts_with(&Reader::open(&b)?.id.to_string()));
        Ok(b)
    }
    pub fn fetch(&self, s: &Store, l: &mut Local, c: &Commit) -> Result<()> {
        vcs_worktree::validate(&c.tree)?;
        let mut ids = BTreeSet::new();
        c.live(&mut ids);
        self.hydrate(s, l, ids)
    }
    pub fn hydrate(&self, s: &Store, l: &mut Local, ids: BTreeSet<String>) -> Result<()> {
        let mut missing = vec![];
        for id in ids {
            if s.locate(&id)?.is_none() {
                missing.push(id)
            }
        }
        let mut ranges = BTreeMap::<String, Vec<Term>>::new();
        let mut downloads = BTreeMap::new();
        for group in missing.chunks(10000) {
            let reply = self.call(
                l,
                "reconstruct",
                Request {
                    paths: group.to_vec(),
                    text: "direct-v1".into(),
                    ..Default::default()
                },
                &[],
            )?;
            downloads.extend(reply.downloads);
            for t in reply.terms {
                ensure!(t.start < t.end && t.end <= t.size && t.size <= 128 << 20);
                ranges.entry(t.key.clone()).or_default().push(t);
            }
        }
        let mut jobs = Vec::new();
        for (key, terms) in &ranges {
            let grants = downloads.get(key).map(Vec::as_slice).unwrap_or_default();
            let total = terms.iter().map(|t| t.end - t.start).sum::<u64>();
            if terms.len() > 8 || total > terms[0].size / 2 {
                jobs.push(direct::Job {
                    key,
                    size: terms[0].size,
                    range: None,
                    grants,
                });
            } else {
                jobs.extend(terms.iter().map(|t| direct::Job {
                    key,
                    size: t.size,
                    range: Some(t),
                    grants,
                }));
            }
        }
        direct::run(jobs, |job, bytes| {
            if let Some(b) = bytes {
                s.put(&b)?;
                return Ok(());
            }
            ensure!(
                std::env::var_os("STACK_DIRECT_ONLY").is_none(),
                "no valid direct pack download"
            );
            let key = job.key;
            if let Some(t) = job.range {
                let range = format!("bytes={}-{}", t.start, t.end - 1);
                let q = self.bind(
                    l,
                    Request {
                        key: key.to_owned(),
                        text: range.clone(),
                        ..Default::default()
                    },
                )?;
                let b = frame(&q, &[])?;
                let sig = sign("xorbs", &b, &self.secret)?;
                let resp = self.request(|url| {
                    self.http
                        .get(format!("{url}/v1/repos/studio/xorbs/{key}"))
                        .header("range", &range)
                        .header("x-request", hex::encode(&b))
                        .header("x-signature", &sig)
                })?;
                ensure!(
                    resp.status() == 206
                        && resp.headers().get("content-range").is_some_and(
                            |r| r == &format!("bytes {}-{}/{}", t.start, t.end - 1, t.size)
                        ),
                    "invalid range reply"
                );
                let frames = resp.bytes()?;
                ensure!(frames.len() as u64 == t.end - t.start);
                let ids = t
                    .chunks
                    .iter()
                    .map(|id| vcs_store::hash(id))
                    .collect::<Result<Vec<_>>>()?;
                s.put(&vcs_format::xorb::from_frames(&frames, &ids)?)?;
            } else {
                s.put(&self.download(l, key)?)?;
            }
            Ok(())
        })?;
        for id in missing {
            ensure!(s.locate(&id)?.is_some(), "incomplete reconstruction")
        }
        Ok(())
    }
}
pub fn review_html(path: &Path, c: &Commit, r: &Reply) -> Result<()> {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    };
    let mut body = format!(
        r#"<!doctype html><meta charset=utf-8><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><title>Stacksave review</title><style>body{{font:17px system-ui;max-width:760px;margin:6vh auto;background:#101924;color:#edf4f7}}small{{color:#67e7c2}}li,article{{padding:14px;border-bottom:1px solid #425362;overflow-wrap:anywhere}}</style><small>STACKSAVE / {}</small><h1>{}</h1><p>{}</p><ul>"#,
        esc(&c.change),
        esc(&c.message),
        esc(&r.message)
    );
    for k in &r.keys {
        body.push_str(&format!("<li>{}</li>", esc(k)))
    }
    body.push_str(&format!(
        "</ul><pre style='white-space:pre-wrap'>{}</pre><h2>Activity</h2>",
        esc(&r.patch)
    ));
    for e in &r.events {
        body.push_str(&format!(
            "<article><small>{} · {} · {}</small><p>{}</p></article>",
            esc(&e.user),
            esc(&e.action),
            if e.version == r.reviewed_revision.clone().unwrap_or(c.id()?) {
                "current"
            } else {
                "earlier revision"
            },
            esc(&e.text)
        ))
    }
    vcs_store::atomic(path, body.as_bytes())
}
