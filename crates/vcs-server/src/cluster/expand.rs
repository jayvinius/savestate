//! Storage changes are private Raft records, never repository journal entries.
//! Each change preserves existing endpoints or drains one before retirement.
use super::*;

pub(super) const PREFIX: &[u8] = b"\xff\xff\xff\xffpool-v1";

const DRAIN: &[u8] = b"drain-v1\0";
pub async fn submit(root: &Path, arg: &str, drain: bool) -> Result<()> {
    let cfg: Config = vcs_store::decode(&fs::read(root.join("cluster.cbor"))?)?;
    ensure!(cfg.storage.is_some(), "no storage pool");
    let body = if drain {
        Bytes::from([DRAIN, arg.as_bytes()].concat())
    } else {
        let next = storage::Pool::load(Path::new(arg))?;
        ensure!(Some(&next.id) == cfg.storage.as_ref(), "wrong storage pool");
        Bytes::from(encode(&next)?)
    };
    ensure!(body.len() <= 1 << 20, "pool configuration too large");
    let client = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(&fs::read(
            root.join("cert.pem"),
        )?)?)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(30))
        .build()?;
    for peer in cfg.peers {
        let result = client
            .post(format!("https://{peer}/internal/storage-expand"))
            .header("x-studio-peer", &cfg.token)
            .body(body.clone())
            .send()
            .await;
        if let Ok(response) = result {
            match response.status() {
                StatusCode::OK => {
                    println!("{}", response.text().await?);
                    return Ok(());
                }
                StatusCode::BAD_REQUEST => bail!("{}", response.text().await?),
                _ => {}
            }
        }
    }
    bail!("storage change unconfirmed, inspect admin status and retry the same command")
}

pub async fn expand(
    axum::Extension(group): axum::Extension<Group>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(g) = group else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if headers
        .get("x-studio-peer")
        .is_none_or(|v| v.as_bytes() != g.config.token.as_bytes())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !g.is_leader() || !g.barrier().await {
        return unavailable();
    }
    let Some(old) = g.pool() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let prior = old.clone();
    let plan = tokio::task::spawn_blocking(move || -> Result<_> {
        if let Some(addr) = body.strip_prefix(DRAIN) {
            return prior.drain(std::str::from_utf8(addr)?);
        }
        let mut next = storage::Pool::parse(&body)?;
        next.inherit_retirements(&prior);
        next.probe_extension(&prior)?;
        Ok(next)
    })
    .await;
    let next = match plan {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        _ => return unavailable(),
    };
    let message = format!(
        "{} write destinations, {} retired, draining slot {} (0 means none)",
        next.len(),
        next.retired(),
        next.slot()
    );
    if g.change_pool(&old, &next).await {
        message.into_response()
    } else {
        unavailable()
    }
}

impl Cluster {
    pub(crate) async fn change_pool(&self, old: &storage::Pool, next: &storage::Pool) -> bool {
        let _guard = self.writer.lock().await;
        if !self.is_leader() || !self.barrier().await {
            return false;
        }
        let Some(current) = self.pool() else {
            return false;
        };
        if current.as_ref() == next {
            return true;
        }
        if current.as_ref() != old || !next.valid_after(old) {
            return false;
        }
        let mut data = PREFIX.to_vec();
        let Ok(encoded) = encode(next) else {
            return false;
        };
        data.extend(encoded);
        self.ask(|tx| Input::Propose(data, tx)).await
    }
}
