# Stacksave · Studio evaluation

**16 December 2026 · Feature freeze · Apple M5 Pro, macOS 26.6 · Godot 4.4.1**

## Recommendation

**Use Stacksave for a backed-up Godot pilot. Keep the existing repository authoritative for production.** Its strongest case is a programmer who wants to make small, dependent changes in Godot, work offline, review the combined result, approve individual layers and avoid sending unrelated edits. Its most serious operational risk is growth of the replicated history. Cluster garbage collection and checkpoint rotation are disabled. The next performance priorities are restoring large assets and bounding the local checkout cache.

| Decision | What the evidence supports |
|---|---|
| A programmer edits a script in a project with 5,000 materials | The fresh Stacksave CLI took 31% less time than Git for 20 edits and retrieved the series in 6.49 ms. Git won fresh-process recording with the script alone. |
| An artist makes a small change to a 256 MiB master | Lore recorded and restored faster. Stacksave recorded a small delta but retained two full cached versions after checkout. See the [binary comparison](#a-painted-terrain-master). |
| A team adds capacity | Three voter endpoints served 2.87 times the stack reads of one endpoint in the same cluster. Asset storage expanded independently during use. The metadata leader still serializes writes. |
| A disk or process disappears | A healthy majority continued through elections. Two distinct durable pack acknowledgements remained mandatory. Replacement, retirement and simulated peer partitions passed on one machine. |
| A studio considers migration | Validate the working set, operators, backups, history requirements and real multi-host failures before switching. The Git bridge loses history information. |

The numbers below come from fresh runs of the workspace. Product documentation describes alternatives where equivalent live experiments were unavailable. There is no overall competitive win established.

## What a team can do

**Create a stack.** Save changes in Godot, check the changed files under Unassigned, choose **Record layer…**, inspect the patch and name it. Make another layer offline. Replacing a selected file, changing the selection or advancing the stack invalidates the preview. A failed confirmation preserves the title. The shortcut records whole saved files. Include changed sidecars explicitly. For partial edits, use named changes and **Capture**.

**Separate work.** Move files between named changes, pick hunks of existing UTF-8 files up to 4 MiB, shelve unfinished work and submit the staged bytes. Whole-file staging follows changed Godot sidecars. Local shelves survive garbage collection and can be shared as immutable copies. After entering selective mode, ordinary bare submit is disabled. The [dock guide](plugins/godot/README.md) explains the difference between recording, staging and capturing.

**Review a stack.** Open the inbox at the combined diff, inspect any layer against its immediate parent, then approve selected layers or all of them. A signed approval targets the reviewed version. Stale commands fail. A prior approval can survive an unrelated parent change when the intervening patch identity and policy remain valid. A same-file parent edit or policy change requires renewed review. Opening a new submission advances the previous-review comparison. Reopening that version preserves the comparison. That history belongs to the local checkout and reviewer. [Review guide](STACK_REVIEW.md)

**Collaborate.** The CLI supports anchored comments, revocation, locks, immutable build labels, history, release streams, local branches, reordering independent changes, undo and recovery. The web queue is read-only. CI can require an exact-revision pass. Studios supply the runner. The migration bridge imports first-parent Git snapshots and local LFS content. Export covers the base and active stack, without original author identity, merge topology or LFS pointers. [Workflow details](WORKFLOWS.md)

**Work with game content.** The dock includes image comparison, audio playback, material spheres and synchronized animation tracks on a reference object. Headless tests checked material and animation state. A person has yet to validate GPU appearance and audio quality. Literal Godot dependencies support focused checkouts. Dynamic or UID-only references can be missed. Scene merge handles independent changes in corresponding ordered sections. Complex edits may need manual resolution. Lock prompts are advisory in the editor. Saving does not automatically acquire a lock.

## Architecture and failure boundaries

```text
Godot dock / CLI
  ├── working files, saved layers, shelves and offline pins
  ├── local journal + witness → metadata pages and immutable packs
  └── signed TLS requests
        ├── self-hosted single hub
        └── studio cluster
              ├── voter A ←→ voter B ←→ voter C     majority commits metadata
              └── leader uploads → storage 1, 2, 3  two durable copies per pack
Client ←──── verified packs or ranges via read tickets ────────┘
```

**Local work.** The [chunker](crates/vcs-chunk/src/lib.rs) inlines content up to 512 bytes. Larger data uses content-defined boundaries with 16 KiB minimum, 64 KiB target and 1 MiB maximum. Immutable containers store independently readable frames. A rebuildable LMDB index maps chunks to packs. Small edits can include up to 64 KiB of new chunk data inside a witnessed journal entry. Submission or maintenance consolidates the data. This cuts synchronous writes during editing and increases journal replay work. Back up the whole repository. Upgrade every client sharing it before writing DLT2 records.

**Offline boundary.** Local edits, history and undo work on available content. Prepare a workspace or stack before disconnecting. Missing content must be fetched while connected. Locks, shared approvals and publication need the studio service. A studio shares a read domain. Offboarding prevents future access through that identity but cannot remove copies already downloaded.

**Metadata.** A single hub is the simplest deployment. An odd voter group starting at three uses Raft, a persisted SQLite log and automatic elections. Reads can use multiple voters after a quorum barrier. Review events can share one commit. Adding voters increases fault tolerance and read capacity while keeping one write authority. A permanently lost voter must be fenced. A survivor stages replacement data for an operator to move once to the new disk. [Cluster operations](STUDIO_CLUSTER.md)

**Binary writes.** A separately provisioned pool places each pack on preferred servers by hash. The default is two durable confirmations across at least three configured servers. Preferred pairs vary, so every server can carry traffic. Failure triggers another attempt. After a first confirmation, a 250 ms delay can trigger one extra upload. A single acknowledgement cannot publish the pack. Metadata quorum is still required. The leader remains on the upload path.

**Binary reads.** The client can process four direct requests concurrently and overlap downloads with local indexing. A 64 MiB scheduling budget counts expected payloads until consumption. A larger pack takes the window alone. Network buffers, reconstruction and duplicate requests can raise memory use above that budget. The hub issues short-lived, pack-specific tickets. Each read starts on one server. After 250 ms without incoming body data another replica can race it. The client cancels the slower request once the winning response verifies. A stream making progress keeps the spare idle. Failed direct reads can fall back through a voter unless direct-only mode is enabled. This optimization covers direct hydration of packs and ranges.

**Repair and retirement.** A leader scans the inventory. Each storage process serializes maintenance disk operations and yields to active foreground disk work for up to 500 ms per operation. This allows progress under load. It does not reserve bandwidth or interrupt existing I/O. A drain removes the target from eligible writes while preserving it as a fallback source. Once enough remaining copies verify, the leader retires the slot automatically. The original files remain intact. Retired credentials and media still need operator handling. [Storage operations](BINARY_STORAGE.md)

## Competitive measurements

### Returning to a 100-layer review

**One changed patch can require 51 fresh approvals.** The comparison view answers what changed. The approval list answers which layers still need a decision. In the policy case, use **Next needing review** to visit the outstanding layers. The current dock shows their status without explaining why the policy invalidated each vote.

The [return-review test](benchmarks/rereview_test.py) started with all 100 layers approved on three voters. The author amended layer 50 three times, with renewed review and approval between submissions. Each edit changed 51 revision IDs. The first 49 layers retained their original approvals. The carried column counts only approvals preserved on rewritten revisions. [Results from three CLI runs and one editor run](benchmarks/freeze-rereview-macos.jsonl)

| Amendment at layer 50 | Carried | Need approval | Layers in previous-review diff | Diff bytes | Open review |
|---|---:|---:|---:|---:|---:|
| Added credits.txt | 50 | 1 | 1 | 102 | 79.15 ms |
| Changed a script also edited at layer 75 | 49 | 2 | 2 | 586 | 80.81 ms |
| Added a TIFF lock rule to .stackpolicy | 0 | 51 | 1 | 103 | 79.63 ms |

The full combined patch was about 90 KB in each case. Diff bytes count only the returned previous-review text. The client still receives the entire review. Open time is the median across three CLI trials, including process startup, signed request, report generation and JSON parsing. It excludes human review and election time. A fourth run used Godot 4.4.1 headlessly to reopen the same review through the live inbox. It checked the combined view, the previous-review shortcut, every approval indicator and navigation through all pending layers with no boxes checked.

In the shared-script case the leader was killed after submission. The surviving majority rejected the old command, preserved 49 eligible approvals and identified both affected layers. In all cases the hub refused stale approvals, the client refused an obsolete digest even after reopening, and landing failed until every required vote was present. Reopening the same version preserved the comparison. In the editor run, pull also refused to overwrite a temporary untracked project. After removing those test files, the reviewer pulled the result. Each completed run verified 100 history entries, all 101 expected file contents, matching journals and offline integrity checks on all three voters.

### Recording and reading GDScript

Each cell is the median total time in milliseconds across three runs. Lower is faster. Each run changed one constant 20 times in a 9,542-byte script. The runner checked the tracked inventory, final script and patch lines. Setup was excluded and tool order varied. [30 observations](benchmarks/freeze-scripts-macos.jsonl) · [Runner](tools/compare.py)

| Client | Record, script only | Read, script only | Record, 5,000 materials | Read, 5,000 materials |
|---|---:|---:|---:|---:|
| Stacksave CLI | 257.98 | 6.21 | 285.57 | 6.49 |
| Stacksave persistent recorder | 171.41 | 11.93 | 206.98 | 14.32 |
| Git 2.55.0 | 238.92 | 7.60 | 412.06 | 7.41 |
| Perforce 2026.1 | 525.74 | 31.21 | 543.25 | 38.79 |
| Lore 0.16.0+3224 | 627.07 | 208.59 | 762.11 | 232.90 |

With 5,000 materials, all three fresh Stacksave runs (276.19–286.02 ms) finished ahead of all three Git runs (406.65–427.55 ms). The median saving was 126.49 ms over 20 edits, about 6.3 ms per edit. This measures command time only. A timed study with programmers would be needed to establish how much time the dock saves during review.

Git used a path commit and reverse patch log. Lore staged and committed offline and read revision pairs. Perforce edited and submitted to a temporary local server and described multiple changes. Stacksave recorded a path and read the stack. Perforce paid publication cost on every change. Only Stacksave had a persistent-process variant. The Godot dock currently starts fresh commands. The sub-millisecond difference between the populated read results for Git and Stacksave is too small to drive a migration.

### A painted terrain master

Each tool recorded the same 268,435,610-byte raw RGBA TIFF, then a 512 × 512 painted rectangle. Each restored the original and the edited version. Both SHA-256 digests had to match the inputs. Times are medians in seconds over three fresh repositories per tool. [15 observations](benchmarks/freeze-terrain-macos.jsonl) · [Runner](tools/compare_asset.py)

| Client | First record | Record edit | Restore original | Restore edit | Added MiB |
|---|---:|---:|---:|---:|---:|
| Stacksave | 1.718 | 0.520 | 1.320 | 1.285 | 16.30 |
| Lore | 0.238 | 0.241 | 0.071 | 0.069 | 13.73 |
| Git LFS 3.8.1 | 0.758 | 0.600 | 0.375 | 0.221 | 256.02 |
| Git | 4.583 | 4.564 | 0.552 | 0.551 | 240.71 |
| Perforce binary | 5.011 | 4.965 | 1.270 | 1.267 | 240.82 |

**Lore won this workload.** Stacksave kept growth far below the fresh Git, LFS and P4 repositories, yet switching back to the original took longer than with any other tool in this run. The result warrants profiling the checkout path before adding more artist features. The [follow-up profile](#why-terrain-checkout-deserves-attention) examines where Stacksave spends time during restore.

Restoring the original took 1.3192–1.3246 s in Stacksave and 0.0690–0.0781 s in Lore. At the medians, a single rollback cost an extra 1.25 s in Stacksave. These three local trials per tool give the observed spread. They cannot predict worst-case delays on a studio network.

The last column in the painted terrain table measures the change in allocated filesystem blocks across the disposable test directory immediately after the second record, excluding the working TIFF. It includes local metadata, caches and the P4 server where applicable. It does not measure network bytes, post-maintenance size or independent physical blocks after filesystem sharing. Plain Git used fresh objects before [garbage collection and repacking](https://git-scm.com/docs/git-gc). LFS used a verified pointer and local cache. P4 used [binary storage](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/file.types.synopsis.base.html) and a local submit. Stacksave used record and layer navigation. Lore used offline stage, commit and sync. Git checked out one path. Different durability and checkout semantics affect the times. File generation, painting, the P4 edit command and independent hash checks were outside the timers. Re-encoded or encrypted content can have very different reuse.

An initial fixture check caught a no-op because the example already contained the proposed paint. The recorded trials use a different region and require distinct hashes. A preliminary run during studio generation was excluded from the three comparison trials.

### What remains on disk after restoring both revisions

**Stacksave used the most local space after switching revisions in this test.** The 16.30 MiB figure above covers recording the edit. Checking out both revisions populated a second store of reconstructed files. Each cached TIFF was about 256 MiB. The local `gc` command kept both.

The table shows **total allocated MiB**, excluding the working TIFF. This separate run used one new repository per tool, the same two SHA-256 digests and the same filesystem accounting as above. The final column shows the result immediately after local `git gc` or `vcs gc`. Both revisions were restored and checked again after maintenance. Dashes mean no maintenance trial. [Measurements](benchmarks/freeze-footprint-macos.jsonl) · [Test-only changes to the runner](benchmarks/freeze-footprint.patch)

| Tool | Both recorded | Original restored | Edit restored | After GC |
|---|---:|---:|---:|---:|
| Stacksave | 268.74 | 525.35 | 781.36 | 781.36 |
| Lore | 244.66 | 244.66 | 244.67 | — |
| Git LFS | 512.15 | 512.15 | 512.15 | 512.15 |
| Perforce binary | 481.62 | 481.62 | 481.62 | — |
| Git | 480.87 | 480.87 | 480.87 | 240.24 |

Plain Git's allocated space roughly halved after repacking this pair. The LFS cache retained both complete objects. Stacksave's local pack collection and raw checkout cache have different lifetimes. The raw cache alone accounted for 512 MiB after the two checkouts. A filesystem may share underlying extents even when it charges blocks to more than one file. These totals cannot be used to infer physical device occupancy, remote storage or a universal compression ratio.

### Why terrain checkout deserves attention

A [main-thread profile](benchmarks/freeze-profile-macos.json) of two Stacksave restores on the same project located two separate costs. The first `vcs prev` spent 329 of 1,000 samples in pack reader initialization, including digest verification. [Pack loading and chunk reading](crates/vcs-store/src/lib.rs) each open the container. On a second visit with the target cached, 290 of 475 samples were in [working-file and rollback checks](crates/vcs-worktree/src/lib.rs) and another 96 in materializing the cached copy. These are sampled call stacks from one machine, not percentages of elapsed time saved by a hypothetical change. The signed transfer test was running concurrently.

The checks protect real data. In a disposable checkout, corrupting one byte of the cached original triggered successful reconstruction from packs. A separate one-byte working edit blocked checkout and survived the refusal. Undoing the injected edit allowed checkout and `fsck` to pass. Future optimization should preserve these behaviors. A useful first experiment is to reuse one verified pack reader within a read operation and measure it with the same recovery tests.

### Direct checkout and failure

A fresh direct-only checkout included the terrain, PSD, script and audio. Each trial verified all four files. Eight observations per cell came from two sets of alternating four paired trials. Both clients used the same cluster within a set. The first set completed all timings before a benchmark timer shadowed the server-start helper. After fixing the harness the second set completed the entire failure scenario. [32 observations](benchmarks/direct-checkout-macos.jsonl) · [Runner](tools/cluster_test.py)

| Reachable copies | Previous sequential client | Parallel client | Reduction |
|---|---:|---:|---:|
| Two | 2.116 s | 1.771 s | 16.3% |
| One | 2.106 s | 1.774 s | 15.8% |

The one-copy case checks availability of existing content. New publication with one copy failed as intended. Both rows use local storage and shared OS caches. The similar times say little about aggregate bandwidth on independent storage hosts.

## What the alternatives offer

| Alternative | Where it has an advantage | Where Stacksave fits |
|---|---|---|
| Git and Git LFS | Git's [patch staging](https://git-scm.com/docs/git-add), [range comparison](https://git-scm.com/docs/git-range-diff), [worktrees](https://git-scm.com/docs/git-worktree) and [partial clone](https://git-scm.com/docs/git-clone) support flexible local workflows. The [Godot Git plugin](https://github.com/godotengine/godot-git-plugin) offers editor integration. [GitHub stacked pull requests](https://docs.github.com/en/pull-requests/how-tos/review-pull-requests/reviewing-stacked-pull-requests) support layer-specific review. [Git LFS](https://github.com/git-lfs/git-lfs/blob/main/docs/man/git-lfs.adoc) separates pointers from payloads and provides locking commands. | A single self-hosted workflow combines named file groups, hunk capture, chunked media, a combined stack diff, selective approval and return-review history. Git is the safer choice when retaining the existing collaboration platform or exact repository history matters most. |
| Perforce P4 | [Changelists](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/p4_change.html), [shelves](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/p4_shelve.html), [exclusive open](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/file.types.synopsis.modifiers.html) and [P4 Code Review](https://help.perforce.com/helix-core/helix-swarm/swarm/current/content/swarm/code-reviews-create-and-update.html) address studio coordination. P4 documents [commit and edge deployments](https://help.perforce.com/helix-core/server-apps/p4sag/current/Content/P4SAG/deployment-architecture.html), [standby failover](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/p4_failover.html) and [offline reconciliation](https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/p4_reconcile.html). | Stacksave lets developers record and reorganize dependent layers locally, then publish them together. Its default studio failover uses quorum elections. P4 is the stronger deployment reference for teams already organized around exclusive checkout, multiple sites and dedicated administrators. |
| Epic Lore | Lore is the closest architectural comparison. Its [design](https://epicgames.github.io/lore/explanation/system-design/) includes content-addressed fragments, lazy retrieval, locks and parallel transfers. Its [FAQ](https://epicgames.github.io/lore/faq/) describes configurable storage backends and hierarchical servers. Lore won the binary test here. | Stacksave's best demonstrated case is the Godot programmer's review loop plus an integrated small-cluster deployment. Benchmark Lore with the studio's own content before choosing a media-heavy workflow. |

These are workflow judgments. The benchmarks exercised installed CLI versions. They did not exercise GitHub's hosted reviewer, P4 Code Review, a shared Lore server or a competitor's production failover. No comparative human usability, total cost or availability score follows from these runs.

## What passed in this freeze

The [test record](benchmarks/freeze-validation.txt) includes selected outputs. Commands ran on one Apple Silicon Mac with Rust 1.100.0, Python 3.9.6, Godot 4.4.1, Pillow 11.3.0 and NumPy 2.0.2. Some large suites ran concurrently, so these timings describe individual runs under mixed load. Cross-tool comparison trials ran sequentially after the large suites finished.

| Area | Verified result |
|---|---|
| Build and formats | Formatting and Clippy with warnings denied passed. Debug and release each passed 57 tests, including subprocess helpers. The release gate requested 10,000 randomized cases. Independent Python generation matched the checked-in chunk table and eight fixture files. |
| Recovery | Process interruption tests covered journal and witness writes, consolidation, checkpoints, checkout transitions, low-space preflight, GC and index rebuild. Backup and restored-hub checks passed. Expected refusals include stale approvals, unauthorized actions and publication from a minority. |
| Daily use | Branch, restore, shelves, staged hunks, sidecars, scene dependencies, undo, Git/LFS round trip, sparse hydration and CI checks passed. A 1,200-file restore took 0.392 s and removal 0.720 s. Warm status over 100,000 files measured 42.0 ms median and 47.4 ms maximum. The watcher detected an edit and deletion. |
| Godot | Fresh fixture import and gameplay smoke passed. Headless editor runs checked drag handling, hunks, previews, selected layer recording, stale edits, initial scan failure and retry, live inbox, layer approval and the previous-review view. |
| Stacks | A 100-layer test with 5,000 materials created layers in 2.34 s and read 100 patches in 123 ms. Submission produced one new pack. Approval, landing and pull completed within 3.79 s total excluding seed and clone. The second checkout received the expected script and no private material edit. |
| Game media | Four 8192² terrain masters plus game assets went through a fresh generated project. The integration upload sent 1,061,368,595 pack bytes. Full clone hashes matched. Eviction reclaimed 139 packs. Ten extra workspaces passed isolation checks. A separate signed loopback transfer verified 1 GiB each way in 10.45 s. |
| Read scaling | Twelve clients performed ten verified stack reads apiece per trial. Sending all traffic to one endpoint of the three-voter cluster returned 176.7 and 176.9 reads/s. Distributing it over three returned 506.6 and 509.6 reads/s. This measures request distribution within one cluster. |
| Five voters | All five members contained 288 comments exactly once. The steady 144 writes reached 62.0/s with 238 ms p95. Killing the leader during another 144 raised p95 to 1.99 s. No lost acknowledged comment was detected. |
| Three voters and terrain | With a voter offline the pool stored 35 packs. Approval across leader loss took 2.30 s. A staged replacement caught up in 3.37 s after startup. Checks covered failed staging, restart, minority refusal, inventory loss and equality after recovery. |
| Storage lifecycle | One copy failed publication. Repair survived an election, a fourth server joined and received 19 existing packs, and a fresh binary was recovered through it alone. A missing reference blocked retirement. After leader loss the drain finished with two matching copies for all 36 packs and intact files on the retired server. |
| Slow servers | Separate TLS tests exercised four simultaneous downloads, partial-body stalls, cancellation, steady streams, corruption, delayed writes and foreground scheduling. These simulations do not measure sustained physical disk saturation. |

### A live leader behind a network partition

All voters stayed running during each split. The [test harness](benchmarks/partition_test.py) routed peer connections through temporary local proxies while clients connected directly to each voter. The proxies either closed cross-group connections and refused retries, or discarded traffic while keeping connections open. Healing cleared stale sockets. Each minority included the initial leader.

| Voters | Fault | Isolated voters | Majority convergence after split | All voters converged after healing |
|---|---|---:|---:|---:|
| 3 | Closed connections | 1 | 1.580 s | 0.378 s |
| 3 | Stalled traffic | 1 | 1.932 s | 0.191 s |
| 5 | Closed connections | 2 | 2.516 s | 0.406 s |
| 5 | Stalled traffic | 2 | 2.219 s | 0.315 s |

In each case the majority took new locks, submitted a two-layer stack, accepted another user's approval, landed the stack and labeled the result. Across the four cases, minority endpoints refused 10 write attempts and six signed reads. Their applied indexes stayed at the pre-split boundary. The attempted minority lock never appeared in the recovered state.

Each voter served a fresh clone after healing and another after restarting the whole group. All 32 clones matched the expected GDScript and 3 MiB binary byte for byte. The label survived. Every voter passed the offline doctor check and journals matched within each group. [Four observations](benchmarks/freeze-partition-macos.jsonl)

Times measure observed agreement on leader and applied index, polled at roughly 80 ms intervals. They exclude the subsequent stack workflow and client-level verification. Each row is one run with voter-local storage on the same Mac. These four runs cover symmetric isolation. The next experiment separates direction of connection initiation from storage reachability.

### Directional peer failure with a storage outage

**The metadata majority could keep taking locks, but it could not publish a new binary with only one reachable storage server.** After a second storage route became available, the same saved two-layer stack went through review, approval and landing. The first attempt left the review inbox empty. A rejected upload can leave unreferenced bytes.

The [pooled test](benchmarks/partition_test.py) kept three storage servers running and blocked voter access to two of them. At the same time, it blocked new and existing peer connections initiated across the split in one direction. Requests initiated in the other direction still passed through the proxies. The minority included the initial leader. The test checked the failure reason, took a lock during the storage outage and restored access to just one more store before retrying. The two reachable stores then had matching SHA-256 pack digests. The third had no pack. Only after the stack landed did the test restore all routes.

| Voters | Blocked peer connections | Majority convergence | Convergence after healing | Verified fresh clones |
|---|---|---:|---:|---:|
| 3 | From minority | 1.580 s | 0.293 s | 6 |
| 3 | To minority | 4.048 s | 0.189 s | 6 |
| 5 | From minority | 1.710 s | 0.602 s | 10 |
| 5 | To minority | 3.846 s | 0.672 s | 10 |

Across these four runs, minority endpoints refused ten writes and six signed reads. Every voter served the exact 3 MiB binary, script and label after healing and again after a complete voter restart. Each group passed journal equality and offline integrity checks. The [pooled observations](benchmarks/freeze-partition-pooled-macos.jsonl) include timing and journal digests. The [repeat of the original symmetric tests](benchmarks/freeze-partition-repeat-macos.jsonl) also passed all four cases with the revised harness.

These are single observations per condition. The proxy controls which side can initiate an HTTPS connection. It does not simulate loss of individual packets in one direction on an established TCP stream. Storage processes stayed up, periodic repair was disabled and the checkout clients used direct storage reads. These timings exclude end-to-end upload and client retries.

### Sustained transfer through one hub

The frozen release uploaded **100 GiB** and downloaded **100 GiB** in **955.05 seconds** over signed HTTP/2 on loopback. All [100 checkpoints](benchmarks/freeze-transfer-macos.csv) were consecutive. Each direction accounted for 107,383,689,600 pack bytes including container framing. The [transfer driver](crates/vcs-client/examples/transfer.rs) created 1,600 packs from 102,400 generated 1 MiB blocks. Each round matched the returned pack identities to the expected set, read and verified the chunks and required that no expected pack remained outstanding.

The aggregate payload rate was 214.4 MiB/s across the alternating uploads and downloads. That rate includes generation, negotiation, local disk work and verification. It cannot predict network-only speed, concurrent client throughput or replication performance. The storage comparison and restore profiling overlapped the early rounds. The temporary hub was removed after the test.

### Studio-scale simulation

The [generator](crates/vcs-sim/examples/studio.rs) checked **252,859 paths, 330,765,560,955 logical bytes, 571,375 live chunks, 50,000 landed changes, 100 pending layers, 15,100 reviews and five release streams**. It reopened the store, walked history, checked tree identity and reachability, and scrubbed all packs. Generation and verification took 253.34 s. Disk use before live requests was 22,983,736 KiB, about 21.92 GiB.

Four source masters generated 90 variants and the workload deliberately repeated content. The resulting storage ratio should not be used for capacity planning. One bulk import created the history. Five release heads share ancestry. The playable fixture is separate from the many synthetic zones. See [workload construction](STUDIO.md).

The [load driver](tools/studio_load.py) used 20 workspaces and 12 identities. Server startup took 10.23 s. Lock queries took 200 ms median and 300 ms p95. Historical script fetches took 314 ms median and 372 ms p95. A historical TIFF matched SHA-256 in 2.58 s. Listing 50,000 history rows took 0.21 s. The queue returned 100 reviews in 0.22 s. A stack preview took 0.18 s. An anchored comment was acknowledged in 0.04 s and a second user verified its location. These clients retrieved selected content. None cloned 330 GB.

## Risks and decisions for the next session

**Risks before production adoption**

1. Replicated history grows without cluster GC or checkpoint rotation. Old review metadata, upload parts, index size and disk headroom need explicit limits. A full disk during an election remains a serious untested scenario.
2. Everything ran on one host. Simulated peer partitions and process failures leave independent-disk durability, packet-level asymmetric loss, recovery under power loss, cross-site latency and service availability targets unproven. Keep an independent restore point even with a spare replica.
3. Voters share trust material and the studio shares a read domain. Credentials, backups and staged replacements require private handling. Review access controls and restore procedures before admitting contractors. No independent security audit was performed.
4. This workspace has no Git HEAD. The [source manifest](benchmarks/freeze-source.sha256) identifies tested files. It cannot replace an independently backed-up release. Mixed-version upgrades, Windows, Linux, physical hardware failure, interactive GPU playback and a long-running production soak remain unverified here.
5. A large checkout can expand full trees in memory. The file replacement sequence supports recovery but does not atomically swap a whole working tree. Symlinks and special files are unsupported. Cross-platform filename and permission behavior needs real projects.

**Decisions left open for you.** No feature work was started to resolve these.

| Decision | Why it matters | Recommendation for a pilot |
|---|---|---|
| How should the dock explain approvals invalidated by policy? | One changed layer left 51 pending decisions. | Show the reason and affected range beside the previous-review diff. Keep explicit approval. |
| How much local space may Stacksave reserve for reconstructed assets? | Two visited versions of a single 256 MiB file left a 512 MiB cache. | Establish a per-workspace limit and explicit offline pin behavior before automatic eviction. |
| What should happen to old review versions, abandoned uploads and expired shelves, and how long must they remain restorable? | Safe cluster compaction and recovery depend on a retention contract. | Keep landed history, active reviews, pins and explicit archives. Establish expiry and a tested backup window before automatic deletion. |
| Is the first installation one trusted team, or do contractors require restricted content? | Current read access spans the studio. Hiding paths with sparse checkout is not authorization. | Use one trusted group for the pilot. Require isolation before granting external access. |
| Which actual machines, storage devices and failure targets define the deployment? | A loopback result cannot predict the studio's recovery time or prove independent copies. | Test three independent failure domains and a separate restore destination. Measure time to resume writes and time to restore redundancy separately. |
| Which real project and artist workflows should decide adoption? | Lore's restoration lead and the programmer results point in different directions. | Compare the same team's Godot stack review, re-review, large texture rollback and disconnected session. Track mistakes and completion time as well as throughput. |

The already chosen defaults remain in place. Godot opens combined review, recording targets selected changed files, unchanged approvals survive eligible unrelated edits, reads race a spare after a stall, repairs yield to foreground work, and verified retirement leaves old media intact.

## Reproduction

Use a disposable folder for each generated hub and game. Build the release binaries and examples. Point GODOT at the editor and PYTHON at a Python environment with the [fixture dependencies](tools/fixture-requirements.txt). For this Mac the protobuf compiler was supplied through PROTOC. The comparison tools also need local Git, Git LFS, Lore, p4 and p4d. The direct comparison requires a saved previous client executable. Commands below assume the repository root.

```sh
cargo test --workspace --locked
STACK_STORAGE=1 STACK_VOTERS=5 STACK_REPLACE=1 STACK_WRITES=12 sh tools/check.sh
STACK_MEASURE=1 python3 tools/cluster_test.py
python3 benchmarks/partition_test.py
python3 benchmarks/partition_test.py --pooled
STACK_FAIL_FIRST_SCAN=1 python3 tools/godot_dock_test.py
python3 benchmarks/rereview_test.py  # Set GODOT to include live editor navigation.
STACK_FUNCTIONS=128 STACK_ASSETS=5000 python3 tools/stack_load.py
python3 tools/transfer.py 1
python3 tools/transfer.py 100
sh tools/large_check.sh generated/ReportGame
sh tools/studio_check.sh generated/ReportStudio generated/ReportGame
terrain="$PWD/generated/ReportGame/masters/terrain-0000.tiff"
STACK_STORAGE=1 STACK_REPLACE=1 STACK_TERRAIN="$terrain" \
  STACK_READ_BASELINE=/path/to/previous/vcs python3 tools/cluster_test.py
STACK_FUNCTIONS=128 STACK_ASSETS=0 python3 tools/compare.py 20
STACK_FUNCTIONS=128 STACK_ASSETS=5000 python3 tools/compare.py 20
"$PYTHON" tools/compare_asset.py "$terrain"
```

For the script tests the three orders were Git, Stacksave, persistent Stacksave, Lore, P4 then Lore, P4, persistent Stacksave, Stacksave, Git then persistent Stacksave, Git, P4, Stacksave, Lore. The binary rows preserve their actual order. Use the names in the JSON files as trailing command arguments. The independent format scripts write fixtures, so run them in a scratch directory and compare the output. The [validation notes](VALIDATION.md) include earlier experiments. The 100 GiB run requires a fresh temporary hub and more than 145 GiB of free disk space. The runner removes its temporary hub on exit.
