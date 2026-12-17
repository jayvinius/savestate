use super::*;
use std::{sync::Arc, time::Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{self, ServerConfig, pki_types::PrivatePkcs8KeyDer},
};

enum Mode {
    Stall,
    Stream,
    Fast,
    Together(Arc<tokio::sync::Barrier>),
    Delayed,
}

// Serve one HTTP/1.1 request. In stall mode the peer must close the
// connection after receiving one byte, while the client pool is still live.
async fn replica(
    mode: Mode,
    data: Vec<u8>,
    range: Option<String>,
) -> Result<(ReadGrant, JoinHandle<Result<()>>)> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()])?;
    let grant = ReadGrant {
        addr: listener.local_addr()?.to_string(),
        certificate: cert.cert.pem(),
        ticket: random(),
    };
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.cert.der().clone()],
        PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
    )?;
    let ticket = grant.ticket.clone();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await?;
        let mut tls = TlsAcceptor::from(Arc::new(config)).accept(socket).await?;
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            ensure!(request.len() < 8192);
            request.push(tls.read_u8().await?);
        }
        let request = String::from_utf8(request)?;
        ensure!(request.contains(&format!("x-pack-read: {ticket}\r\n")));
        let status = if let Some(value) = range {
            ensure!(request.contains(&format!(
                "range: bytes={}\r\n",
                value.split('/').next().unwrap()
            )));
            format!("206 Partial Content\r\nContent-Range: bytes {value}")
        } else {
            "200 OK".into()
        };
        tls.write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n",
                data.len()
            )
            .as_bytes(),
        )
        .await?;
        match mode {
            Mode::Stall => {
                tls.write_all(&data[..1]).await?;
                tls.flush().await?;
                let mut byte = [0];
                ensure!(
                    !matches!(timeout(Duration::from_secs(2),tls.read(&mut byte)).await?,Ok(n) if n>0)
                );
            }
            Mode::Stream => {
                for chunk in data.chunks(data.len().div_ceil(6)) {
                    tls.write_all(chunk).await?;
                    tls.flush().await?;
                    sleep(Duration::from_millis(80)).await;
                }
            }
            Mode::Together(barrier) => {
                timeout(Duration::from_secs(3), barrier.wait()).await?;
                tls.write_all(&data).await?;
            }
            Mode::Delayed => {
                sleep(STALL * 2).await;
                tls.write_all(&data).await?;
            }
            Mode::Fast => tls.write_all(&data).await?,
        }
        Ok(())
    });
    Ok((grant, server))
}

#[tokio::test]
async fn idle_range_retries_and_cancels_the_stalled_request() -> Result<()> {
    let mut writer = Writer::new(false, &[])?;
    let chunk = writer.add(b"requested frame", None)?;
    writer.add(b"unrelated frame", None)?;
    let (id, bytes) = writer.finish();
    let frame = Reader::open(&bytes)?.frame_range(chunk)?;
    let term = Term {
        start: frame.start as u64,
        end: frame.end as u64,
        chunks: vec![chunk.to_string()],
        ..Default::default()
    };
    let range = Some(format!("{}-{}/{}", term.start, term.end - 1, bytes.len()));
    let body = bytes[frame].to_vec();
    let (slow, stalled) = replica(Mode::Stall, body.clone(), range.clone()).await?;
    let (good, healthy) = replica(Mode::Fast, body, range).await?;
    let pool = Direct::default();
    let job = Job {
        key: &format!("{id}.{:032x}.xorb", 0),
        size: bytes.len() as u64,
        range: Some(&term),
        grants: &[slow, good],
    };
    let start = Instant::now();
    let verified = timeout(Duration::from_secs(2), pool.fetch(job))
        .await?
        .context("missing range")?;
    println!("Verified fallback after {:?}", start.elapsed());
    assert!(start.elapsed() >= STALL);
    assert_eq!(
        Reader::open(&verified)?.read(chunk, None)?,
        b"requested frame"
    );
    healthy.await??;
    stalled.await??;
    Ok(())
}

#[tokio::test]
async fn progressing_body_skips_spare_and_corrupt_body_retries() -> Result<()> {
    let mut writer = Writer::new(false, &[])?;
    writer.add(b"texture", None)?;
    let (id, bytes) = writer.finish();
    let key = format!("{id}.{:032x}.xorb", 0);
    let pool = Direct::default();
    for stream in [true, false] {
        let mut first = bytes.clone();
        if !stream {
            first[0] ^= 1;
        }
        let (primary, original) =
            replica(if stream { Mode::Stream } else { Mode::Fast }, first, None).await?;
        let (secondary, backup) = replica(Mode::Fast, bytes.clone(), None).await?;
        let job = Job {
            key: &key,
            size: bytes.len() as u64,
            range: None,
            grants: &[primary, secondary],
        };
        let result = timeout(Duration::from_secs(3), pool.fetch(job)).await?;
        assert_eq!(result.as_ref(), Some(&bytes));
        original.await??;
        if stream {
            assert!(!backup.is_finished());
            backup.abort();
        } else {
            backup.await??;
        }
    }
    Ok(())
}

#[tokio::test]
async fn corrupt_spare_cannot_cancel_a_valid_primary() -> Result<()> {
    let mut writer = Writer::new(false, &[])?;
    writer.add(b"material", None)?;
    let (id, bytes) = writer.finish();
    let mut corrupt = bytes.clone();
    corrupt[20] ^= 1;
    let (primary, original) = replica(Mode::Delayed, bytes.clone(), None).await?;
    let (secondary, backup) = replica(Mode::Fast, corrupt, None).await?;
    let job = Job {
        key: &format!("{id}.{:032x}.xorb", 0),
        size: bytes.len() as u64,
        range: None,
        grants: &[primary, secondary],
    };
    let pool = Direct::default();
    assert_eq!(
        timeout(Duration::from_secs(2), pool.fetch(job)).await?,
        Some(bytes)
    );
    original.await??;
    timeout(Duration::from_secs(1), backup).await???;
    Ok(())
}

#[tokio::test]
async fn separate_servers_can_deliver_four_packs_concurrently() -> Result<()> {
    let barrier = Arc::new(tokio::sync::Barrier::new(WINDOW));
    let mut servers = Vec::new();
    let mut input = Vec::new();
    for i in 0..WINDOW {
        let mut writer = Writer::new(false, &[])?;
        writer.add(&[i as u8; 128], None)?;
        let (id, data) = writer.finish();
        let (grant, server) = replica(Mode::Together(barrier.clone()), data.clone(), None).await?;
        input.push((format!("{id}.{:032x}.xorb", 0), data, [grant]));
        servers.push(server);
    }
    tokio::task::spawn_blocking(move || -> Result<()> {
        let jobs = input
            .iter()
            .map(|(key, data, grants)| Job {
                key,
                size: data.len() as u64,
                range: None,
                grants,
            })
            .collect();
        let mut index = 0;
        run(jobs, |job, body| {
            assert_eq!(job.key, input[index].0);
            assert_eq!(body.as_ref(), Some(&input[index].1));
            index += 1;
            Ok(())
        })?;
        assert_eq!(index, WINDOW);
        Ok(())
    })
    .await??;
    for server in servers {
        server.await??;
    }
    Ok(())
}
