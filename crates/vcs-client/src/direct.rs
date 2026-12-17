//! Only the short-lived, pack-specific read ticket goes to storage. The user's
//! signing key and the hub's credentials stay off this connection.
use super::*;
use futures_util::{
    StreamExt,
    stream::{self, FuturesUnordered},
};
use reqwest::Client;
use std::{cell::RefCell, time::Duration};
use tokio::sync::{Notify, Semaphore};
use vcs_store::ReadGrant;

const WINDOW: usize = 4;
const BUDGET: u64 = 64 << 20;
const STALL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
pub(super) struct Job<'a> {
    pub key: &'a str,
    pub size: u64,
    pub range: Option<&'a Term>,
    pub grants: &'a [ReadGrant],
}
impl Job<'_> {
    fn length(self) -> u64 {
        self.range.map_or(self.size, |t| t.end - t.start)
    }
}

#[derive(Default)]
struct Direct(RefCell<BTreeMap<(String, String), Client>>);
impl Direct {
    fn client(&self, g: &ReadGrant) -> Result<Client> {
        let entry = (g.addr.clone(), g.certificate.clone());
        let mut clients = self.0.borrow_mut();
        let http = match clients.entry(entry) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => e.insert(
                Client::builder()
                    .tls_built_in_root_certs(false)
                    .add_root_certificate(reqwest::Certificate::from_pem(g.certificate.as_bytes())?)
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(2))
                    .timeout(Duration::from_secs(120))
                    .build()?,
            ),
        };
        Ok(http.clone())
    }

    async fn read(&self, g: &ReadGrant, job: Job<'_>, progress: &Notify) -> Result<Vec<u8>> {
        let Job {
            key, size, range, ..
        } = job;
        ensure!(size <= 128 << 20 && key.len() == 102 && key.is_ascii());
        let id = &key[..64];
        vcs_store::hash(id)?;
        let http = self.client(g)?;
        let mut q = http
            .get(format!("https://{}/packs/{id}", g.addr))
            .header("x-pack-read", &g.ticket);
        let length = if let Some(t) = range {
            q = q.header("range", format!("bytes={}-{}", t.start, t.end - 1));
            t.end - t.start
        } else {
            size
        };
        let mut response = q.send().await?;
        if let Some(t) = range {
            ensure!(
                response.status() == 206
                    && response
                        .headers()
                        .get("content-range")
                        .is_some_and(|v| v == &format!("bytes {}-{}/{}", t.start, t.end - 1, size))
            );
        } else {
            ensure!(response.status() == 200);
        }
        let mut bytes = Vec::with_capacity(length as usize);
        while let Some(chunk) = response.chunk().await? {
            ensure!(chunk.len() <= length as usize - bytes.len());
            if !chunk.is_empty() {
                bytes.extend_from_slice(&chunk);
                progress.notify_one();
            }
        }
        ensure!(bytes.len() as u64 == length);
        if let Some(t) = range {
            let ids = t
                .chunks
                .iter()
                .map(|k| vcs_store::hash(k))
                .collect::<Result<Vec<_>>>()?;
            Ok(vcs_format::xorb::from_frames(&bytes, &ids)?)
        } else {
            ensure!(Reader::open(&bytes)?.id.to_string() == id);
            Ok(bytes)
        }
    }
    async fn fetch(&self, job: Job<'_>) -> Option<Vec<u8>> {
        let progress = Notify::new();
        let mut pending = FuturesUnordered::new();
        let mut grants = job.grants.iter();
        loop {
            if pending.is_empty() {
                pending.push(self.read(grants.next()?, job, &progress));
            }
            let reply = if pending.len() == 1 && grants.len() > 0 {
                tokio::select! {
                    biased;
                    result = pending.next() => result,
                    _ = progress.notified() => continue,
                    _ = tokio::time::sleep(STALL) => {
                        pending.push(self.read(grants.next()?, job, &progress));
                        continue;
                    }
                }
            } else {
                pending.next().await
            };
            // The losing future is dropped only after full verification.
            if let Some(Ok(bytes)) = reply {
                return Some(bytes);
            }
        }
    }
}

// Network polling stays separate from synchronous pack verification, fsync
// and indexing. Keep the permit until the consumer finishes with the bytes.
pub(super) fn run(
    jobs: Vec<Job<'_>>,
    mut consume: impl FnMut(Job<'_>, Option<Vec<u8>>) -> Result<()>,
) -> Result<()> {
    if jobs.iter().all(|j| j.grants.is_empty()) {
        for job in jobs {
            consume(job, None)?;
        }
        return Ok(());
    }
    let budget = Semaphore::new(BUDGET as usize);
    std::thread::scope(|scope| {
        let (tx, mut rx) = tokio::sync::mpsc::channel(WINDOW);
        let budget = &budget;
        let worker = scope.spawn(move || -> Result<()> {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    let direct = Direct::default();
                    let direct = &direct;
                    let mut reads = stream::iter(jobs)
                        .map(|job| async move {
                            let permit = budget
                                .acquire_many(job.length().min(BUDGET) as u32)
                                .await
                                .expect("private semaphore");
                            let result = direct.fetch(job).await;
                            (job, result, permit)
                        })
                        .buffered(WINDOW);
                    loop {
                        let item = tokio::select! {
                            _ = tx.closed() => break,
                            item = reads.next() => match item { Some(v) => v, None => break },
                        };
                        if tx.send(item).await.is_err() {
                            break;
                        }
                    }
                });
            Ok(())
        });
        while let Some((job, bytes, _permit)) = rx.blocking_recv() {
            consume(job, bytes)?;
        }
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("storage download worker stopped"))?
    })
}

#[cfg(test)]
mod tests;
