# Stacksave architecture for small game studios

> **Status:** v5 Final Baseline — Completed 3 Studio review rounds with Claude Fable 5.2 (Approved w/ 3 binding conditions) and GPT-6.3 Astra (3 aligned P0 tighteners); all final conditions and caveats are integrated below. Ready for implementation via [technical-implementation-plan.md](technical-implementation-plan.md).

---

## 1. Goals, Non-Goals & Architectural Model

### Target Use Case
Small-to-midsize game studios (2–30 programmers, artists, and designers on Unreal Engine, Unity, or Godot) managing mixed source code and multi-hundred-GB/TB binary assets, who require:
1. **Zero-ops full self-hosting:** One statically linked Rust server binary (`vcs-server`) running on an office Mac Mini, Linux server, local-disk NAS, or VPS—backed by local NVMe/RAID or optional S3-compatible object storage (AWS S3, Cloudflare R2, or other verified conditional-PUT stores).
2. **True offline-first client (`vcs`):** Full local `jj`-style commit DAG (`@` commits, stable `change_id`s, branching, stacked diffs, tree-level algebraic conflicts, `op log` undo) with explicit offline preparation (`vcs offline prepare`) and zero server round-trips while disconnected.
3. **Native binary asset locking:** Linearizable exclusive file locking built directly into `vcs-server` (preventing stale-base edits and lost work online; safely preserving offline edits as drafts with clear policy-conflict reconciliation on reconnect).
4. **Fast binary transfers & minimal local footprint:** Sub-file FastCDC + BLAKE3 deduplication, self-framed Generational Xorbs, zero-copy CoW reflink worktrees, optional server-brokered read-only LAN chunk caching, and safe client cache eviction backed by non-expiring server retention pins.
5. **First-class stacked diffs & built-in review:** Zero-branch `change_id`-native reviews, tamper-proof server-stamped review logs, rebase-aware interdiffs, fast-forward atomic landing (plus an auto-approve direct-submit path for artists), and a sandboxed built-in web UI.

### Explicit Non-Goals
* **Pure peer-to-peer multi-master write sync:** All authoritative bookmark moves, locks, and review landings serialize through `vcs-server` (`vcs bundle` handles rare sneakernet transfers).
* **Automatic multi-server Hybrid failover in v1:** Hybrid object-store takeover requires explicitly disabling the old server instance before promoting a restored server (single-writer operational model).
* **Path-level read ACLs inside a single repository:** Each repository is one uniform read-authorization domain (with per-branch write rules and lock ownership). Confidential sub-projects use separate repositories on the same `vcs-server`.
* **Directory locks & merge commits in v1 stacks:** File-level locks only (with atomic bulk OFPA acquisition); v1 submitted stacks are linear single-parent chains.
* **Repository-declared executable filter plugins:** Disallowed (prevents clone-time arbitrary code execution).

### Measurable Objectives & Honest Storage Accounting
* **Chunk-index budget (honest LMDB accounting):** At 64 KiB avg chunk size, 1 TiB of unique data ≈ 16.8M chunks. Accounting for 32B key, ~90–120B multi-location value, ~70% B-tree page fill, and compaction headroom, `index.lmdb` uses **~180–220 B/chunk (~3.0–3.7 GiB per TiB)**—fitting comfortably on NVMe for 1–50 TiB studio repos.
* **Base local disk vs. incremental worktree cost (100 GiB incompressible binary repo):**
  * **Tier 1A (Phase 2 — Packed CAS + Canonical Reflink Cache):** ~200 GiB base (~2×) + `< 1%` per extra identical worktree (for files `>= 64 KiB`; small-file bypass configurable to `0 B`).
  * **Server-Pinned Evicted Cache / Phase 4 Tier 1B Raw-Extent Backing:** ~105–120 GiB base (~1.1×) assuming historical chunks outside the active working set / `vcs offline prepare` window are evicted.
  * **Stock Windows NTFS (no reflinks):** Falls back to Tier 3 sparse copies; **LRU cache eviction + sparse checkout** is the primary local footprint control on NTFS (explicitly tested in §7.2).
  * **Tier 2 Opt-In VFS (Phase 4 — Linux FUSE / NTFS Windows ProjFS):** Initial worktree creation allocates metadata only; post-build footprint reflects hydrated working set + dirty overlays.
* **Latency targets (measured Phase 3 gates):** Warm snapshot (`status`/`@`) `< 50 ms` on 100k-file repo; lock acquire p99 measured against group-commit `fsync` (~2× disk sync latency: target `< 10–15 ms` on Linux NVMe `fdatasync`, measured empirically on macOS NVMe `F_FULLFSYNC`).

---

## 2. Core Storage Engine, Irrevocable Control Journal & Split LMDB Architecture

### 2.1 Canonical Hashing, Serialization & Frozen Chunker (`format_version = 1`)
* **Hash Function:** **BLAKE3** (256-bit) with strict `derive_key` domain separation:
  * `vcs.v1.chunk` (raw uncompressed bytes), `vcs.v1.manifest` (includes `level: u8`), `vcs.v1.tree`, `vcs.v1.commit`, `vcs.v1.view`, `vcs.v1.op`, `vcs.v1.dict`, `vcs.v1.review`, `vcs.v1.rawdesc`, `vcs.v1.journal`, and `vcs.v1.xorb` (hashes `[0 .. file_len - 36)`, excluding only trailing `xorb_id [32B] + trailer_magic [4B]`).
* **Canonical Serialization:** **Deterministic CBOR (RFC 8949 §4.2 Core Deterministic Encoding)**—shortest-representation integers (§4.2.1), fixed integer map keys, sorted keys, derived hashes excluded from hashed payloads.
* **Frozen Chunker (`chunker_version = 1`):** FastCDC (normalized level 2), normative 256-entry 64-bit Gear table, `min = 16 KiB`, `avg = 64 KiB`, `max = 1 MiB`, `inline = 512 B`. Exact deterministic parallel chunking scans 16 MiB windows speculatively and adopts cut-points in `W_{i+1}` **only on exact byte-offset coincidence** with sequential seam scanning (continuing past 1 MiB on forced `max_chunk` runs), verified by cross-implementation golden vectors.

### 2.2 Adaptive Compression & Independent Chunks (v1)
* **4 KiB Trial Zstd Probe (level 1):** If compressed `< 90%` of raw size → store `ZSTD` / `ZSTD_DICT` (level 3 ingest, higher in Old-Gen compaction); else store `RAW`.
* **Independently Framed Chunks (`raw_len <= 1 MiB`):** No multi-chunk solid frames in v1. Small text chunks leverage optional content-addressed Zstd dictionaries (`vcs.v1.dict`, max 1 MiB, liveness tracked from live Xorb headers). Core v1 stores compressed containers raw; Phase 4 opt-in sandboxed WASM preflate codecs require local trust approval and mandatory ingest-time round-trip verification.

### 2.3 Nonce-Qualified Self-Framed Xorbs & Metadata Packs
```text
┌─────────────────────────────────────────────────────────────────────┐
│ Physical File: xorbs/<xorb_id>.<nonce128>.xorb (immutable)          │
├─────────────────────────────────────────────────────────────────────┤
│ [Header]: magic "VXRB"(4B) | fmt_ver(u16) | gen_tier(u8) |          │
│           flags(u8) | dict_count(u16) | dict_hashes(N × 32B)        │
├─────────────────────────────────────────────────────────────────────┤
│ [Chunk Frames 0..M-1]:                                              │
│   chunk_hash(32B) | codec(u8) | dict_idx(u16) | flags(u8) |         │
│   raw_len(u32 <= 1 MiB) | comp_len(u32) | payload(comp_len B)       │
├─────────────────────────────────────────────────────────────────────┤
│ [Sorted Footer Index (ascending by chunk_hash)]:                    │
│   chunk_hash(32B) | frame_offset(u32) | comp_len(u32) |             │
│   raw_len(u32) | codec(u8) | dict_idx(u16) | reserved(u8)           │
├─────────────────────────────────────────────────────────────────────┤
│ [Trailer (44B; xorb_id hashes [0 .. file_len - 36))]:               │
│   footer_offset(u32) | footer_len(u32) | xorb_id(32B) | "BRXV"(4B)  │
└─────────────────────────────────────────────────────────────────────┘
```
* **Nonce-Qualified Physical Keys (`<xorb_id>.<nonce128>.xorb`):** Every newly written physical Xorb (and Metadata Pack `meta/<pack_id>.<nonce128>.mpack`) receives a fresh CSPRNG 128-bit nonce suffix—eliminating physical-filename reincarnation races across crashes, compactions, **and** restores without relying on a monotonic counter!
* **Metadata Packs:** Append-only, **CRC32C-framed** deterministic CBOR records storing commits, trees, Prolly manifests, views, and operations (sealed at 64 MiB, on backup boundary, or every 60s / 4 MiB in Hybrid shipping mode).

### 2.4 Irrevocable Control Journal + Split `control.lmdb` / `index.lmdb` Architecture
To eliminate lock-acquire queueing behind bulk chunk-index writes AND make every durability boundary unambiguous, `vcs-server` uses **one append-only, CRC32C-framed, BLAKE3-hash-chained Control Journal (`control/seg-<seq>.cjournal`) + periodic Control Checkpoints (`control/ckpt-<seq>.cbor`)** as authoritative truth, materialized into **two cleanly separated LMDB environments**:

| Store / Env | Server Tables | Client Tables | Authority & Recovery |
| :--- | :--- | :--- | :--- |
| **Control Journal + Checkpoints** | Monotonic `journal_seq`, `prev_chain_hash`, absolute post-state CBOR, `idempotency_key → result` | Local `op_journal.log` (`op_heads`, `retention_receipts`, `shallow_op_frontier`, `tombstones`) | **Authoritative irrevocable commit point.** Every mutation `fsync`s (`F_FULLFSYNC` on macOS) here BEFORE acknowledging the client. |
| **`control.lmdb` (Small, `< 500 MiB`, `MDB_NOSYNC`)** | `server_meta` (`server_incarnation`, `applied_journal_seq`, `journal_chain_hash`, `lock_seq`, `gc_epoch`, `schema_version`), `seq_chain_index` (`seq → chain_hash`), `bookmarks`, `review_refs`, `review_events`, `locks`, `lock_events`, `client_pins`, `upload_sessions`, `idempotency_results`, `tombstones`, `users_acl` | `op_heads`, `retention_receipts`, `shallow_op_frontier`, `tombstones`, `applied_journal_seq` | **Materialized view of Control Journal.** Runs with a **`control.clean` clean-shutdown marker**: on clean restart, resumes immediately; after **any unclean stop (crash/power loss)**, discards `control.lmdb` and deterministically rebuilds it from the last verified force-synced Control Checkpoint + Control Journal (retaining journal segments through at least 2 checkpoints). |
| **`index.lmdb` (Large, ~3–3.7 GiB/TiB)** | `chunk_locations`, `meta_index`, `xorb_meta` | `chunk_locations` (`Xorb \| RawBacking \| ServerBacked`), `meta_index`, `xorb_meta` | **Strictly derived cache.** Rebuilt cleanly via `fsck --rebuild-index` from finalized Xorb footers, `.rawmeta` descriptors, Metadata Packs, and authoritative `tombstones` + `retention_receipts` (never resurrecting tombstoned files and never touching `control.lmdb`). |
| **Transient (In-Memory / Active-Run)** | `reader_caps`, `backup_gens` (in-memory active-run pin; interrupted backups abort & restart cleanly) | `watcher_temp_cache` | Cleared on restart; in Hybrid mode, startup enforces a conservative `max_presigned_url_ttl` (15m) deletion drain before GC reaps any object! |

#### Unambiguous Serialized Commit Protocol (`validate-on-overlay → append → group-fsync → witness → apply → ack`)
1. **Physical durability first:** Any new Xorb or Metadata Pack record MUST be `fsync`ed (including destination parent directory `fsync` after `rename()` per Linux `fsync(2)`) BEFORE a Control Journal entry may reference it.
2. **In-Batch Tentative Overlay Validation:** Under one lightweight in-memory commit mutex (no network I/O, hashing, Zstd, or tree walks held inside!), each queued mutation validates its preconditions against **applied `control.lmdb` state PLUS an in-memory tentative overlay of appended-but-unsynced records in the current batch** (preventing two same-batch exclusive lock acquires, two lands on the same `expected_main`, or a retry racing its original from both succeeding!). Checks `idempotency_key` (returning cached result on retry, rejecting mismatched payload), assigns `journal_seq + 1`, updates the tentative overlay, and appends the absolute post-state record to the Control Journal.
3. **Irrevocable Commit Point (`group-fsync` + Committed-Prefix Witness):** Batch waiting mutations into one group `fsync` (`F_FULLFSYNC` on macOS). Treat any `fsync` failure as **fatal: abort and recover, never retry**. Immediately update a tiny dual-slot atomic **committed-prefix witness** (`control/commit.witness.{a,b}`, `fsync`ed before acknowledging clients—preventing silent removal/truncation of acknowledged tail frames!). Withhold client acks, reader visibility, and SSE emission until both `fsync` and `control.lmdb` apply succeed.
4. **Apply to `control.lmdb`:** Apply the committed batch + updated `applied_journal_seq` in one `control.lmdb` transaction. If `mdb_txn_commit` fails (`MDB_MAP_FULL`, ENOSPC, EIO), **block all conflicting mutations, grow the map and retry applying that exact committed batch, or fail closed**—NEVER reporting failure or authorizing another mutation against stale state!
5. **Unclean-Stop Rebuild & Fail-Closed Journal Rules:**
   * **Power-loss safety for `MDB_NOSYNC`:** Because ext4/XFS/APFS do not guarantee write ordering under `MDB_NOSYNC` and LMDB lacks page checksums, `control.lmdb` writes a `control.clean` marker only after `mdb_env_sync(force=true)` on graceful shutdown. On **any unclean stop**, `vcs-server` discards `control.lmdb` and deterministically rebuilds it (`fsck --rebuild-control`) from the latest force-synced, checksum-verified Control Checkpoint + Control Journal (retaining journal segments back through at least 2 checkpoints).
   * **Journal recovery:** On startup, commit every valid hash-chained frame in the journal; **if the journal ends below `commit.witness`, `applied_journal_seq` (on clean stop), or Hybrid `remote_durable_seq`, fail closed** (never silently truncating potentially acknowledged state!). `vcs-server recover --recheckpoint` is permitted **only** when `control.clean` is present and `control.lmdb` is verified intact.

#### Mandatory LMDB Operational Contract
* **Local Filesystem Only:** Refuse to open LMDB on NFS/SMB mounts; enforce single `vcs-server` process per repo via `flock`/PID lockfile; clients run `mdb_reader_check()` on open.
* **Short Batched Read Txns Only:** GC Mark copies the root set in `< 1 ms` and walks objects in short batched read transactions—never holding a multi-hour reader.
* **Compact Keys:** Path/ref DBIs key on 32-byte `BLAKE3(canonical_key)` (beating LMDB's 511-byte limit).
* **Map Growth & Disk Reserve:** Coordinated drain + `mdb_env_set_mapsize` growth (platform-tested sparse allocation on Linux/macOS, explicit bounded growth on Windows); below disk reserve, refuse new uploads while keeping reads, locks, and unlink-only emergency GC working.

#### Crash-Recovery Transition Matrix
| Transition | Authoritative Step | Recovery After Crash |
| :--- | :--- | :--- |
| **1. Write Xorb / RawBacking** | Write `tmp/` → `fsync` → atomic `rename()` to `xorbs/<id>.<nonce>.xorb` → `fsync` parent dir | Unfinished `tmp/` files and `.raw` without `.rawmeta` deleted on startup. |
| **2. Rename before `index.lmdb`** | Insert physical locations into `index.lmdb` | Startup reconciler indexes finalized non-tombstoned files missing from `index.lmdb`. |
| **3. Append Metadata Pack** | Write CRC32C-framed CBOR → `fsync` | Torn tail with invalid CRC32C truncated cleanly on startup. |
| **4. Authoritative Control Commit** | Validate on tentative overlay → group-`fsync` Control Journal → update `commit.witness` → apply `control.lmdb` → ack | Unclean stop discards `control.lmdb` and rebuilds from last verified Checkpoint + all valid hash-chained journal frames; fails closed if journal ends before `commit.witness` or `remote_durable_seq`. |
| **5. Compaction / Promotion** | Write new `<id>.<nonce>.xorb` → install in `index.lmdb` → journal + `control.lmdb` atomic `TOMBSTONED(epoch)` → epoch drain → unlink old file → journal `REAPED` | Pre-tombstone crash: duplicate locations safe, retried next pass. Post-tombstone crash: resume drain idempotently (persisted tombstone prevents re-indexing as live). |
| **6. Working-Tree Checkout** | Write `checkout_in_progress(target_op, target_commit)` in workspace `state.db` → materialize → update `last_applied_op_id`/`last_applied_commit_id` → clear intent | Uncleared intent forces conservative stat/hash reconciliation preserving user edits without clobbering. |

---

## 3. Offline-First `jj` Data Model, Stacked Diffs & Tamper-Proof Reviews

### 3.1 File Representation & Deterministic Prolly Trees
Exhaustive tree variants (`mode` tracks POSIX executable bit `0644`/`0755` only—never read-only lock attributes, never duplicated in manifests):
1. `InlineFile { bytes, mode }` — iff `raw_len <= 512 B` (includes 0-byte file).
2. `SingleChunkFile { chunk_hash, raw_len, mode }` — iff `raw_len > 512 B` AND `chunk_count == 1`.
3. `ChunkedFile { manifest_hash, total_raw_size, mode }` — iff `chunk_count >= 2`.
*(Plus `Symlink { target_bytes }` and `Subtree { tree_hash }`.)*

Prolly nodes encode `level: u8` in their hashed CBOR payload (`0` leaf `(chunk_hash, raw_len)`, `>= 1` internal `(child_hash, subtree_byte_len)`), split after entry `i` when `(count >= 32 && (u32_le(hash[0..4]) & 0xFF) == 0)` OR `count == 1024`, preserve trailing partial nodes (prefix independence), and collapse to a single root.

### 3.2 Hybrid Tree/Text Merging, Algebraic Binary Conflicts & Shallow Op Frontier
* **Tree-Level Algebraic Conflicts + Text-File 3-Way Merge:** Commits point to `MergedTree::Resolved(tree_hash)` or `MergedTree::Conflict { adds, removes }` (`+X -X = ∅`). Text files `<= 4 MiB` run line-based 3-way merge; binaries remain unhydrated tree-level algebraic conflicts.
* **Protected Bookmark Invariant:** Protected bookmarks (`main`, `release/*`) **ALWAYS reject commits with a `Conflict` root**.
* **Out-of-Band `predecessors` & Shallow Op Frontier:** `predecessors` live in `Operation` metadata (not hashed into `commit_id`). Concurrent local ops merge via ancestor-aware 3-way View merge; `shallow_op_frontier` prunes ops **only when beyond BOTH `min_ops = 50` AND `min_age = 14d`**, preserving every workspace's `last_applied_op_id`, `last_applied_commit_id`, and **complete ancestry paths** connecting live divergent op heads to their merge bases.

### 3.3 First-Class Stacked Diffs, Tamper-Proof Reviews & Fast-Forward Landing
1. **Linear v1 Stacks & Optimistic Submission (`vcs submit`):**
   * Validated **linear, single-parent chains** `C1 → C2 → ... → Ck` rooted at an immutable base.
   * Each `change_id` has an immutable owner; `vcs-server` assigns immutable monotonic version numbers (`refs/changes/<change_id>/v1`, `v2`, ...).
   * `vcs submit` carries full stack topology, `expected_head` CAS per change (mismatches surface as divergent changes), and an idempotency key inside one Upload Session—explicitly transitioning split/squashed/dropped changes to `Folded` or `Abandoned` (never inactivity-based auto-abandon!). Conflicted commits are uploadable for WIP backup, but **blocked from approval and landing**.
2. **Tamper-Proof Server-Stamped Review Event Log:**
   * Append-only, server-stamped `review_events` (`VersionSubmitted`, `CommentAdded`, `ApprovalSet`, `ApprovalRevoked`, `ApprovalCarriedForward`, `ChangeFolded`, `ChangeAbandoned`, `ChangeLanded`) backed by the Control Journal. Reviewer identity comes strictly from the authenticated session; comments persist small diff context snippets.
   * **Retention Separation:** Review event logs and audit metadata for landed changes are retained **indefinitely as weak historical references**; only superseded binary version roots (`v1..v(N-1)`) expire after the configurable 30-day audit window (pinned while active readers inspect them).
3. **Rebase-Aware Interdiffs & Server-Computed Carry-Forward:**
   * Each change `C_i` diffs strictly against its immediate parent `C_{i-1}`.
   * For `v(k-1)` vs. `v(k)`, compute an in-memory 3-way rebase of `v(k-1)` onto `v(k)`'s new base (text line-merge `<= 4 MiB`, unhydrated tree-level for binaries). If rebasing itself conflicts on a path, emit an explicit **`ConflictedInterdiff`** showing original base, new base, and direct `v(k-1)` vs. `v(k)` badged **"Base also changed"**.
   * **Server-Computed Approval Carry-Forward:** Never trust a client-supplied `rebase_only` flag. On resubmission, `vcs-server` computes the rebased interdiff itself; **only if the interdiff is empty, conflict-free, `policy_gen` is unchanged, and the prior approval is currently unrevoked** does the server record a new `ApprovalCarriedForward` event carrying provenance to the prior approval (serialized under the commit mutex so concurrent revocation cancels carry-forward, and revoking an approval transitively invalidates all approvals carried forward from it!).
4. **Fast-Forward-Only v1 Landing (`vcs land`) & Artist Auto-Approve Path:**
   * Atomically fast-forwards an approved, conflict-free linear prefix `C1..Cm` rooted at current `main` inside one journaled transaction—verifying: (a) `expected_main`, (b) **every change's submitted version IS its CURRENT review head** (rejecting obsolete `v2` once `v3` exists!), (c) active lifecycle state (not abandoned/folded), (d) active unrevoked approvals matching `(change_id, version, commit_id, base_commit_id, policy_gen)`, (e) ancestry, ACLs, locks, and (f) durable idempotency key.
   * If `main` advanced, `vcs land --restack` restacks locally and resubmits cleanly. Asset paths matching an auto-approve policy support direct artist submission (`vcs submit --land`) through the exact same atomic fast-forward + lock-check transaction.
5. **Sandboxed Built-In Web Review UI:**
   * Login via OIDC or CLI-minted one-time link (`vcs web-login`), CSRF-protected mutations, untrusted repo files/previews served from a **sandboxed origin / strict CSP `sandbox` + `nosniff`**, and media preview decoders isolated in an out-of-process sandboxed worker (repo-scoped preview cache keyed by all file variants).

---

## 4. Zero-Copy Worktrees, Offline Preparation & Trustworthy Snapshotting

### 4.1 Multi-Workspace Coordination & Explicit Offline Preparation
* Each workspace tracks `last_applied_op_id`, `last_applied_commit_id`, and its sparse path filter in `.vcs/workspaces/<ws_id>/state.db`. Stale workspaces reconcile cleanly via `vcs workspace update-stale`.
* **Explicit Offline Guarantees & `vcs offline prepare`:**
  * Metadata ops (`log`, `status`, `new`, `describe`, stack ops on hydrated files) always work offline.
  * **`vcs offline prepare [--workspace W] [--stack S] [--undo-depth N]`** (and **`vcs offline status`**) hydrates and pins the complete dependency closure locally against LRU eviction, verifying reconstructability before reporting ready.
  * **Preflight Guard:** Destructive workspace transitions (`checkout`, `undo`, text-merging `rebase`) preflight chunk availability first and **preserve the existing checkout untouched** if offline chunks are missing.

### 4.2 Materialization Tiers & Platform Contracts
1. **Tier 1A — Kernel CoW Reflinks (Phase 2 Default on APFS, Btrfs/XFS, Windows ReFS Dev Drive):** Shared read-only canonical cache (`>= 64 KiB`, tunable to `0 B`); APFS resets `mtime` after `clonefile()`; Linux uses `FICLONE`; Windows ReFS uses `< 4 GiB` cluster-aligned `FSCTL_DUPLICATE_EXTENTS_TO_FILE` segments with before/after source identity checks.
2. **Tier 1B — First-Class Raw-Extent CAS (Phase 4 Opt-In):** Immutable `raw/<raw_id>.<nonce>.raw` + `fsync`ed `.rawmeta` descriptor participating in `fsck --rebuild-index` and two-phase GC.
3. **Tier 2 — Opt-In VFS (Phase 4: Linux FUSE & NTFS Windows ProjFS Only):** macOS FileProvider explicitly excluded.
4. **Tier 3 — Plain Sparse Copy Fallback:** Writable hardlinks prohibited; stock Windows NTFS relies on Tier 3 + sparse checkout + LRU eviction. Phase 2 `vcs review <change_id>` creates an ephemeral sparse reflink checkout of touched files (expandable via `vcs sparse add`).

### 4.3 Trustworthy Watcher, Snapshot Barrier & Guarded Binary Conflicts
* OS watcher (`FSEvents` / `inotify` / `USN Journal`) acts strictly as an accelerator backed by a watched-root sentinel (`.vcs-sync-sentinel`), continuity-gap reconciliation scans, generation-gated background chunking, before/after stat stability checks (explicit error on active concurrent saves at publish barriers), Git's racy-clean rule, `--verify-content` strict mode for Linux `mmap`, `O_NOFOLLOW`/atomic-rename destructive-checkout guards, `snapshot.max-new-file-size` (`64 MiB`) + `.vcsignore`, guarded binary conflicts materialized lazily in untracked `.vcs/conflicts/`, and strict cross-platform path validation.

---

## 5. Self-Hosted `vcs-server`, Native Locking, Consistent Backups & Eviction

### 5.1 Single-Binary Deployment, Storage Modes & Studio Admin
* **Transport & TLS:** HTTP/2 over TLS 1.3 baseline (optional HTTP/3, HTTP/1.1 fallback; no HTTP/2 push). NAT-friendly studio TLS defaults to an auto-generated studio CA with **pinned CA fingerprint in the clone URL** (plus optional ACME for public VPS hosts).
* **Two Server Storage Modes:**
  1. **Local Disk Mode (Phase 3 Primary Default):** Control Journal, Checkpoints, `control.lmdb`, `index.lmdb`, Metadata Packs, and Xorbs live on local NVMe/RAID.
  2. **Hybrid Object-Store Mode (Phase 4 — Hard-Gated on Conditional `PutObject` & `If-Match`):** Control Journal and LMDB live on local NVMe, while Xorbs + continuously shipped journal segments (written to **deterministic segment keys with `If-None-Match: *`** so a second writer is caught immediately at ship time!) + sealed Metadata Packs (sealed every 60s or 4 MiB) live in S3/R2 (provider capability matrix **hard-gates on verified `If-None-Match: *` and `If-Match` conditional PUTs**—supported by AWS S3 and Cloudflare R2).
     * **Server-Streamed Verified Uploads + Presigned GET Downloads:** Presigned staged uploads are cut from v1; all uploads stream through `vcs-server`, which verifies BLAKE3 + Zstd in memory and writes directly to `xorbs/<xorb_id>.<nonce128>.xorb` with `If-None-Match: *`. Downloads use short-lived presigned GET URLs (`url_ttl <= cap_ttl`, max 15m).
     * **Explicit Manual Failover & Time-Bounded Lease + Trash Backstop:** Automatic Hybrid failover is explicitly out of scope for v1 (operators must disable the old server before takeover). A conditional-CAS `lease.json` (renewed via **`If-Match`** on ETag/epoch) acts as a time-bounded operational guard backed by a delayed trash retention window (`>= backup retention`), and a starting Hybrid server **refuses writes if its local `journal_seq` or `chain_hash` at `remote_durable_seq` diverges from the bucket's shipped state**!
* **Built-In Studio Ops:** `vcs-server init` (admin bootstrap, private-by-default repos, CA setup), `vcs-server doctor`, `vcs-server offboard <user>`, `vcs-server scrub` (bitrot scrub + client repair-by-hash), LMDB schema migrations w/ pre-migration checkpoint rollback, and wire `min_client_version`.

### 5.2 Single-Boundary Hot Backup, Rollback Detection & Restore
* **Serialized Backup Boundary (`vcs-server backup --to <dir|s3://...>`):**
  1. Under the serialized commit mutex, seal the active Metadata Pack (recording exact committed byte lengths of all packs), capture one consistent boundary `(journal_seq, checkpoint_id, strong_root_inventory)`, and register an in-memory `backup_gen` exclusion pin in GC.
  2. Write/copy the Control Checkpoint + Control Journal strictly through `journal_seq`, plus the exact sealed pack/Xorb/dict inventory (and optional encrypted studio CA key bundle so restored servers preserve client pinned CA fingerprints).
  3. Verify checksums, publish signed `backup-manifest-<id>.cbor` last, and release `backup_gen`. (Interrupted backups abort cleanly and restart from a fresh snapshot.) Prune destination only by the union of retained manifests.
  * **Hybrid Recoverable Watermark:** Shipped journal records are marked recoverable only once their referenced Xorbs and sealed Metadata Pack segments are durably in the bucket (`remote_durable_seq`).
  * **Documented RPO / RTO:** Local Disk RPO = backup interval (hourly/nightly); Hybrid RPO = pack-seal interval (~60s). Restore RTO = copy + journal replay + optional `index.lmdb` rebuild from Xorb footers (minutes for local NVMe; proportional to parallel ranged footer GETs over S3, avoided entirely if `index.lmdb` snapshot or fast footer cache is backed up).
  * **Restore (`vcs-server restore`) & Detecting Silent NAS/ZFS/VM Rollbacks:**
    * Restore replays strictly through `backup_manifest.journal_seq`, verifies 100% strong-root closure before opening traffic, **quarantines any unknown physical generations** in Hybrid buckets, generates a **fresh random `server_incarnation` UUID**, **freezes GC sweeps** until known devices reconcile (or admin overrides), and **rebinds restored active locks to the same owners** (requiring a fresh `rebind` RPC from each owner before new writes, so nobody steals an asset mid-edit!).
    * **Silent Snapshot-Rollback Detection (Even After Divergent Advance):** Every client persists the server's last-seen server-signed **`(server_incarnation, journal_seq, journal_chain_hash)`**. On connect, the server checks its `seq_chain_index` (`seq → chain_hash`) at the client's previously observed `seq` (catching rollbacks **even if the restored server already advanced past `seq` on a divergent timeline!**); if a client presents a valid server-signed tuple ahead of or divergent from the server's state, the server **latches to write-refusal** until the admin runs **`vcs-server reincarnate`**.

### 5.3 Built-In Linearizable Binary Locking & Tamper-Proof Lock Policies
* **Lock Schema & Scope:** File-level locks keyed by `BLAKE3(canonical_path)` (case-folded + NFC). Supports atomic bulk OFPA acquisition (emitting **one** atomic `lock_seq` event) and locking not-yet-created paths. `locks` DBI persists monotonic **`path_gen`** across unlock/force-unlock/reacquire, bound to `(repo_id, server_incarnation, canonical_path, owner, device_id, scope [global | bookmark], path_gen)`.
  * **Scope Exclusion & Stale-Base Check:** Global grants exclude overlapping bookmark grants and vice versa. Global stale-base checks compare against an explicitly configured **primary target bookmark** (default `main`), refusing acquisition (unless `--force`) if stale.
* **Tamper-Proof Policy Evaluation (Restrictive Direction per Policy Type):**
  * **`lockable` requirements use UNION** across the protected base policy and every newly introduced commit (so a stack cannot remove `lockable`, edit the asset, and restore it).
  * **`auto-approve` eligibility uses INTERSECTION** across the protected base policy and every newly introduced commit (so a path is auto-approvable **only if both the base policy and every introduced commit agree**, and **policy files themselves are NEVER auto-approvable**!).
  * Modifying lock or auto-approve policy files on protected bookmarks requires elevated maintainer/admin permission.
  * `refs/backups/*` and `refs/changes/*` uploads are **exempt** from lock checks.
  * At `vcs land` / protected publication: compute affected paths outside the commit mutex across **every newly introduced commit** (including add-then-revert, deletes, replacements, directory renames expanded to contained paths, **both rename source and destination grants**, and conflict resolutions). Inside the atomic commit transaction, verify `main` head + `lock_seq` + valid author/delegated grant matching `(server_incarnation, path_gen)` even when currently unlocked!
  * **Partial-Prefix Landing:** Auto-releases locks ONLY for paths NOT touched by remaining unlanded commits in the same stack (preserving active grants for `C_{m+1}..Ck`). Lock grants stay outside immutable commits.
  * **Offline Policy Conflict & Resilient SSE:** Offline edit of an unchanged locked file returns structured **`LockDenied(owner, scope, path_gen)`** while preserving the local/backup draft. SSE event IDs encode **`<server_incarnation>:<lock_seq>`** with ring replay, heartbeats, full-snapshot resync on gap or incarnation mismatch, `"Lock status: Unknown"` stale UI, and synchronous RPC auto-acquire in editor plugins.

### 5.4 Upload Closure Certificates, `Reconstruct` & Repo-Scoped LAN Cache
* **Resumable Upload Sessions (`control.lmdb`) & Bounded Closure Certificates:**
  * Upload sessions are journal-backed (`15m` active heartbeat + `24h` resumable grace for laptop sleep; expired sessions reaped cleanly on startup).
  * Each session maintains a **Closure Certificate bound to `gc_gen`** tracking `(expected_target_refs, target_roots, verified_objects_set, outstanding_dep_count, provisional_chunk_pins, idempotency_key)`—journaled batched per uploaded Xorb (staying well within `control.lmdb`'s `< 500 MiB` budget), deduplicating completion updates, pinning **logical chunk hashes** (so compaction can move chunks freely and emergency unlink-only GC can reclaim unpinned Xorbs, though any Xorb holding a still-pinned chunk remains protected until release/expiry), validating all CBOR/hashes/Prolly levels/paths/RFC 8878 limits server-side, and revalidating certificates crossing a mark boundary.
* **`Reconstruct` & Server-Brokered Read-Only LAN Cache (Phase 4, Disabled by Default):**
  * `Reconstruct` registers `cap_epoch` with `url_ttl <= cap_ttl` (max 15m).
  * LAN Cache uses an authenticated peer directory on `vcs-server` issuing **15-minute repo-scoped mTLS/JWT tokens** (revoked on offboarding). Peers serve only server-published chunks scoped to the authorized `repo_id` via batched `FetchChunks(repo_id, [chunk_hash...])` + availability summary, rate-limited with a 50 ms hedged head-start before `vcs-server`/S3.

### 5.5 Non-Expiring Device Eviction Pins & Rollback Reconciliation
* **Per-Chunk Evictability & Online/Backup-Ack Gate:**
  * A local chunk may be evicted **ONLY IF** it is outside local offline pins (`vcs offline prepare`, unpushed drafts, active `@`/conflict operands, active `checkout_in_progress`, watcher cache) **AND** backed by a durable **Retention Receipt** `(repo_id, server_incarnation, device_id, root_commit, pin_id)` linked to an **independent, non-expiring device-owned pin in `client_pins`**.
  * **No Disconnected Last-Copy Eviction:** Discarding the **last local copy** of a chunk ALWAYS requires **online `(server_incarnation, pin_id)` validation** right before unlinking local bytes (eliminating the risk of an offline laptop discarding its sole copy after a server rollback or backup pruning!). When an offsite backup target is configured, the server defaults to withholding eviction eligibility until a completed backup manifest with **`journal_seq >= pin_creation_seq`** covers the pin (`backup-ack`). Single-server-without-backup disaster-recovery exposure is explicitly documented.
  * **Strict Ordering & Non-Expiration:** Persist `retention_receipt` + `Location::ServerBacked` (`fsync`) BEFORE unlinking local Xorb bytes. Device-owned `client_pins` **NEVER expire via any 30-day timer**—they end **only** via explicit owner device release (after rehydration, replacement coverage, or intentional deletion of all dependent local roots) or an explicit audited admin force-purge.
* **Client Reconciliation on `server_incarnation` Change (Restore / Reincarnate):**
  1. Immediately freeze local eviction.
  2. Revalidate all local `retention_receipts` against the new incarnation.
  3. Re-upload all locally available commits and chunks missing from the restored server.
  4. If any local commit references evicted chunks lost in the rollback, report the exact unrecoverable set and provide **`vcs graft-recover`** to publish surviving working-tree/descendant state as a clean new root rather than deadlocking on closure checks.

---

## 6. Unified Short-Txn SATB Write-Barrier Garbage Collection (Client & Server)

### 6.1 Complete GC Root Sets
* **Client:** Visible heads, bookmarks, workspace `@` + `last_applied_op_id` + `last_applied_commit_id`, **active `checkout_in_progress` intents, materialization readers, and preflight dependency pins**, retained `op log` down to `shallow_op_frontier` (complete divergent ancestry paths), `vcs offline prepare` pins, unpushed drafts, conflict operands, watcher staging cache, active compaction txns.
* **Server:** All bookmarks, active `refs/changes/<change_id>/head` (plus superseded binary version roots within their 30-day audit window and active interdiff/review readers), `refs/backups/*`, **all non-expiring device-owned `client_pins`**, active in-memory `backup_gen` snapshots, active upload session **chunk-level closure pins**, active reader capability epochs, in-flight compaction txns, and **Zstd dictionaries referenced by live Xorb headers**. *(Landed `review_events` logs are weak historical references.)*

### 6.2 Short-Txn SATB Mark + Bounded Barrier + Nonce-Safe Two-Phase Tombstones
1. **Serialized Mark Activation (`M_epoch`):** Under the commit mutex, capture the root set snapshot at monotonic `M_epoch` and activate the **GC Write Barrier** (excluding any physical object created at `epoch > M_epoch`).
2. **Short-Txn Batched Mark:** Walk the copied root set via **short batched LMDB read transactions** (never holding a long reader!), memoizing `tree_hash`/`manifest_hash` into per-Xorb & per-Pack Roaring Bitmaps (+ live dicts from live Xorb headers).
3. **Bounded Write-Barrier Coverage & Fixpoint Closure:** Root publications, `client_pins`, `op_heads`, positive shortcuts (issued ONLY for live, closure-complete objects; dedup always ignores tombstoned locations), and pending session closure certificates crossing `M_epoch` record touched root/certificate/metadata pins into `barrier_live_set[M_epoch]`. Before tombstoning, the compactor **walks all `barrier_live_set` roots and metadata descendants to transitive closure fixpoint**.
4. **One Atomic Replacement + Tombstone Commit:** Install new `<xorb_id>.<nonce128>.xorb` locations into `index.lmdb`, then under the commit mutex verify zero fixpoint-live/pinned chunks or metadata descendants in old `X` lack a live replacement and journal `TOMBSTONED(tombstone_epoch)` atomically (aborting tombstoning of `X` if liveness changed!).
5. **Epoch-Bounded Drain & Reap:** Unlink old `<xorb_id>.<nonce128>.xorb` only after all reader capabilities and active `backup_gen` snapshots with `epoch <= tombstone_epoch` drain (plus startup `max_presigned_url_ttl` drain in Hybrid mode), then journal `REAPED`. Because upload sessions pin logical chunk hashes (not physical filenames), compaction can move live chunks freely and emergency unlink-only GC can reclaim any unpinned Xorbs immediately.

---

## 7. Phased Implementation Plan, Verification & Format Migration

### 7.1 Studio-Aligned Phased Roadmap
| Phase | Scope | Key Deliverables |
| :--- | :--- | :--- |
| **Phase 1: Durable Local Core & Stack DAG** | Single-node Rust `vcs` | Frozen FastCDC + seam-reconciled parallel chunking, BLAKE3 domain separation, Deterministic CBOR (RFC 8949), trial-Zstd + nonce-qualified self-framed Xorbs, `op_journal.log` + split `control.lmdb` / `index.lmdb` + `fsck --replay-journal` / `--rebuild-index`, CRC32C Metadata Packs, Prolly manifests (`level: u8`), hybrid text/tree merge + algebraic binary conflicts, `op log` + 3-way View merge + `shallow_op_frontier`, local stack commands (`new`, `split`, `squash`, `absorb`, `restack`), short-txn SATB GC + crash DST. |
| **Phase 2: Zero-Copy Worktrees, Offline Prep & Watcher** | Multi-workspace ergonomics | Multi-workspace Views + stale recovery, Tier 1A Reflinks (APFS w/ `mtime` reset, Btrfs/XFS `FICLONE`, ReFS `<4 GiB` segmented cloning w/ source validation), safe Tier 3 sparse copy (NTFS eviction tested), `vcs offline prepare` / `status` + checkout preflight + checkout GC roots, trustworthy OS watcher (watched-root sentinel, racy-clean, destructive-checkout guard, `max-new-file-size`), guarded binary conflicts in `.vcs/conflicts/`, sparse `vcs review` checkouts, cross-platform path security checks. |
| **Phase 3: Self-Hosted `vcs-server` (Local Disk), Locking, Stacked Reviews & Backups** | Production studio hub | Single Rust `vcs-server` binary (Local Disk mode + `init`/`doctor`/`offboard`/`scrub`/`reincarnate`), hash-chained Control Journal + Checkpoints + split `control.lmdb` (`MDB_NOSYNC`) / `index.lmdb`, HTTP/2 + TLS 1.3 (pinned studio CA / ACME) + Ed25519/OIDC auth + repo RBAC, resumable Upload Sessions + bounded closure certificates + `Reconstruct`, **built-in linearizable file locking (`path_gen` + `server_incarnation` + tamper-proof policy union + bulk OFPA + stale-base check + `<incarnation>:<lock_seq>` SSE ring)** + **Unreal Engine lock/status MVP plugin**, tamper-proof `review_events` + linear stack `vcs submit` + rebase-aware/conflicted interdiffs + server-computed approval carry-forward + fast-forward `vcs land` + artist auto-approve + sandboxed web UI, non-expiring `client_pins` eviction receipts + rollback reconciliation (`vcs graft-recover`), single-boundary `vcs-server backup` & `restore`. |
| **Phase 4: Hybrid S3/R2, LAN Cache, VFS & Studio Polish** | Scale & studio extensions | Hybrid S3/R2 mode (hard-gated conditional `PutObject`, `remote_durable_seq` watermark, server-streamed verified uploads, presigned GETs + startup drain, time-bounded `lease.json` + trash backstop, manual failover + restore quarantine), server-brokered mTLS repo-scoped LAN chunk cache (`FetchChunks`, 15m tokens, disabled by default), Unity & Blender lock plugins, Tier 1B Raw-Extent CAS (`.rawmeta`), Zstd dict training + Old-Gen coalescing, opt-in Tier 2 VFS (Linux FUSE & NTFS ProjFS), out-of-process media preview worker, `vcs bundle`, opt-in sandboxed WASM preflate codecs, Git bridge. |

### 7.2 Required Executable Verification Matrix (DST + Integration)
1. **Journal Commit Point, Group Commit & LMDB Resilience:** **Same-batch double lock acquire** (and same-batch double land on same `expected_main`) rejects the second mutation via tentative overlay; **unclean-stop / power-loss rebuild of `control.lmdb`** cleanly restores exact state from Checkpoint + Journal; `MDB_MAP_FULL` / ENOSPC *after* journal `fsync` commits exactly once and returns stable idempotency result on retry; journal ending before `commit.witness` or `remote_durable_seq` fails closed; `fsck --rebuild-index` never resurrects tombstoned Xorbs.
2. **Backup, Restore & Rollback Detection:** Metadata publication between pack seal and backup checkpoint reconstructs 100% of strong roots; Hybrid journal shipping ahead of metadata stops recovery at `remote_durable_seq`; ZFS/VM snapshot rollback (even after advancing past the client's `seq` on a divergent timeline!) is caught by `seq_chain_index` and latches server write-refusal; restored server freezes GC, rebinds active locks to same owners, and rejects old fencing tokens/sessions; Hybrid restore quarantines unknown physical generations.
3. **Eviction & Offline Safety:** Disconnected workstation cannot discard sole local copy (online `(incarnation, pin_id)` validation required; `backup-ack` requires manifest `journal_seq >= pin_seq`); deleting `refs/backups/*` from Device B preserves Device A's non-expiring `client_pins`; `vcs offline prepare` blocks destructive checkout when offline chunks are missing; rollback reconciliation (`vcs graft-recover`) recovers surviving commits cleanly.
4. **Stacked Diffs & Tamper-Proof Locking:** Submitting `v3` while approved `v2` is landing rejects `v2` atomically; revoking an approval transitively invalidates `ApprovalCarriedForward` and blocks carry-forward across `policy_gen` changes; **self-granted auto-approve stack** (adding auto-approve rule + modifying asset/policy) is rejected by intersection rule; removing `lockable` + editing + restoring is rejected by union rule; partial-prefix landing preserves locks for remaining stack commits; force-unlock → reacquire → rename → stale push fails; offline edit of unchanged locked file returns `LockDenied`; SSE disconnect across lock changes and incarnation bumps converges via `<incarnation>:<lock_seq>`.
5. **GC & Physical Nonce Safety:** GC tombstoning followed by re-upload of identical chunk bytes (`<xorb_id>.<nonce2>.xorb`) survives delayed unlink of `<nonce1>`; GC activation during closure verification or local checkout preserves all dependencies; restart with outstanding presigned GET URLs honors `max_presigned_url_ttl` drain; LAN membership revocation stops serving within 15m.
6. **Canonical Golden Vectors & Fuzzing:** Cross-implementation vectors for CBOR, single-vs-parallel FastCDC, Prolly trees; fuzz malformed Xorbs, Zstd bombs (RFC 8878), Web UI sandbox/XSS isolation, and path traversal/case-fold attacks. Readers permanently retain `v1..N` decoders.

---

## 8. Architecture Decision Records (ADRs)

| ID | Decision | Chosen Design | Key Rejected Alternatives & Why | Primary Tradeoff |
| :--- | :--- | :--- | :--- | :--- |
| **ADR-1** | **Topology** | Single-binary self-hosted hub (`vcs-server`) + offline-first `jj` client (+ optional read-only LAN cache) | *Pure P2P multi-master:* huge complexity (multi-promisor transfers, partial-to-partial failures) with little value for 2–30 person studios. *Perforce server workspaces:* breaks offline work. | Requires running one lightweight `vcs-server` binary; not built for untrusted open-source forks. |
| **ADR-2** | **Journal + Split LMDB** | Hash-chained Control Journal (`group-fsync` on tentative overlay + `commit.witness`) + small `control.lmdb` (`MDB_NOSYNC`, discarded & rebuilt from Checkpoint + Journal on unclean stop) + derived `index.lmdb` | *Single LMDB for control + chunk index:* queues lock acquires behind chunk writes. *Replaying `MDB_NOSYNC` LMDB after power loss:* risks silent corruption since LMDB lacks page checksums. *Validating batch against applied state only:* breaks linearizability. | `index.lmdb` uses ~3.0–3.7 GiB/TiB on local NVMe; unclean restart rebuilds `control.lmdb` from last verified checkpoint + journal. |
| **ADR-3** | **Chunking & Manifests** | Frozen FastCDC (`16 KiB–1 MiB`, avg `64 KiB`) + BLAKE3 + seam-reconciled parallel scan; exhaustive tree variants + Prolly tree w/ `level: u8` | *Whole-file blobs (Git/LFS):* poor binary dedup. *Mandatory whole-file BLAKE3:* forces 50 GiB read on small edit. *Solid 4 MiB Zstd frames in v1:* complicates range verification & GC. | Small text repos rely on Zstd dicts rather than solid multi-file blocks; flat checksums computed lazily. |
| **ADR-4** | **Nonce Xorbs & Compression** | Nonce-qualified self-framed Xorbs (`<xorb_id>.<nonce128>.xorb`), whole-file `xorb_id` over `[0..len-36)`, 4 KiB trial-Zstd gate + live-header Zstd dicts | *Monotonic `phys_gen` counter:* rewinds on restore and requires durable counter tracking. *Content-addressed filename only:* delayed unlink deletes newly re-uploaded identical Xorb. | Core v1 stores compressed archives raw unless unpacked (Phase 4 opt-in sandboxed WASM preflate). |
| **ADR-5** | **Stacked Diffs & Landing** | Modern `jj` + hybrid text/tree merge + `change_id` linear stacks + server-stamped `review_events` + server-computed carry-forward + **fast-forward-only v1 `vcs land`** + artist auto-approve | *Server-side rebase landing in v1:* diverges commit IDs against offline stacks. *Client-written review refs / `rebase_only` flags:* forgeable approvals & lost comments. *Tree-only merge:* false text conflicts. | If `main` moves before land, client restacks locally (`vcs land --restack`); merge commits excluded from v1 stacks. |
| **ADR-6** | **Worktrees, Offline & Watcher** | Phase 2 Tier 1A Reflinks + Tier 3 plain sparse copy; `vcs offline prepare` + preflight guard; watched-root sentinel + stability checks + guarded `.vcs/conflicts/` | *Writable hardlinks:* corrupt shared cache/worktrees. *macOS FileProvider:* incompatible OS-owned semantics. *Implicit offline assumptions:* breaks undo after cache eviction. | Users run `vcs offline prepare` before travel when LRU eviction is enabled; stock Windows NTFS relies on sparse + eviction. |
| **ADR-7** | **Native Locking & Policies** | Built into `vcs-server`; persistent `path_gen` + `server_incarnation` (owner-rebound on restore); `lockable` = UNION, `auto-approve` = INTERSECTION (policy files never auto-approvable); bulk OFPA; `<incarnation>:<lock_seq>` SSE ring | *Separate lock sidecar:* ops overhead + lock-vs-push race. *Union on auto-approve:* lets a stack self-grant auto-approve. *HTTP/2 push:* removed from browsers. | File-level locks only in v1 (directory locks deferred); offline edits can still hit `LockDenied` policy conflicts on sync. |
| **ADR-8** | **Backups, Rollback & Hybrid** | Serialized single-boundary incremental `vcs-server backup`; client `(incarnation, seq, chain_hash)` rollback detection + `reincarnate`; Phase 4 Hybrid w/ conditional-PUT gate, `remote_durable_seq` watermark, server-streamed uploads, presigned GETs + startup drain, manual failover | *`mdb_env_copy2` backup:* holds multi-hour LMDB readers & races GC deletes. *Presigned staged S3 uploads:* doubles traffic + provider conditional-copy quirks. *Automatic S3 lease failover:* S3 cannot atomically fence delayed deletes against an unrelated lease object. | Hybrid uploads traverse `vcs-server` bandwidth and failover requires disabling the old writer; Local Disk RPO equals backup interval. |
| **ADR-9** | **Non-Expiring Eviction Pins** | Per-chunk evictability backed by non-expiring device-owned `client_pins` + **mandatory online `(incarnation, pin_id)` check** right before discarding sole local copy (`backup-ack` requires `journal_seq >= pin_seq`) + `vcs graft-recover` | *Disconnected eviction via offline `backup-ack`:* pruned backup + server rollback loses sole copy. *30-day expiring pins:* offline laptop loses evicted data on day 31. | Last-copy local eviction waits until next online contact (takes milliseconds); unreachable abandoned device pins persist until released/admin-purged. |
| **ADR-10** | **Bounded SATB GC** | Short-txn SATB Mark + bounded closure-certificate Write Barrier (chunk-level session pins) + atomic replacement/tombstone journal commit + epoch drain + Generational Xorbs | *Physical-file session pins:* lets a 24h sleeping upload block compaction & emergency GC. *Expanding millions of descendants under commit mutex:* stalls lock/write latency. | Lightweight barrier logging during active mark windows. |
| **ADR-11** | **LAN Cache, Web UI & Security** | Server-brokered mTLS LAN cache (15m repo-scoped tokens, `FetchChunks` RPC, disabled by default); sandboxed Web UI origin + out-of-process media preview worker; pinned CA clone URL | *Unauthenticated mDNS + studio-wide cert:* leaks repo inventory & lets repo-A user probe confidential repo-B chunks. *Same-origin repo file serving:* stored XSS on approve/land. | LAN cache refreshes tokens every 15 minutes; confidential sub-projects use separate repos. |
