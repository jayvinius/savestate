//! Repeated, verified stack reads on long-lived TLS connections. Arguments are
//! the pending tip followed by the endpoint(s) to distribute requests across.
use anyhow::{Result, ensure};
use std::{sync::Arc, time::Instant};
use vcs_client::Remote;
use vcs_dag::{Local, View};
use vcs_proto::Request;
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    ensure!(args.len() >= 2, "review_load TIP HTTPS_URL...");
    let mut clients = vec![];
    let mut expected = None;
    let q = Request {
        key: args[0].clone(),
        ..Default::default()
    };
    let count = std::env::var("STACK_READERS")
        .unwrap_or_else(|_| "12".into())
        .parse::<usize>()?;
    ensure!((1..=256).contains(&count));
    for i in 0..count {
        let remote = Remote::new(&args[1 + i % (args.len() - 1)])?;
        let mut local = Local {
            view: View::init()?,
            device: vcs_store::random(),
            ..Default::default()
        };
        remote.call(
            &mut local,
            "handshake",
            Request {
                text: "connect".into(),
                ..Default::default()
            },
            &[],
        )?;
        let r = remote.call(&mut local, "reviews/stack", q.clone(), &[])?;
        ensure!(!r.layers.is_empty());
        let id = blake3::hash(&vcs_store::encode(&r.layers)?);
        ensure!(id == *expected.get_or_insert(id));
        clients.push((remote, local));
    }
    let barrier = Arc::new(std::sync::Barrier::new(clients.len() + 1));
    let mut workers = vec![];
    for (remote, mut local) in clients {
        let gate = barrier.clone();
        let query = q.clone();
        workers.push(std::thread::spawn(move || -> Result<()> {
            gate.wait();
            for _ in 0..10 {
                let r = remote.call(&mut local, "reviews/stack", query.clone(), &[])?;
                ensure!(
                    Some(blake3::hash(&vcs_store::encode(&r.layers)?)) == expected,
                    "divergent review"
                );
            }
            Ok(())
        }));
    }
    let start = Instant::now();
    barrier.wait();
    for worker in workers {
        worker.join().unwrap()?;
    }
    println!(
        "{} endpoint(s), {} verified stack reads, {:.1} reads/s",
        args.len() - 1,
        count * 10,
        (count * 10) as f64 / start.elapsed().as_secs_f64()
    );
    Ok(())
}
