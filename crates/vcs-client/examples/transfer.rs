//! Exercise the real signed HTTP/2 pack transport against a disposable hub.
//! Deliberately isolate transport from the application's commit/checkout cost.
use anyhow::{Result, ensure};
use std::time::Instant;
use vcs_client::Remote;
use vcs_dag::{Local, View};
use vcs_format::xorb::{Reader, Writer};
use vcs_proto::Request;
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let remote = Remote::new(&args.next().unwrap())?;
    let gib: usize = args.next().unwrap().parse()?;
    let mut l = Local {
        view: View::init()?,
        device: vcs_store::random(),
        ..Default::default()
    };
    remote.call(&mut l, "handshake", Request::default(), &[])?;
    let now = Instant::now();
    let mut bytes = 0u64;
    for i in 0..gib {
        let session = remote
            .call(&mut l, "uploads/begin", Request::default(), &[])?
            .message;
        let mut ids = vec![];
        let mut hashes = vec![];
        for j in 0..16 {
            let mut w = Writer::new(false, &[])?;
            let mut block = vec![0; 1 << 20];
            let mut paths = vec![];
            let mut rng = blake3::Hasher::new()
                .update(format!("stacksave/transfer/{i}/{j}").as_bytes())
                .finalize_xof();
            for _ in 0..64 {
                rng.fill(&mut block);
                paths.push(w.add(&block, None)?.to_string());
            }
            hashes.extend_from_slice(&paths);
            let q = Request {
                session: session.clone(),
                paths,
                ..Default::default()
            };
            ensure!(remote.call(&mut l, "uploads/negotiate", q, &[])?.keys.len() == 64);
            let (id, data) = w.finish();
            let q = Request {
                session: session.clone(),
                ..Default::default()
            };
            remote.call(&mut l, "uploads/xorb", q, &data)?;
            ids.push(id);
            bytes += data.len() as u64;
        }
        let reply = remote.call(
            &mut l,
            "reconstruct",
            Request {
                paths: hashes,
                ..Default::default()
            },
            &[],
        )?;
        ensure!(reply.keys.len() == 16);
        for key in reply.keys {
            let bytes = remote.download(&l, &key)?;
            let reader = Reader::open(&bytes)?;
            let pos = ids
                .iter()
                .position(|v| *v == reader.id)
                .ok_or_else(|| anyhow::anyhow!("unexpected pack"))?;
            ids.swap_remove(pos);
            for id in reader.ids() {
                reader.read(id, None)?;
            }
        }
        ensure!(ids.is_empty());
        remote.call(
            &mut l,
            "uploads/cancel",
            Request {
                session,
                ..Default::default()
            },
            &[],
        )?;
        println!(
            "{} GiB each direction, {} bytes per direction, {:.2}s elapsed",
            i + 1,
            bytes,
            now.elapsed().as_secs_f64()
        );
    }
    Ok(())
}
