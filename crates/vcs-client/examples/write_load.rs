//! Concurrent review annotations, each with an independently signed nonce.
use anyhow::{Result, ensure};
use std::{
    path::Path,
    sync::{Arc, Barrier},
    time::Instant,
};
use vcs_client::Remote;
use vcs_dag::{Local, View};
use vcs_proto::Request;

fn main() -> Result<()> {
    let a: Vec<_> = std::env::args().collect();
    ensure!(
        a.len() == 6,
        "write_load URL TIP KEY_DIRECTORY PREFIX ROUNDS"
    );
    let rounds = a[5].parse::<usize>()?;
    ensure!((1..=1000).contains(&rounds));
    let mut clients = vec![];
    for i in 0..12 {
        let user = ["admin", "artist", "coder"][i % 3];
        let remote = Remote::with_identity(
            &a[1],
            user.into(),
            &Path::new(&a[3]).join(format!("{user}.secret")),
        )?;
        let mut l = Local {
            view: View::init()?,
            device: vcs_store::random(),
            ..Default::default()
        };
        remote.call(
            &mut l,
            "handshake",
            Request {
                text: "connect".into(),
                ..Default::default()
            },
            &[],
        )?;
        let r = remote.call(
            &mut l,
            "reviews/stack",
            Request {
                key: a[2].clone(),
                ..Default::default()
            },
            &[],
        )?;
        let c = r.layers.last().unwrap();
        clients.push((remote, l, c.revision.clone()));
    }
    let barrier = Arc::new(Barrier::new(clients.len() + 1));
    let mut jobs = vec![];
    for (i, (remote, mut local, base)) in clients.into_iter().enumerate() {
        let gate = barrier.clone();
        let key = a[2].clone();
        let prefix = a[4].clone();
        jobs.push(std::thread::spawn(move || -> Result<Vec<u128>> {
            let mut elapsed = vec![];
            gate.wait();
            for j in 0..rounds {
                let now = Instant::now();
                let previous = local.seen;
                remote.call(
                    &mut local,
                    "reviews/events",
                    Request {
                        key: key.clone(),
                        base: base.clone(),
                        text: format!("comment {prefix}-{i}-{j}"),
                        ..Default::default()
                    },
                    &[],
                )?;
                ensure!(local.seen > previous, "missing commit receipt");
                elapsed.push(now.elapsed().as_micros());
                if i == 0 && j == 1 {
                    println!("writing");
                }
            }
            Ok(elapsed)
        }));
    }
    let start = Instant::now();
    barrier.wait();
    let mut timings = vec![];
    for job in jobs {
        timings.extend(job.join().unwrap()?);
    }
    let duration = start.elapsed().as_secs_f64();
    timings.sort_unstable();
    let n = timings.len();
    println!(
        "{n} acknowledged in {duration:.3}s, {:.1} writes/s, p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms",
        n as f64 / duration,
        timings[n / 2] as f64 / 1000.,
        timings[(n * 95).div_ceil(100) - 1] as f64 / 1000.,
        timings[n - 1] as f64 / 1000.
    );
    Ok(())
}
