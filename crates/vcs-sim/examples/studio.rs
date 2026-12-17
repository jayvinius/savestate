//! Seed a fresh TLS hub directly, then verify it through the normal storage API.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, path::PathBuf, time::Instant};
use vcs_dag::{Blob, Commit, Tree, tree_id};
use vcs_proto::{Event, Hub, Stream};
use vcs_store::Store;

fn script(i: usize) -> String {
    format!("extends Node\nconst WORLD_REVISION = {i}\n")
}
fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = PathBuf::from(args.next().context("expected hub directory")?);
    let src = PathBuf::from(args.next().context("expected BeaconDrift directory")?);
    let start = Instant::now();
    ensure!(dir.join("cert.pem").exists(), "initialize a new hub first");
    {
        let mut s = Store::open(&dir)?;
        let mut h: Hub = s.state()?;
        ensure!(
            h.history.is_empty()
                && h.main == Commit::default()
                && h.reviews.is_empty()
                && h.streams.is_empty()
                && h.users.len() >= 12,
            "expected unused studio hub"
        );
        h.chain.insert(s.head.seq, s.head.hash.to_string());
        let mut game = Tree::new();
        for name in [
            "project.godot",
            "main.tscn",
            "pilot.gd",
            "pilot.gd.uid",
            "art/nebula.png",
            "sound/tide.wav",
            "sound/tide.wav.import",
            "art/nebula.png.import",
        ] {
            game.insert(
                name.into(),
                vcs_worktree::capture(&src.join(name), Some(&s))?,
            );
        }
        let mut block = Tree::new();
        for j in 0..4 {
            // The fixture generator writes one raw RGBA strip at byte 154.
            // Each additional master has a different painted roughness channel.
            let mut pixels = std::fs::read(src.join(format!("masters/terrain-{j:04}.tiff")))?;
            ensure!(
                pixels.len() == 154 + 8192 * 8192 * 4 && pixels.starts_with(b"II*\0"),
                "expected BeaconDrift RGBA TIFF"
            );
            for n in (j..90).step_by(4) {
                if n >= 4 {
                    for alpha in pixels[157..].iter_mut().step_by(4) {
                        *alpha = alpha.saturating_sub(1);
                    }
                }
                let file = Blob::stream(Some(&s), pixels.as_slice())?;
                block.insert(format!("terrain/{n}.tiff"), file);
            }
            println!(
                "{} masters ingested in {:.2}s",
                block.len(),
                start.elapsed().as_secs_f64()
            );
        }
        for n in 0..80 {
            block.insert(format!("audio/{n}.wav"), game["sound/tide.wav"].clone());
            block.insert(format!("sky/{n}.png"), game["art/nebula.png"].clone());
        }
        let mut dirs = BTreeMap::from([("game".to_owned(), game)]);
        let mut world = BTreeMap::new();
        for i in 1..=50100usize {
            if i <= 50000 && (i - 1) % 4000 == 0 {
                let epoch = (i - 1) / 4000;
                dirs.insert(format!("sources{epoch:02}"), block.clone());
                for n in 0..20 {
                    let zone = epoch * 20 + n;
                    let mut cells = Tree::new();
                    for j in 0..960 {
                        let (ext, text) = if j % 4 == 0 {
                            (
                                "tscn",
                                format!(
                                    "[gd_scene format=3]\n\n[node name=\"Cell{zone}_{j}\" type=\"Node3D\"]\nposition = Vector3({j}, 0, {zone})\n"
                                ),
                            )
                        } else {
                            (
                                "tres",
                                format!(
                                    "[gd_resource type=\"StandardMaterial3D\" format=3]\n\n[resource]\nresource_name = \"Biome{zone}_{j}\"\nroughness = 0.{j:03}\n"
                                ),
                            )
                        };
                        cells.insert(
                            format!("cell_{j:04}.{ext}"),
                            Blob::preview(text.as_bytes())?,
                        );
                    }
                    world.insert(format!("zone_{zone:03}"), cells);
                }
                // One immutable page root per epoch keeps the history index small.
                let mut flat = Tree::new();
                for (zone, cells) in &world {
                    for (k, b) in cells {
                        flat.insert(format!("{zone}/{k}"), b.clone());
                    }
                }
                dirs.insert("world".into(), flat);
            }
            dirs.insert(
                "logic".into(),
                Tree::from([("world.gd".into(), Blob::preview(script(i).as_bytes())?)]),
            );
            let parent = if i <= 50001 {
                &h.main
            } else {
                &h.reviews[&format!("{:032x}", i - 1)][0]
            };
            let mut c = Commit::new(parent, format!("Update world simulation {i}"))?;
            c.change = format!("{i:032x}");
            c.author = format!("dev{:02}", (i - 1) % 12);
            c.created_ms = 1672531200000 + i as i64 * 1892160;
            c.tree = Tree::directories(dirs.clone())?;
            if i % 10 < 3 && i <= 50000 || i > 50000 {
                h.reviews.insert(c.change.clone(), vec![c.clone()]);
                h.events.insert(
                    c.change.clone(),
                    vec![Event {
                        user: format!("dev{:02}", i % 12),
                        version: c.id()?,
                        action: "approve".into(),
                        ..Default::default()
                    }],
                );
            }
            if i <= 50000 {
                if i % 10000 == 0 {
                    h.streams.insert(
                        format!("release{}", i / 10000),
                        Stream {
                            head: c.clone(),
                            ..Default::default()
                        },
                    );
                }
                if i == 1 || i % 10000 == 0 {
                    h.labels.insert(format!("build{i}"), c.id()?);
                }
                h.history.push(std::mem::replace(&mut h.main, c));
            }
        }
        println!("assembled {:.2}s", start.elapsed().as_secs_f64());
        s.commit(&h)?;
        s.clean()?;
    }
    println!("persisted {:.2}s", start.elapsed().as_secs_f64());
    let now = Instant::now();
    let s = Store::open(&dir)?;
    let h: Hub = s.state()?;
    println!("reopened {:.2}s", now.elapsed().as_secs_f64());
    ensure!(h.history.len() == 50000 && h.reviews.len() == 15100 && h.streams.len() == 5);
    let mut parent = h.history[0].id()?;
    for (i, c) in h
        .history
        .iter()
        .skip(1)
        .chain([&h.main])
        .chain((50001..=50100).map(|n| &h.reviews[&format!("{n:032x}")][0]))
        .enumerate()
    {
        ensure!(
            c.parent == parent
                && c.tree.lookup("logic/world.gd")?.unwrap().inline == script(i + 1).as_bytes()
        );
        parent = c.id()?;
    }
    let flat: Tree = h.main.tree.load()?.clone().into();
    ensure!(tree_id(&flat)? == tree_id(&h.main.tree)?);
    let bytes = flat.values().map(Blob::size).sum::<u64>();
    let count = flat.len();
    drop(flat);
    let live = h.live();
    for id in &live {
        ensure!(s.locate(id)?.is_some())
    }
    s.scrub()?;
    s.clean()?;
    println!(
        "verified {} paths, {bytes} logical bytes, {} chunks, {} changes + 100 pending, {} reviews, {} streams, {:.2}s total",
        count,
        live.len(),
        h.history.len(),
        h.reviews.len(),
        h.streams.len(),
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
