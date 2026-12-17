# Stacksave studio simulation

The large fixture measures storage, history, review and targeted retrieval. For a playable example open the separate [Godot dock demo](plugins/godot/README.md). A full checkout of the simulated hub can consume hundreds of gigabytes.

## Reproduce

Build and import BeaconDrift using the [fixture instructions](README.md). Start with at least 35 GiB free for this run in addition to the existing game. The runner refuses an existing destination. It creates a local test hub with disposable private keys, starts a loopback server and stops it on completion. The hub stays in the ignored generated directory.

```sh
sh tools/studio_check.sh generated/WorldStudio generated/BeaconDrift
python3 tools/stack_load.py
python3 tools/e2e.py generated/BeaconDrift
```

To repeat the client run on the saved hub, use `python3 tools/studio_load.py generated/WorldStudio generated/BeaconDrift`. Each run adds a review comment. After an abrupt server stop, reopening may also rebuild the chunk index.

## What the workload represents

- The [generator](crates/vcs-sim/examples/studio.rs) imports through the Rust storage API in one transaction. It advances a script on each of 50,000 landed revisions over three simulated years. Every 4,000 changes it adds 20 more zones and a group of source assets. Five release stream heads point at different milestones. These are snapshots without five independent development histories.
- The 260 zones contain 62,400 Godot scenes and 187,200 text material resources. A playable game sits under game/. The generated zones are standalone content for version control testing. The game does not render a connected open world.
- Four different terrain maps provide the source data for 90 distinct raw 8192 × 8192 RGBA TIFFs. Variants change roughness across each map. The same master set appears under 13 paths along with repeated copies of the WAV and PNG. Deduplication is deliberately high. This run measures logical project size separately from physical storage.
- The importer creates 15,000 historical reviews plus 100 pending dependent changes. It reopens the store, walks each parent link, checks the script on each revision, compares the final directory hash to an independently flattened tree, checks chunk reachability and scrubs every pack.
- The [client test](tools/studio_load.py) uses 12 identities in 20 concurrent temporary workspaces connected over signed loopback TLS. They query streams and locks and retrieve historical files. They do not each clone the full game. Timings include CLI startup. The p95 is the 19th sorted sample out of 20. These are single-machine observations under concurrent test load.
- The [stack test](tools/stack_load.py) uses a separate empty hub. It creates 100 local layers, submits them together, reviews and approves every layer as a second user, lands them and verifies the other checkout and its history. The [game integration test](tools/e2e.py) separately transfers four full terrain masters, checks clone hashes and sparse hydration, and exercises backup, eviction, review, CI and restore.

## Original measurements on macOS

See [the follow-up comparisons](COMPARISONS.md) for the incremental journal, new stack workflow and three-voter tests.

The live 100-layer workflow took 43.00 s, including 16.00 s for local creation. Submission sent 38,181 bytes of delta metadata. All script versions were small enough to store inline, so no binary packs were uploaded by that test.

The large hub contained **330,765,560,955 logical bytes across 252,859 paths**. Before the live requests it occupied 22,983,736 KiB on disk (23.54 GB). The generator verified 571,375 distinct chunks. Bulk generation, publication, reopen and scrub took 252.22 s. The overall run took 277.74 s with a reported maximum resident set of 6.91 GB. Reopening the store during verification took 10.78 s.

| Operation | Observed time |
| --- | ---: |
| Hub startup with a clean index | 10.63 s |
| Lock list across 20 clients | 344.5 ms median, 396.8 ms p95 |
| Historical script across 20 clients | 420.8 ms median, 496.8 ms p95 |
| Fetch and SHA-256 check of an old 256 MiB TIFF | 2.73 s |
| Retrieve all 50,000 script history rows | 0.26 s |
| Open the web queue with 100 pending reviews | 0.27 s |
| Fetch and materialize the stack tip preview | 0.25 s |
| Publish an anchored comment | 4.07 s |

A second user verified the comment at the intended line. After the server stopped, `vcs-server doctor generated/WorldStudio` reopened the hub, rebuilt its chunk index, scrubbed the packs and verified sequence 15. That build copied and serialized hub state for mutations. The follow-up build journals these review events incrementally. These measurements do not establish sustained concurrent write performance. The importer bypasses individual publication transactions, and the workload uses a single hot script and highly shared directories.

The live game run uploaded 1,061,368,129 pack bytes and 1,826,747 delta bytes initially. A later change referring to an existing chunk used 381 delta bytes and zero additional pack bytes. The clone hash checks, sparse reconstruction, pull, checkpoint, backup and restored hub verification passed.

A separate `python3 tools/watch_test.py 250000` run created 250,000 physical small files. Across 15 fresh CLI invocations, warm agent-backed status took 31.38 ms median and 44.72 ms maximum. Pending detected an immediate edit and status detected both the edit and deletion. The timings exclude initial snapshot and watcher startup.

## Remaining limits

The full tree can still expand in memory during iteration, editing or checkout. A damaged lazy page can abort a command that requires full iteration. Keep independent backups. The initial clone still sends full metadata. The simulation did not measure a full 330 GB clone, hundreds of gigabytes of distinct binaries, wide-area network conditions or a multi-day session with 20 writers. The [workflow guide](WORKFLOWS.md) describes Godot dependency and merge limits.
