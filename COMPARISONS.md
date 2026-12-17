# Programmer workflow measurements

All measurements here used release binaries on one Apple Silicon Mac. These runs measure specific workflows. They do not establish an overall winner for studio deployment.

## Recording a script larger than the inline limit

The [42 measurements](benchmarks/gdscript-macos.jsonl) cover 20 edits to a 9,542-byte GDScript with 128 generated functions. Each edit changes one constant. The [runner](tools/compare.py) checks all additions in order, the removed lines, the final file and the initial asset inventory. The table gives the median of three trials per configuration in milliseconds. Each column covers all 20 edits or all 20 patches. Lower is faster.

| Workflow | Record, script only | Read, script only | Record, 5k materials | Read, 5k materials |
|---|---:|---:|---:|---:|
| Stacksave CLI | 262.23 | 6.43 | 281.25 | 6.52 |
| Stacksave persistent recorder | 169.29 | 11.70 | 201.89 | 14.84 |
| Previous Stacksave CLI | 567.88 | 9.12 | 630.49 | 9.05 |
| Previous persistent recorder | 500.56 | 15.96 | 512.08 | 16.69 |
| Git 2.55.0 | 224.81 | 7.36 | 416.18 | 7.60 |
| Perforce 2026.1 | 542.89 | 35.01 | 577.34 | 38.70 |
| Lore 0.16.0 | 635.34 | 213.35 | 766.87 | 236.59 |

With 5,000 materials the fresh Stacksave CLI took 55% less recording time than the previous build and 32% less than Git. Git retained a 37 ms advantage for recording the script-only series with fresh processes. Stacksave's fastest recording result used one long-lived CLI process. The Godot dock currently starts a new process per action.

The local journal now carries small packs with the edit. The first ordinary writer, including submit, pays consolidation cost. To exercise that path separately, `STACK_FUNCTIONS=128 STACK_ASSETS=5000 python3 tools/stack_load.py` recorded 100 layers in 1.41 seconds. It verified that submission produced one consolidated pack, read all patches in 85 ms and finished approval, landing and pull in 2.56 seconds total on a local TLS hub. The reviewer received the exact script. An unrelated material edit stayed private.

Run `STACK_FUNCTIONS=128 STACK_ASSETS=5000 python3 tools/compare.py 20` and repeat with zero assets. The previous binaries were measured separately using STACKSAVE_BIN. The comparisons exclude initial setup and publication except for Perforce, which submits to a temporary local server. Only Stacksave had a persistent recorder in this test. Patch retrieval is measured separately from recording. No hosted reviews, device failures or human decision times are included.

## Editing one script in a populated Godot project

Each project starts with player.gd and distinct StandardMaterial3D resources in directories of 100 files each. The [raw runs](benchmarks/materials-macos.jsonl) include three trials with 5,000 materials in varying tool order and one exploratory run with 25,000. The latter finished during a build, so use the three-run medians for comparisons. All entries are milliseconds for the entire 20-edit series. Lower is faster.

| Tool | Record at 5k | Read at 5k | Record at 25k | Read at 25k |
| --- | ---: | ---: | ---: | ---: |
| Stacksave CLI | 277.95 | 4.79 | 282.94 | 5.21 |
| Stacksave persistent recorder | 196.18 | 11.01 | 204.45 | 11.10 |
| Git 2.55.0 | 408.49 | 6.85 | 1,105.07 | 11.42 |
| Perforce 2026.1 | 552.20 | 37.21 | 561.56 | 32.92 |
| Lore 0.16.0 | 749.13 | 230.07 | 785.36 | 236.59 |

At 5,000 materials, fresh Stacksave CLI processes recorded the series in 32% less time than Git. A script-only record reads the named paths and rewrites the affected tree pages, sharing unchanged directories. Record without paths still scans the workspace. Use the vcs-scan variant to measure that cost.

The [runner](tools/compare.py) excludes setup, including the initial commit and Stacksave checkpoint. It verifies every material path in each tool's inventory and checks all 20 added and removed lines. Each timed edit includes writing player.gd. Git commits that path, Stacksave records that path, Lore stages and commits, and Perforce opens the file and submits to a local server. The persistent recorder starts during the first timed edit. Reading launches a separate process while the recorder is idle. Stacksave skips the base with `show --stack --from 2`. Git reads a patch log, Perforce describes all changes together and Lore diffs successive pairs. Only Perforce publishes each edit during timing. The small text resources test metadata scaling. They say little about binary transfer, hosted reviews or human effort.

## Local checkout

On this Mac, two consecutive [checkout runs](tools/checkout_load.py) restored 1,200 distinct materials in 19.032 seconds before the checkout changes and 0.289 seconds afterward. Removing them took 9.754 and 0.400 seconds respectively. Both runs verified all bytes and deletions. This is one pair of runs on one filesystem.

Inline content now goes directly to staging. Each batch flushes files before publishing and syncs each affected directory once. On macOS the batch uses fsync for each file followed by [F_FULLFSYNC](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fcntl.2.html) per device, with individual syncs on unsupported filesystems. The process interruption tests exercise rollback and commit recovery. They cannot establish hardware behavior after power loss.

## Earlier script-only baseline

The earlier [comparison script](tools/compare.py) created fresh temporary projects, records a base file, then writes a sequence of one-line edits to a Godot script. It checks for the exact added and deleted lines in the resulting patches. Recording includes the file write and CLI calls. Reading excludes verification time. These numbers are medians of three 20-edit runs and a separate single 100-edit run. Smaller times are better. See [the raw runs](benchmarks/programmer-macos.jsonl) in execution order.

| Workflow | Record 20 | Read 20 | Record 100 | Read 100 |
| --- | ---: | ---: | ---: | ---: |
| Git 2.55.0 | 216 ms | 6.91 ms | 1,124 ms | 16.08 ms |
| Stacksave CLI | 259 ms | 4.66 ms | 1,308 ms | 5.79 ms |
| Stacksave persistent recorder | 177 ms | 10.59 ms | 1,028 ms | 11.89 ms |
| Perforce 2026.1 | 534 ms | 36.83 ms | 2,847 ms | 113.17 ms |
| Lore 0.16.0 | 635 ms | 213.20 ms | 3,543 ms | 1,168.53 ms |

Git was faster than launching Stacksave afresh for each edit. Keeping the Stacksave recorder open reversed that result. A Stacksave CLI read of the full series was fastest in these runs. The session row uses a separate CLI read while the recorder remains idle. Read timings at this scale are sensitive to process startup and scheduling.

- Git uses a path-specific commit and one reverse patch log. Git LFS is unnecessary for the script. Lore uses an offline repository, stage and commit per edit and a diff between each pair of revision signatures. Perforce uses edit, submit and a multi-change describe against a temporary local p4d. Perforce publishes to a server on each step. The other tools record locally.
- Stacksave uses record and show --stack, including its initial base layer in the display. The persistent variant uses record --stdin with one durable response per edit. It pays startup when recording the base. No competing persistent API was tested. Each tool uses its own default durability settings.
- These are linear patch creation and retrieval tests. They do not compare hosted reviews, human reading speed, Godot editor overhead or the cost of running a production service. Git hosting services, Perforce Swarm and Lore server workflows were outside this test.

## Team workflow and redundancy

With 5,000 tracked materials, [the stack test](tools/stack_load.py) recorded 100 script layers in 1.42 seconds, fetched all patches in 51 ms and finished in 2.46 seconds including submit, approval, land and pull. Initial seeding and clone are excluded. It verified a private material edit stayed local. The Godot regression also reopened a partially approved stack on the combined diff with empty checkboxes.

The [100-layer test](tools/stack_load.py) completed in 3.25 seconds, including 1.36 seconds of local creation and 61 ms to return 100 patches in one review. With an explicit saved-stack preview and version checks the two follow-ups took 4.19 seconds under concurrent disk load and 2.73 seconds in the final integration run. The final run included 1.20 seconds of creation and 42 ms of patch retrieval. The original [studio run](STUDIO.md) took 43 seconds using separate per-layer review and approval commands. The new run uses an explicit whole-stack approval. Both verify the result after landing and pulling.

The [read benchmark](crates/vcs-client/examples/review_load.rs) uses 12 long-lived pinned HTTPS clients, ten requests each, against the same three running processes. It verifies every layer response against the warm-up hash. Each request reads two pending layers that change a 3 MiB binary and a script. The first and last rounds each used only the leader, at 185.0 and 185.1 reviews/s. The two middle rounds distributed clients evenly across all voters, at 531.0 and 531.1 reviews/s. This is **2.87×** the mean leader-only throughput. A repeat after the approval changes measured 188.4 and 186.9 reads/s for the leader and 525.4 and 527.9 reads/s across the three voters, or **2.81×**. The approval following leader failure took 2.73 seconds. This repeat overlapped the end of the editor tests. It measures parallel read serving with a quorum barrier. Writes still go through the elected leader.

In a separate [failure test](tools/cluster_test.py), a voter was stopped before a 263,689,690-byte pack upload including a terrain TIFF. The voter caught up from the other two. After killing the leader, the next approval succeeded in 1.92 seconds. The pulled file and direct clones from all three members matched the original 268,435,610-byte TIFF by SHA-256. One remaining voter refused a lock. After restoring quorum and restarting all members, all three journals matched byte for byte and all three passed doctor.

The Godot integration run used the real headless editor against three voters. It opened the inbox, switched between combined and per-layer patches, selected all, deselected the second layer, and approved the first. Landing was refused until the second approval. The standalone BeaconDrift test uploaded 1,061,368,129 pack bytes, checked clone hashes and sparse reads, and verified the hub and its restored backup.

## Concurrent code review writes

The [write driver](crates/vcs-client/examples/write_load.rs) uses 12 simultaneous HTTP/2 clients with separate device IDs and three signing identities. Each adds 12 unique comments to one submitted layer. A second round kills the leader while clients are writing. The [cluster test](tools/cluster_test.py) checks all 288 unique comments exactly once on each voter, restarts the group and compares journals. All three runs passed those checks. See [raw timings](benchmarks/review-writes-macos.jsonl).

| Leader behavior | Steady writes/s | Median latency | 95th percentile | 144 writes with election |
| --- | ---: | ---: | ---: | ---: |
| One Raft entry per comment | 21.5 | 555.1 ms | 614.1 ms | 7.475 s |
| Group pending events before quorum | 134.8 | 90.0 ms | 96.3 ms | 2.764 s |
| Grouped, after live Godot review | 132.9 | 89.9 ms | 102.7 ms | 3.559 s |

Grouping increased throughput by 6.3× in the paired run on one Mac. The second grouped run included a prior script resubmission from the editor test. Election timing varies. These short runs exercise one busy review with three local voters. Large uploads, lands, stack approvals and multi-host traffic require separate measurements. Writes still have a single leader.

## Replacing a failed voter

A separate [disk-loss run](tools/cluster_test.py) removed the original leader's entire temporary directory. It forced a failed staging attempt and restarted the surviving pair. A reviewer committed a label while the leader prepared a 268,435,610-byte terrain TIFF and other project data. From the successful retry through staging, a same-disk directory move, startup and catch-up took 2.56 seconds. The replacement then became leader when the donor stopped and accepted another label. A [repeat with a pre-start doctor check](benchmarks/voter-recovery-macos.jsonl) took 2.94 seconds. The pair accepted a new label after donor loss in both runs. All three clones matched the source TIFF by SHA-256. The test ran on one Mac. The timing excludes the intentionally failed first attempt, physical disk provisioning and network transfer between hosts.

## Aged hub

On a separate working copy of [WorldStudio](STUDIO.md), 20 workspaces using 12 identities fetched historical scripts in 362 ms median and 404 ms p95. The prior run measured 421 ms and 497 ms. One historical TIFF verified in 2.56 seconds. A signed line comment took 40 ms and a second identity read the anchor. The previous 4.07-second path fetched an interdiff again and rewrote the whole hub. The new path uses the local reviewed revision, verifies it at the hub and journals the event. The workload uses 50,000 seeded landed revisions. This was a single server. Doctor verified sequence 17. With the reusable chunk index, the first signed read took 10.57 seconds from launch and 10.44 seconds after a forced stop and restart. Both runs read all 100 pending layers and found the saved comment.

## Reproduce

Build the release binaries and examples per the README. Place git, lore, p4 and p4d on PATH or in target/baselines. The comparison starts its own temporary Perforce server on loopback. Supply the terrain and game only after generating BeaconDrift.

```sh
STACK_ASSETS=5000 python3 tools/compare.py 20
STACK_ASSETS=5000 python3 tools/compare.py 20 lore p4 vcs-session vcs git
STACK_ASSETS=5000 python3 tools/compare.py 20 vcs-session git p4 vcs lore
STACK_ASSETS=25000 python3 tools/compare.py 20
STACK_ASSETS=5000 python3 tools/stack_load.py
python3 tools/checkout_load.py 1200
python3 tools/compare.py 20
python3 tools/compare.py 100
python3 tools/stack_load.py
STACK_MEASURE=1 python3 tools/cluster_test.py
STACK_WRITES=12 python3 tools/cluster_test.py
STACK_REPLACE=1 STACK_TERRAIN="$PWD/generated/BeaconDrift/masters/terrain-0000.tiff" python3 tools/cluster_test.py
GODOT=/path/to/godot sh tools/check.sh
python3 tools/e2e.py generated/BeaconDrift
```

Remaining comparison work includes separate physical hosts, slow networks, sustained concurrent writers, much larger distinct binary sets, persistent competitors, review services, and usability trials with programmers. The [cluster guide](STUDIO_CLUSTER.md) documents operational limits.

## Five voters and independent asset storage

In the [five-voter run](benchmarks/five-voters-macos.jsonl), 15 persistent clients each verified ten stack reads. The same five processes ran throughout. The test spread clients over one, three and five destinations, then reversed that order.

| Destinations | First pass, reads/s | Return pass, reads/s | Mean |
|---|---:|---:|---:|
| Leader only | 176.3 | 176.1 | 176.2 |
| Three voters | 511.7 | 529.1 | 520.4 |
| Five voters | 798.5 | 829.9 | 814.2 |

Using all five destinations delivered 4.62 times the leader-only read rate on one Mac. This measures routing within the same group. It does not measure the effect of adding physical hosts. With two unavailable voters including the leader, three survivors accepted writes and staged a replacement. All five eventually showed exactly one copy of each of 288 test comments. A minority refused writes.

A separate [three-voter asset run](benchmarks/storage-macos.jsonl) uploaded 263,714,107 pack bytes, including data from a 256 MiB terrain TIFF. Each voter retained 3,131,692 bytes of Raft entries across the workload. This excludes indexes, journals, SQLite overhead and backups. The audit detected 35 under-replicated packs after one set was damaged. Repair restored the two-copy target and placed 15 packs on the fourth server. Placement varies with endpoint addresses.

These tests establish local scaling and recovery behavior. A fair competitive result still needs matched multi-host projects, hardware, client concurrency and failure conditions across Stacksave, Git, Perforce and Lore.
