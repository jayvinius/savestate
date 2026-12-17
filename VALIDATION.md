# Stacksave implementation and verification report

## Recording a Godot layer

Run `python3 tools/local_test.py` to check that preview leaves the pack directory untouched and confirmation rejects a changed selection, changed bytes, staged work or a different stack tip. The [Godot dock test](tools/godot_dock_test.py) checks two of three files, edits a file after preview and verifies the rejected attempt keeps the title. It then records the refreshed selection and checks the private edit remains outside the layer.

Run `cargo test --release --locked journal_pack_restart` to interrupt a child process during a journal write, after journal and witness flushes and during consolidation. The test reopens the checkout and verifies recovery through checkpoint and index rebuild.

Run `STACK_FUNCTIONS=128 STACK_ASSETS=5000 python3 tools/stack_load.py` with release binaries. This records 100 revisions of a script larger than the inline limit, checks that submission adds exactly one new pack and reads the patches. It also checks the landed script on a second checkout and verifies an unrelated material edit stays private. See the [local comparisons](COMPARISONS.md) for timings.

## Review and checkout regressions

The [live Godot review](tools/godot_review_test.py) reopens a partially approved stack, checks the combined view and switches to the remaining layer. The [TLS test](tools/e2e.py) checks changed and unrelated parent files, stale receipts, revocation and a change followed by a revert. The [checkout crash matrix](crates/vcs-worktree/src/recovery.rs) exits child processes after staging, writing intent, partially applying edits, publishing files and committing metadata. Each case runs recovery twice. The [checkout test](tools/checkout_load.py) verifies restored bytes and removal for 1,200 Godot materials in the standard gate. Physical power interruption remains untested.

The editor test launches Godot a second time after the author publishes a new speed constant. It checks the combined view opens first, the previous-review view shows both speeds, the unchanged PSD is absent there and approval boxes stay clear. The CLI tests cover skipped submissions, a shared checkout with two identities, partial landing and reopening the same comparison. Run `STACK_FAIL_FIRST_SCAN=1 python3 tools/godot_dock_test.py` to inject an initial status failure and exercise the read-only retry.

Run `STACK_WRITES=12 python3 tools/cluster_test.py` for concurrent annotations through leader failure. It verifies all 288 annotations on each member, then checks restart, journal equality and doctor. The ordinary cluster test separately kills the leader immediately before a stack approval. The grouped-event unit test checks a repeated signature, conflicting nonce reuse and an obsolete revision alongside valid events. Preparation leaves no tentative state visible.

## Larger clusters and independent asset storage

Run the following from the repository root with release binaries and examples built. The fixture path is optional. Without it the test generates a smaller PSD and audio fixture.

```sh
STACK_VOTERS=5 STACK_MEASURE=1 STACK_WRITES=12 STACK_REPLACE=1 python3 tools/cluster_test.py
STACK_STORAGE=1 STACK_VOTERS=5 STACK_WRITES=12 STACK_REPLACE=1 python3 tools/cluster_test.py
STACK_STORAGE=1 STACK_REPLACE=1 STACK_TERRAIN="$PWD/generated/BeaconDrift/masters/terrain-0000.tiff" python3 tools/cluster_test.py
```

The pool test refuses publication with one copy, attempts another metadata write during a stalled transfer, verifies a sparse direct checkout, restores a standalone backup and checks replica contents by SHA-256. It damages one complete set of packs, requires the audit to fail and checks redundancy after offline repair. It later expands the running pool after online recovery. It checks retained Raft entries for embedded pack headers and measures their total size. These are separate processes sharing a machine. Test power loss, real partitions and independent disks before relying on these results for a deployment.

### Slow replicas and foreground traffic

Run `cargo test --release --locked -p vcs-server storage:: -- --nocapture`. The slow-server regression binds three TLS listeners. The first preferred server accepts the upload body and delays its refusal by three seconds. The test requires the two other servers to store byte-identical packs before the call returns in under two seconds. On the development Mac the original implementation took 3.05 seconds and missed that deadline. The updated run took 302 ms. These are individual observations with a tiny pack on loopback.

The priority regression holds a foreground activity guard, queues a maintenance write and reads another pack with a signed checkout ticket. It checks the exact response bytes, releases the guard and verifies the queued write succeeds. It then holds another guard while a maintenance probe must complete within two seconds. This exercises scheduling and starvation protection. It does not measure throughput under disk saturation.

The five-voter run verified 288 comments exactly once on each voter, rejected publication with only one active storage server and completed retirement after a leader change. A separate three-voter run used a 268,435,610-byte terrain file. It checked 35 initial packs, added a new binary through the fourth server and required at least two SHA-256 matches for each of 36 packs after retirement. The test compared the old server’s file names and hashes before shutting it down. Both runs used separate processes on one Mac.

### Automatic storage recovery

The test disables automatic repair during the offline audit so that damage remains observable. It then starts the voters with a two-second scan delay, moves the only trusted copy of a pack out of reach and corrupts the remaining copies. Both the leader and its elected successor must report the pack as unavailable. The current test stops one of three storage processes, returns one intact source, acquires a file lock and waits for the leader to restore redundancy. It checks both copies by SHA-256 and verifies that the source modification time did not change. It then releases the lock and checks convergence.

In the earlier [recorded recovery runs](benchmarks/online-repair-macos.jsonl), the terrain workload restored 14 of 35 packs to target with two reachable servers. Other packs already had enough copies. Placement depends on the endpoint addresses. The test exercises recovery after leader loss, with a lock held during recovery. It does not measure interactive latency during sustained disk saturation.

### Online expansion

The [online expansion runs](benchmarks/online-expansion-macos.jsonl) used three and five voters on loopback. One voter was stopped when the operator added a fourth storage server. The test first rejects an unreachable server. It then starts the server, races a label write against expansion, repeats the expansion request and attempts to revert the pool. The lagging voter rejoins. The test verifies that the leader scanned the expanded pool, checks copies on the new server by SHA-256, forces an election and restarts a voter with an intentionally stale pool file.

In the terrain run the new server received 15 of 35 existing packs. With only the second and fourth storage servers running, the author submitted a new 1 MiB binary. After stopping the second server, the reviewer reconstructed the exact bytes through direct download from the fourth. The other run also verified all 288 concurrent review comments and the live Godot workflow. These tests establish availability in those scenarios. They do not measure service latency during expansion.

### Retiring a storage server

The [drain runs](benchmarks/storage-drain-macos.jsonl) continued the expansion scenario with only the fourth storage server reachable. The test started a drain, repeated it and rejected a conflicting request. It hid one committed reference, required a failed scan and restored the file. With no eligible destinations online, retirement remained pending. The test stopped the leader, committed a label on the successor and used a fresh client cache to read the new asset from the draining server.

After storage connectivity returned, the successor completed retirement. The test checked the outgoing pack set and SHA-256 digests for changes, stopped that server, retried the previous expansion and verified at least two matching copies of every expected pack elsewhere. The three-voter terrain project had 36 packs. The five-voter run had three. A fresh checkout reconstructed the 1 MiB review asset after shutdown.

A follow-up run brought one eligible server back before the others and attempted a new upload. The server rejected it for insufficient replicas even though the draining server remained reachable. A separate upgrade test created the version-1 database layout from a stopped test voter. It verified that opening the voter populated the version-2 inventory from existing references and that deleting the inventory after migration caused `doctor` to fail. Upgrades depend on the integrity of the pre-existing references. All of these tests use local processes and temporary directories. They do not establish independent hardware durability or the effect of prolonged network partitions.

## Recovery with a permanently lost voter

Run `STACK_REPLACE=1 python3 tools/cluster_test.py` to destroy one temporary voter directory after leader loss. The test rejects non-admin and unfenced requests, a reachable voter and a repeated retired ID. It forces a staging error after retirement and restarts both survivors. It verifies membership through the CLI, writes while the image awaits transfer, moves the staged image, checks the new voter and kills the donor. The remaining pair must commit a label. All replicas must serve the same labels and binary bytes, pass doctor and have identical journals after restart. The final fault deletes the membership row on a disposable stopped voter and requires doctor to fail.

With `STACK_TERRAIN` also set, a separate client must finish a label write during the live copy. Use the [comparison commands](COMPARISONS.md#reproduce). The Linux CI job combines replacement with concurrent comments. These tests use local processes and simulated loss of one directory. They do not exercise a physical power cut, a real host transfer or all possible network partitions.

## Studio follow-up

See the [comparison report](COMPARISONS.md), [cluster guide](STUDIO_CLUSTER.md) and [stack review guide](STACK_REVIEW.md) for the subsequent implementations, tests and limits. The sprint table records the earlier baseline.

## Scope

This is a working prototype covering the local, offline and self-hosted workflows in sprints 2–9. The original [technical plan](technical-implementation-plan.md) describes the target architecture. The table distinguishes current behavior from the remaining acceptance gates.

| Sprint | Implemented and exercised | Remaining work |
| --- | --- | --- |
| 2 · Durable core | Separate LMDB environments, verified control snapshots, journal replay, witnesses, deterministic Prolly roots and directory hashes, three-way merges and operation records. | The working index keeps flat file manifests and full views. Persist independently addressable internal nodes and support full concurrent View DAG merging. Map-full injection tests recovery, not automatic map resizing. |
| 3 · Local workflow | Editing stack ancestors, descendant rebase, file-level split/squash/absorb, undo, references to binary conflict sides and pack compaction. | Local publication and collection use exclusive access. Hunk-level absorb, general branch topology, automated retention and cross-platform power-loss testing remain open. |
| 4 · Workspaces | Shared immutable store, independent workspace states, reflink-or-copy materialization, dirty-file checks, sparse checkout and isolated conflict side files. | Validate physical block sharing and isolation on Linux and Windows. Validate Unix executable restoration across platforms. Symlinks are rejected today. |
| 5 · Watcher | Persistent agent, native notifications, request-specific sentinel, incremental status and pending queries, full-scan fallback, offline preparation and large-file tracking guard. | Snapshots still scan the project. Add background generation-gated chunking, simulated event loss across platforms and explicit USN recovery. |
| 6 · Hub | Single-repository TLS hub, pinned certificate, signed HTTP/2 CBOR requests, resumable sessions, chunk negotiation, verified range reads, incremental stack transfer, shared shelves, remote streams and grouped control commits. | The wire protocol uses Ed25519 request signatures and a generated self-signed TLS identity. The planned JWT/CA contract, hierarchical graph negotiation, arbitrary repository namespace and protocol compatibility guarantees remain open. |
| 7 · Locks and Unreal | Device and generation fencing, atomic bulk locks, server policy checks, sequence ring and SSE snapshot fallback. The [Unreal Tools module](plugins/unreal-vcs/README.md) is provided as source. | Unreal was unavailable. Native source-control provider integration, live asset editing, client SSE badge cache and full reconnect tests remain unverified or incomplete. |
| 8 · Stacked review | Per-change versions, persistent line anchors, text patches and binary size deltas, rebased interdiffs, review events, conservative approval carry-forward, ordered landing, offline HTML and a read-only sandboxed review queue. | Approval carry-forward requires identical per-path before/after pairs. Mutations use the CLI. Improve relocation of edited lines, binary previews and persisted reviewer ACLs. |
| 9 · Operations | Serialized backup boundary and immutable pack pins, fresh-incarnation restore, rollback latch, owner rebind, online pin checks, eviction, scrub, offboarding and mark-time plus pre-retirement liveness checks. | Full copies, local backup storage and manual maintenance only. No cross-host replication. Graft recovery reconnects existing local state and cannot reconstruct unavailable promises. Validate actual VM/ZFS rollback and Windows disk budgets. |

## Reproduce the checks

Run `tools/check.sh` from a checkout with Rust, Python 3 and the native build tools installed. It checks formatting, denies Clippy warnings, runs the release suite with 10,000 cases for each randomized Xorb test, builds binaries and executes the local, hub and Git bridge tests plus the editor gate when GODOT is set. For debug assertions run `cargo test --workspace --locked`. See [README](README.md) for fixture setup. The Linux and Windows CI jobs have been configured but have not run here.

| Measurement on macOS arm64 | Result |
| --- | --- |
| Rust suite | 33 passed in release and debug, including the child process used by the crash matrix |
| Native watcher, 100,000 small files, 15 separate warm status invocations | Median 24.94 ms, max 47.81 ms. Follow-up edit and deletion were detected. |
| Source TIFF, 8192 × 8192 RGBA | 268,435,610 bytes. Two source tiles independently produced 15,358,930 and 15,144,202 new pack bytes for a 512 × 512 edit. |
| Ten additional workspaces with a 256 MiB source | 1.94 and 2.34 seconds across two runs. Mutating one preserved all sibling and primary SHA-256 digests. No assertion about physical disk savings. |
| [Signed loopback transfer](transfer-results.csv) | 100 GiB uploaded and 100 GiB downloaded and verified in 908.38 seconds, including generation and disk work. 107,383,689,600 bytes per direction including framing. The temporary hub was removed. |
| Full Beacon Drift workflow | 1,061,364,403 packed upload bytes including the integration PSD. SHA-256 matched the fresh clone. Sparse clone, 69-pack eviction and rehydration, backup and restore passed. |
| Sparse review | A new 26,775-byte prefix of a valid PSD uploaded zero new pack bytes. A second client reconstructed that prefix from a byte range. |
| Godot 4.4.1 headless | Project imported. The smoke script checked 12 starting lights, collection, timer expiry and clean shutdown. No GPU or manual play test. |

The long transfer ran on the build from earlier in this implementation pass. After adding range reads and tightening upload session bookkeeping, I reran the same transport check at 1 GiB per direction and the two-user integration suite. Both passed.

These are local measurements on synthetic assets. A re-encoded compressed asset can change most of its chunks. Pack growth counts the bytes stored in new Xorbs and excludes working files, metadata, raw caches and network overhead.

## What the gates catch

- [Storage regression tests](crates/vcs-format/tests/storage.rs) and [independent format fixtures](tools/format_vectors.py) cover binary layouts, canonical CBOR, malformed offsets, Zstd bombs, range reassembly and corruption. The [chunk reference](tools/reference.py) checks every cut and the ordered digest of chunk hashes through 200 MiB. Regenerating fixtures requires Python blake3 and cbor2. Review changes before accepting them.
- [Store tests](crates/vcs-store/src/lib.rs) exit child processes after Xorb publication, metadata publication, a partial journal write, journal sync, witness sync, an injected LMDB map-full error and control apply. Restart checks the exact expected state and reads its chunk content. These tests do not simulate controller write caches or physical power loss.
- [Simulation tests](crates/vcs-sim/src/lib.rs) cover reference deletion, manifest history independence, binary conflicts, unsafe paths, reindexing and a chunk becoming live during compaction. [Server tests](crates/vcs-server/src/main.rs) cover retry replay, same-batch competing locks and land requests, stale publication, rollback receipts and policy escalation.
- [Local CLI checks](tools/local_test.py) and [hub checks](tools/e2e.py) exercise real processes and temporary directories. The hub test launches a loopback TLS server and verifies CLI and browser review escaping. It also checks that revocation blocks landing and a missing backup blocks eviction.
- [Transfer runner](tools/transfer.py) creates a fresh temporary hub. After `cargo build --release --bins --examples`, run `python3 tools/transfer.py 1` for a short test. The 100 GiB variant requires over 145 GiB free and writes substantial data. It exercises 1,600 unique 64 MiB packs in 100 batches with 1 MiB chunks. Each batch negotiates, uploads, reconstructs, verifies every returned hash and cancels the temporary session. The game workflow separately tests FastCDC, review and publication. This is a loopback transport test, not a checkout of a single 100 GiB repository.

## Operating limits

Use disposable or independently backed-up data. Streaming file paths still hold manifests and pack buffers in memory. Saved commit trees share immutable disk pages. Iteration and edits can still expand full trees in memory. See the [large studio run](STUDIO.md). Metadata and expired review versions can accumulate. Workloads approaching the fixed LMDB map size need capacity management. Local checkout preflights all changed files but does not promise an atomic filesystem swap across the whole tree. Users within this studio share a read domain. Keep hub signing keys, TLS keys, user secrets and backups outside the checkout.

## Godot changelist pass

On macOS with Godot 4.4.1, the release check passed 33 Rust tests, lint, formatting and the local and two-identity Python gates. The latter verified stale approval rejection, a stale selection token, exclusion of a private file and preservation of later edits through landing. The headless editor test exercised hunk controls, the tree transfer signal, shelf round trips, material assignment and synchronized 3D transform samples. It does not test physical mouse input or rendered pixels. The separate DockDemo game passed its gameplay smoke test.

The temporary terrain test staged, shelved, garbage-collected, restored and captured a modified 268,435,610-byte TIFF. SHA-256 matched after restoration. The base occupied 260,522,240 pack bytes, with 15,144,202 more after painting. Ten linked workspaces passed isolation checks. These results cover one macOS machine.

## Studio workflow pass

The macOS release gate passed 36 Rust tests, formatting and Clippy with warnings denied. The local, signed hub, Git bridge and Godot 4.4.1 editor tests passed. The hub exercised a dedicated CI identity, failed and stale checks, unauthorized reporting, label immutability and restoration from a fetched build. The bridge round-tripped two commits with a local LFS payload and Unix executable. The headless editor checked stack display, 2D and 3D transform samples, image and WAV controls. Pixel fidelity, actual audio output and pointer gestures still need interactive testing.

- The metadata regression changed one of 3,000 files. Only one leaf, its root and the control snapshot were added. The recovery test simulated mixed old/new/deleted files and a post-interruption edit. It covered rollback and already-committed cleanup. It did not simulate physical power loss.
- A 10,000-file watcher run reported 29.1 ms median warm status over 15 samples and detected edits and deletion.
- The streaming TIFF run verified 268,435,610 bytes after restore and added 15,144,256 pack bytes to a 260,523,158-byte base. Ten linked workspaces passed isolation checks.
- A separate run of the hub workflow with generated/BeaconDrift and four 256 MiB masters verified full clone hashes, sparse hydration, GC, a saved build fetch, backup and restored hub integrity. This run preceded the final CI-policy assertions. Those ran on the smaller test project.
- StudioDemo passed gameplay smoke and local fsck. Its test explicitly stops ambient audio before shutdown.

## Godot and large studio pass

The Mac release gate passed 38 Rust tests, formatting, Clippy, CLI and signed client integration tests, Git migration and the Godot 4.4.1 editor regression. The store crash matrix now interrupts checkpoint rotation on both sides of journal replacement. A synthetic oversized manifest verified that the checkout fails before creating an intent or working file. The editor and standalone AgentDemo gameplay smoke passed. See the [studio report](STUDIO.md) for the larger workloads and limits.
