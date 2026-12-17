# Stacksave technical implementation plan (`vcs` / `vcs-server`)

> **Companion to:** [vcs-architecture-plan.md](vcs-architecture-plan.md) (**v5 Final Baseline**, hardened across 6 total review rounds with Claude Fable 5.2 and GPT-6.3 Astra).
> **Purpose:** Concrete Rust workspace blueprint, byte-level file formats, CBOR schemas, LMDB DBI tables, HTTP/2 wire endpoints, CLI specs, and sprint-by-sprint build order so implementation can begin immediately on Day 1.

---

## 1. Rust Cargo Workspace & Crate Dependency Graph

Use a single Cargo workspace producing two primary binaries (`vcs` and `vcs-server`) plus a deterministic simulation test runner (`vcs-sim`) and an Unreal Engine plugin bridge (`vcs-ue-bridge`):

```text
studio-vcs/
├── Cargo.toml                  # Workspace manifest (Rust edition 2024, MSRV 1.85+)
├── crates/
│   ├── vcs-core/               # Domain-separated BLAKE3 hashes, CBOR helpers, path normalization & validation
│   ├── vcs-chunk/              # Normative FastCDC + exact seam-reconciled parallel chunker + trial-Zstd
│   ├── vcs-format/             # Xorb reader/writer, Metadata Pack reader/writer, Control Journal & commit.witness
│   ├── vcs-store/              # Split control.lmdb + index.lmdb (heed), tentative-overlay group commit, SATB GC
│   ├── vcs-dag/                # Prolly manifests, MergedTree, hybrid text/binary 3-way merge, op log, 3-way View merge, interdiffs
│   ├── vcs-worktree/           # Tier 1A reflinks (APFS/Btrfs/ReFS), Tier 3 sparse copy, OS watcher daemon, offline prepare
│   ├── vcs-proto/              # Shared HTTP/2 CBOR RPC types, auth tokens, SSE lock events, Reconstruct terms
│   ├── vcs-client/             # High-level client workflows (submit, review, land, lock, offline, graft-recover)
│   ├── vcs-cli/                # `vcs` CLI binary (clap) + background watcher subcommand
│   ├── vcs-server/             # `vcs-server` single binary (axum/hyper HTTP/2, built-in locks, reviews, sandboxed Web UI, backup/restore)
│   └── vcs-sim/                # Deterministic Simulation Testing (DST) harness, crash injector, golden vector generator
└── plugins/
    └── unreal-vcs/             # Phase 3 Unreal Engine ISourceControlProvider C++ plugin (talks to local `vcs` daemon/CLI)
```

### Acyclic Dependency Rules
* `vcs-core` → *(leaf; zero internal deps)*
* `vcs-chunk` → `vcs-core`
* `vcs-format` → `vcs-core`, `vcs-chunk`
* `vcs-store` → `vcs-core`, `vcs-format`
* `vcs-dag` → `vcs-core`, `vcs-chunk`, `vcs-store`
* `vcs-worktree` → `vcs-core`, `vcs-chunk`, `vcs-store`, `vcs-dag`
* `vcs-proto` → `vcs-core`, `vcs-dag`
* `vcs-client` → `vcs-store`, `vcs-dag`, `vcs-worktree`, `vcs-proto`
* `vcs-cli` → `vcs-client`
* `vcs-server` → `vcs-store`, `vcs-dag`, `vcs-proto`
* `vcs-sim` → *(depends on all library crates + injectable `Fs` / `Clock` / `Net` traits)*

### Core Third-Party Crate Selection
| Responsibility | Crate | Why |
| :--- | :--- | :--- |
| Hashing | `blake3` (w/ `rayon`) | SIMD-accelerated 256-bit hashing + native `derive_key` domain separation. |
| Compression | `zstd` (`zstd-safe`) | Fast level-1 trial probe, dict support, explicit RFC 8878 `max_window_log` & output byte caps. |
| Canonical CBOR | `ciborium` + strict canonical encoder/validator | Enforces RFC 8949 §4.2.1 shortest-int & sorted-key deterministic encoding. |
| Embedded ACID KV | `heed` (safe `liblmdb` wrapper) | Zero-copy mmap reads, multiple named DBIs, `mdb_reader_check`, `mdb_env_set_mapsize`. |
| Checksums & Bitmaps | `crc32c`, `roaring` | Hardware SSE4.2/NEON CRC32C for pack/journal frames; compact per-Xorb live chunk bitmaps for GC. |
| Parallelism & Async | `rayon`, `tokio` | `rayon` for CPU-bound chunking/hashing/merging; `tokio` for HTTP/2 server & async range hydration. |
| HTTP/2 & TLS | `axum`, `hyper`, `reqwest`, `rustls`, `rcgen` | Pure-Rust TLS 1.3 + HTTP/2 (optional HTTP/3 via `quinn`/`h3` later), self-signed studio CA generation. |
| Crypto / Auth | `ed25519-dalek`, `rand` (`OsRng`) | Peer/user auth keys, server-signed rollback tuples, CSPRNG 128-bit physical Xorb nonces. |
| Text 3-Way Merge | `diffy` / `imara-diff` | Fast histogram diff + line-based 3-way merge for text files `<= 4 MiB`. |
| File Watcher | `notify` (+ platform-specific `fsevent-sys` / `inotify` / Win32 USN wrapper) | Exposes continuity-gap flags (`MustScanSubDirs`, `IN_Q_OVERFLOW`, USN journal wrap). |
| CLI & Testing | `clap`, `proptest`, `insta`, `criterion` | Ergonomic CLI, property/fuzz testing, golden snapshots, and benchmark suite. |

---

## 2. Normative Binary Formats & Canonical CBOR Schemas

All fixed-width binary integers in Xorbs, Metadata Packs, Journals, and Witnesses are **little-endian** unless explicitly noted (LMDB ordered sequence keys use **big-endian** so lexicographical sort equals numerical order).

### 2.1 Domain-Separated BLAKE3 Keys (`vcs-core`)
```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash32(pub [u8; 32]);

pub mod domain {
    pub const CHUNK:    &str = "vcs.v1.chunk";
    pub const MANIFEST: &str = "vcs.v1.manifest";
    pub const TREE:     &str = "vcs.v1.tree";
    pub const COMMIT:   &str = "vcs.v1.commit";
    pub const VIEW:     &str = "vcs.v1.view";
    pub const OP:       &str = "vcs.v1.op";
    pub const DICT:     &str = "vcs.v1.dict";
    pub const REVIEW:   &str = "vcs.v1.review";
    pub const XORB:     &str = "vcs.v1.xorb";
    pub const JOURNAL:  &str = "vcs.v1.journal";
    pub const RAWDESC:  &str = "vcs.v1.rawdesc";
}

pub fn hash_domain(ctx: &str, bytes: &[u8]) -> Hash32 {
    let key = blake3::derive_key(ctx, b"studio-vcs-v1");
    Hash32(*blake3::keyed_hash(&key, bytes).as_bytes())
}
```

### 2.2 Normative FastCDC & Exact Seam-Reconciled Parallel Chunker (`vcs-chunk`)
* **Constants (`chunker_version = 1`):**
  * `INLINE_LIMIT = 512`
  * `MIN_CHUNK = 16 * 1024` (16 KiB)
  * `AVG_CHUNK = 64 * 1024` (64 KiB)
  * `MAX_CHUNK = 1024 * 1024` (1 MiB)
  * `MASK_S = 0x0003_5907_0353_0000_u64` (15 bits set; used for `[MIN_CHUNK .. AVG_CHUNK)`)
  * `MASK_L = 0x0000_D900_0353_0000_u64` (11 bits set; used for `[AVG_CHUNK .. MAX_CHUNK)`)
  * `GEAR_TABLE: [u64; 256]` — generated deterministically from BLAKE3 XOF of `"studio-vcs-v1-fastcdc-gear-table"` and hard-coded into `vcs-chunk/src/gear.rs` + golden vector JSON.
* **Sprint 1 encoding choices:** Interpret Gear XOF output as consecutive little-endian u64s. Start each fingerprint at zero, skip the first 16 KiB, then update with wrapping `(fp << 1) + gear[byte]`. A mask hit at index `i` cuts immediately before that byte. Force a cut at 1 MiB or EOF. The literal masks above yield a mean of 41.43 KiB on the deterministic 200 MiB fixture. Treat 64 KiB as the mask transition threshold for this version. Revisit sizing estimates before committing to long-lived repositories.
* **Exact Parallel Seam Reconciliation Algorithm:**
  1. If `file_len <= 16 MiB`, run single-threaded FastCDC directly.
  2. For `file_len > 16 MiB`, split into `16 MiB` windows `W_0, W_1, ..., W_{k-1}`.
  3. In parallel via `rayon`, scan each `W_i` starting at its window start offset `start_i` to produce a sorted vector of speculative cut offsets `cuts[i]` (noting `W_0` is exact from offset `0`).
  4. Sequentially stitch `i = 1..k`:
     * Let `pos` be the last confirmed cut offset from `W_{i-1}` (which lies inside `[start_i - MAX_CHUNK, start_i)`).
     * Advance `pos = next_fastcdc_cut(file, pos)`.
     * Check if `pos` appears in `cuts[i]` (binary search).
       * **If exact coincidence:** adopt the remaining suffix of `cuts[i]` starting from `pos` in O(1) and move to `W_{i+1}`!
       * **If no coincidence yet:** keep calling `pos = next_fastcdc_cut(file, pos)` until either `pos` hits a cut in `cuts[i]` or `pos >= end_i` (gracefully handling arbitrarily long constant-byte forced `MAX_CHUNK` runs!).
  5. Hash all finalized chunk slices in parallel with `rayon` (`hash_domain(CHUNK, slice)`).

### 2.3 Xorb On-Disk Binary Layout (`vcs-format/src/xorb.rs`)
Filename: `xorbs/<xorb_id_hex>.<nonce128_hex>.xorb`
```text
[FileHeader]
  magic:       [u8; 4] = *b"VXRB"
  fmt_ver:     u16     = 1
  gen_tier:    u8      // 0 = Young, 1 = Old
  flags:       u8      // reserved = 0
  dict_count:  u16
  dict_hashes: [[u8; 32]; dict_count]

[ChunkFrame] × N  (each offset stored in footer)
  chunk_hash:  [u8; 32]   // BLAKE3(CHUNK, raw_bytes)
  codec:       u8         // 0 = RAW, 1 = ZSTD, 2 = ZSTD_DICT
  dict_idx:    u16        // index into FileHeader.dict_hashes (0xFFFF if none)
  flags:       u8         // 0
  raw_len:     u32        // strictly <= 1_048_576 (1 MiB)
  comp_len:    u32        // payload byte length (== raw_len if RAW)
  payload:     [u8; comp_len]

[FooterEntry] × N (sorted ascending by chunk_hash; 48 bytes each)
  chunk_hash:   [u8; 32]
  frame_offset: u32       // offset from file start (max Xorb <= 128 MiB fits u32 easily)
  comp_len:     u32
  raw_len:      u32
  codec:        u8
  dict_idx:     u16
  reserved:     u8

[Trailer] (44 bytes total)
  footer_offset: u32
  footer_len:    u32
  xorb_id:       [u8; 32] // BLAKE3(XORB, file[0 .. file_len - 36])
  trailer_magic: [u8; 4]  = *b"BRXV"
```

### 2.4 Metadata Pack, Control Journal & Dual-Slot Witness Formats (`vcs-format`)
* **Metadata Pack (`meta/<pack_id>.<nonce128>.mpack`):**
  * Header: `magic "VMPK" (4B) | fmt_ver (u16) | flags (u16)`
  * Repeated Record Frame: `obj_type (u8) | payload_len (u32) | payload (CBOR bytes) | crc32c (u32)` (CRC covers `obj_type + payload_len + payload`).
* **Control Journal (`control/seg-<seq_start_20d>.cjournal`):**
  * Repeated Journal Frame:
    ```text
    magic:           [u8; 4] = *b"VCJN"
    journal_seq:     u64     // strictly monotonic: prev_seq + 1
    prev_chain_hash: [u8; 32]// BLAKE3(JOURNAL, prev_chain_hash || prev_frame_bytes)
    payload_len:     u32
    payload:         [u8; payload_len] // Deterministic CBOR ControlJournalEntry
    crc32c:          u32     // CRC32C over all preceding fields of this frame
    ```
  * Rollover segment every `64 MiB` or on Control Checkpoint. Retain segments back through at least **2 verified checkpoints**.
* **Dual-Slot Committed-Prefix Witness (`control/commit.witness.a` and `.b`):**
  * 72-byte fixed record: `magic "VCWT"(4B) | slot_gen(u64) | committed_seq(u64) | chain_hash(32B) | incarnation(16B) | crc32c(4B)` (total 72 bytes).
  * Alternate writing `.a` and `.b` with `fsync` right after journal group-`fsync` before acking clients. Startup picks the highest valid `slot_gen` and **fails closed** if the journal ends below `committed_seq`!

### 2.5 Canonical CBOR Schemas (Fixed Integer Map Keys — RFC 8949 §4.2.1)
Every object is encoded as a CBOR map with small unsigned integer keys (smallest canonical bytes, sorted ascending):

* **`ProllyNode` (`vcs.v1.manifest`):**
  * `0: level (u8)` — `0` for leaf, `1..N` for internal (prevents leaf/internal hash collisions!)
  * `1: entries (Array<[Hash32, u64]>)` — leaf: `(chunk_hash, raw_len)`; internal: `(child_manifest_hash, subtree_byte_len)`
* **`Tree` (`vcs.v1.tree`):**
  * `0: entries (Array<TreeEntry>)` — sorted strictly ascending by raw UTF-8 `name` bytes:
    * `InlineFile`: `[0, name, mode_exec_bool, raw_bytes]` (`raw_bytes.len() <= 512`)
    * `SingleChunkFile`: `[1, name, mode_exec_bool, chunk_hash, raw_len]` (`513..=1_048_576`)
    * `ChunkedFile`: `[2, name, mode_exec_bool, manifest_hash, total_raw_size]` (`chunks >= 2`)
    * `Symlink`: `[3, name, target_bytes]`
    * `Subtree`: `[4, name, subtree_hash]`
* **`MergedTree` (embedded in `Commit`):**
  * Resolved: `[0, tree_hash]`
  * Conflict: `[1, adds: Array<tree_hash>, removes: Array<tree_hash>]` (`adds.len() == removes.len() + 1`, canonically multiset-reduced & sorted)
* **`Commit` (`vcs.v1.commit` — derived `commit_id` excluded):**
  * `0: change_id ([u8; 16])`
  * `1: parents (Array<Hash32>)`
  * `2: root_tree (MergedTree)`
  * `3: author (Signature { name, email, ts_ms, tz_offset_min })`
  * `4: committer (Signature)`
  * `5: description (String)`
  * `6: headers (Map<String, String>)` *(e.g. optional `stack_id`; NEVER `predecessors` or lock grants!)*
* **`Operation` (`vcs.v1.op`, local client):**
  * `0: parents (Array<Hash32>)`
  * `1: view_id (Hash32)`
  * `2: predecessors (Map<Hash32, Array<Hash32>>)` *(out-of-band rewrite map)*
  * `3: timestamp_ms (i64)`, `4: description (String)`
* **`ControlJournalEntry` (server authoritative log):**
  * Tagged enum with absolute post-state + `idempotency_key (Option<IdempKey>)` + `cached_response_cbor`:
    * `InitRepo`, `UpdateBookmarks`, `SubmitStackVersion`, `AppendReviewEvent`, `LandPrefix`, `AcquireLocks` (bulk), `ReleaseLocks`, `ForceUnlock`, `UpsertUploadSession` (batched per Xorb), `CloseUploadSession`, `GrantClientPin`, `ReleaseClientPin`, `RecordTombstone`, `RecordReaped`, `UpdateUsersAcl`, `Reincarnate`.

---

## 3. Split LMDB Schemas & Group-Commit State Machine (`vcs-store`)

### 3.1 Server `control.lmdb` DBIs (Small, `< 500 MiB`, `MDB_NOSYNC` + `control.clean` Marker)
| DBI Name | Key Encoding | Value Encoding (CBOR / Fixed) |
| :--- | :--- | :--- |
| `server_meta` | ASCII key (`"incarnation"`, `"applied_seq"`, `"lock_seq"`, `"gc_epoch"`, `"schema_ver"`, `"gc_frozen"`) | Fixed bytes / u64 |
| `seq_chain_index` | `journal_seq (u64 BE)` | `chain_hash (32B)` — enables O(1) rollback detection even after divergent advance! |
| `bookmarks` | `BLAKE3(canonical_name) (32B)` | `{ name, target_commit, protected: bool, policy_gen: u64 }` |
| `review_refs` | `change_id (16B)` | `{ owner, current_ver: u32, versions: Vec<VersionMeta>, state: Open\|Landed\|Abandoned\|Folded }` |
| `review_events` | `change_id (16B) \|\| event_seq (u64 BE)` | `{ actor, ts_ms, kind: ReviewEventKind }` |
| `locks` | `BLAKE3(canonical_path) (32B)` | `{ canonical_path, path_gen: u64, grant: Option<LockGrant> }` *(persists `path_gen` even when `grant == None`!)* |
| `lock_events` | `lock_seq (u64 BE)` | `{ incarnation, lock_seq, ts_ms, changes: Vec<LockDelta> }` *(ring-trimmed past 100k events)* |
| `client_pins` | `pin_id (16B)` | `{ device_id, user_id, root_commit, pin_journal_seq: u64, created_ms }` |
| `upload_sessions` | `session_id (16B)` | `{ user_id, gc_gen: u64, expected_refs, verified_objs, outstanding_deps: u64, pinned_chunks_by_xorb, expires_ms }` |
| `idempotency` | `principal_hash (16B) \|\| client_key (32B)` | `{ request_hash (32B), journal_seq: u64, response_cbor }` *(TTL-pruned after 7d)* |
| `tombstones` | `phys_filename_hash (32B)` | `{ phys_path, kind: Xorb\|MetaPack, tombstone_epoch: u64, state: Tombstoned\|Reaped }` |
| `users_acl` | `user_id (String)` | `{ pubkeys: Vec<Ed25519Pub>, roles, branch_rules, active: bool }` |

### 3.2 Server & Client `index.lmdb` DBIs (Derived, Rebuildable via `fsck --rebuild-index`)
| DBI Name | Key Encoding | Value Encoding |
| :--- | :--- | :--- |
| `chunk_locations` | `chunk_hash (32B)` | `SmallVec<ChunkLoc>` (`Xorb { xorb_id, nonce, offset, comp_len, raw_len, codec, dict_id }` \| `RawBacking` \| `ServerBacked`) |
| `meta_index` | `obj_hash (32B)` | `{ pack_id, nonce, offset: u64, len: u32, obj_type: u8 }` |
| `xorb_meta` | `xorb_id (32B) \|\| nonce (16B)` | `{ gen_tier, chunk_count, raw_bytes, comp_bytes, dict_hashes, created_epoch }` |

### 3.3 Group-Commit Tentative Overlay Engine (Pseudocode)
```rust
struct CommitBatcher {
    mu: Mutex<BatcherState>, // never held across network I/O or tree walks
}

fn commit_mutation(req: MutationReq) -> Result<MutationResp> {
    // 1. Heavy work BEFORE mutex: tree diff, lock path expansion, interdiff, CBOR check
    let prepared = precompute_outside_mutex(&req)?;

    let (rx, is_leader) = {
        let mut st = batcher.mu.lock();
        // Validate against applied control.lmdb + in-memory tentative overlay!
        let (entry, resp) = validate_against_overlay(&control_env, &st.overlay, prepared)?;
        let seq = st.next_seq;
        st.next_seq += 1;
        let chain_hash = append_journal_frame(&mut st.journal_buf, seq, st.head_chain_hash, &entry);
        st.head_chain_hash = chain_hash;
        st.overlay.apply_tentative(&entry); // immediately visible to next item in THIS batch!
        st.pending.push((seq, entry, resp, tx));
        (rx, st.pending.len() == 1)
    };

    if is_leader {
        flush_batch_group_fsync(&batcher)?;
    }
    rx.recv()? // Client ack, reader visibility, and SSE wait strictly until fsync + witness + apply!
}

fn flush_batch_group_fsync(batcher: &CommitBatcher) -> Result<()> {
    // Brief coalesce window (~1ms under load) or immediate flush:
    // 1. write_all + fsync (F_FULLFSYNC on macOS) on Control Journal.
    //    On fsync error => FATAL ABORT & RECOVER (never retry!).
    // 2. Write & fsync dual-slot commit.witness.{a|b} with (last_seq, head_chain_hash).
    // 3. Apply entire batch to control.lmdb in one write txn (with applied_seq = last_seq).
    //    On MDB_MAP_FULL => hold commit mutex, drain readers, mdb_env_set_mapsize, retry apply!
    // 4. Clear tentative overlay, emit SSE lock events, resolve all waiter channels!
}
```

### 3.4 Startup Recovery Algorithm (`vcs-server`)
1. Verify local filesystem (reject NFS/SMB) and acquire exclusive `repo.lock` (`flock`).
2. Read `control/commit.witness.{a,b}` → highest valid `(witness_seq, witness_hash, incarnation)`.
3. Check `control/control.clean`:
   * **Absent (unclean stop / power loss):** Delete `control.lmdb` files completely; load latest verified force-synced `control/ckpt-<seq>.cbor` into a fresh `control.lmdb`.
   * **Present (clean shutdown):** Remove `control.clean`, open `control.lmdb`, run `mdb_reader_check()`.
4. Scan Control Journal segments forward from `applied_seq + 1`, verifying every frame's `CRC32C` and `prev_chain_hash` link, applying every valid hash-chained frame into `control.lmdb`.
5. **Fail-Closed Check:** If the highest valid journal frame `< witness_seq` (or `< Hybrid remote_durable_seq`), abort startup with `E_JOURNAL_TRUNCATED` (never silently truncate acknowledged history!).
6. Verify `index.lmdb` exists and matches `tombstones` (rebuilding from Xorb footers + Metadata Packs if missing/corrupt; resuming any `Tombstoned` drains).
7. On graceful shutdown: `mdb_env_sync(control_env, force=true)` → write `control.clean` + `fsync` dir.

---

## 4. Worktrees, Reflinks & Watcher Subsystem (`vcs-worktree`)

### 4.1 Platform `FsMaterializer` Trait
```rust
pub trait FsMaterializer: Send + Sync {
    fn probe_same_volume(&self, cache_dir: &Path, worktree_dir: &Path) -> MaterializeTier;
    fn clone_file(&self, src_ro: &Path, dst: &Path, exec_bit: bool) -> io::Result<()>;
}
```
* **macOS (APFS):** `libc::clonefile(src, dst, 0)` → `fchmod` (`0644`/`0755`) → `utimensat(NOW)` (resets inherited `mtime` so `UnrealBuildTool`/`ninja` detect switched files!).
* **Linux (Btrfs/XFS/bcachefs):** `open(dst, O_WRONLY|O_CREAT|O_EXCL)` → `ioctl(dst_fd, FICLONE, src_fd)` → `fchmod`.
* **Windows (ReFS Dev Drive):** Validate `(file_id, size, mtime, usn)` before/after; pre-size destination via `SetFileInformationByHandle(FileEndOfFileInfo)`; loop `DeviceIoControl(FSCTL_DUPLICATE_EXTENTS_TO_FILE)` in cluster-aligned `< 4 GiB` chunks (`2 GiB` safe stride); copy unaligned tail bytes.
* **Fallback (ext4 / stock NTFS / cross-volume):** Direct sparse streaming copy into temp file + atomic `rename()` (`O_NOFOLLOW`, **never hardlinks**).

### 4.2 Watcher Daemon & Snapshot Barrier Flow
* `vcs watch-daemon` (auto-spawned per repo, communicates over Unix domain socket / Windows named pipe):
  1. Subscribes to OS events (`FSEvents`, `inotify`, `USN Journal`), filtering `.vcsignore` before enqueueing dirty paths.
  2. Tracks `(workspace_gen, path_gen)` in workspace `state.db`. On any continuity gap (`MustScanSubDirs`, `IN_Q_OVERFLOW`, USN wrap, daemon restart, NFS/SMB), sets `needs_reconcile = true`.
  3. Background worker thread pool chunks dirty files (`<= 64 MiB` untracked guard via `snapshot.max-new-file-size`) into Young-Gen Xorbs, re-checking `(inode, size, mtime, ctime)` before & after CoW clone/read and rejecting completions whose `path_gen` is stale.
  4. **Snapshot Barrier (`push`, `submit`, `rebase`, `new`):** Write unique token to `<worktree>/.vcs-sync-sentinel`, await daemon echo of that token (draining OS event queue), run reconciliation if `needs_reconcile`, enforce Git's racy-clean rule (`mtime >= index_ts`), flush all dirty jobs, and fail explicitly if any file is actively changing mid-save.

---

## 5. HTTP/2 Wire API & Unreal Engine Integration (`vcs-proto` / `vcs-server`)

All RPC endpoints use **HTTP/2 over TLS 1.3**, `Content-Type: application/cbor`, `Authorization: Bearer <ed25519-signed-jwt>`, `X-Vcs-Client-Version`, and `X-Vcs-Last-Seen: <incarnation>:<seq>:<chain_hash>` (enabling automatic rollback detection on every call!).

| Endpoint | Method | Purpose & Core Contract |
| :--- | :--- | :--- |
| `/v1/repos/{repo}/handshake` | `GET` | Returns `server_incarnation`, `journal_seq`, `chain_hash` at client's last-seen `seq` (latches write-refusal if client presents valid server-signed tuple ahead of server!), `min_client_version`, `lock_seq`. |
| `/v1/repos/{repo}/uploads/begin` | `POST` | Opens journal-backed resumable `UploadSession` (`15m` heartbeat / `24h` orphan grace), binds `expected_refs` + `idempotency_key` + `gc_gen`. |
| `/v1/repos/{repo}/uploads/{sid}/negotiate` | `POST` | Hierarchical exact graph negotiation (commits → trees → manifests → batched 10k `chunk_hash`es); shortcuts only on live closure-complete pinned objects; skips tombstoned locations. |
| `/v1/repos/{repo}/uploads/{sid}/xorb` | `PUT` | Streams framed Xorb; server verifies every chunk's bounds (`<= 1 MiB`), RFC 8878 Zstd decode, BLAKE3, and whole-file `xorb_id`, writes `xorbs/<id>.<nonce>.xorb` + `fsync` dir, updates session Closure Certificate (batched chunk pins). |
| `/v1/repos/{repo}/uploads/{sid}/commit` | `POST` | Atomic journaled commit for bookmarks, stacks (`refs/changes/<id>/v<N>`), or `refs/backups/<user>/*`; verifies Closure Certificate, ACLs, policy union/intersection, lock `path_gen`, and idempotency key. |
| `/v1/repos/{repo}/fetch/meta` | `POST` | Streams missing commits, trees, manifests, dicts, and review events from client frontier. |
| `/v1/repos/{repo}/reconstruct` | `POST` | Atomically registers `cap_epoch` and returns run-length `(xorb_id, url, byte_range, chunk_entries, cap_expiry)` terms (`url_ttl <= cap_ttl`). |
| `/v1/repos/{repo}/xorbs/{xorb_key}` | `GET` | Supports HTTP `Range` requests (`206 Partial Content`) for Local Disk mode (or redirects/presigned GET in Phase 4 Hybrid mode). |
| `/v1/repos/{repo}/locks/acquire` | `POST` | Atomic bulk file-lock acquire (`paths[]`, `scope`, `base_hashes[]`); refuses stale bases unless `--force`; emits one atomic `lock_seq` event. |
| `/v1/repos/{repo}/locks/release` | `POST` | Releases lock(s) (or admin `--force` unlock incrementing `path_gen` + audit log); also `/locks/rebind` after restore. |
| `/v1/repos/{repo}/locks/stream` | `GET` | **SSE stream** (`Last-Event-ID: <incarnation>:<lock_seq>`); sends snapshot + incremental ring events + 30s heartbeats; triggers full resync on ring gap or incarnation bump. |
| `/v1/repos/{repo}/reviews/{cid}/events` | `POST` | Appends server-stamped `CommentAdded`, `ApprovalSet`, `ApprovalRevoked`, `ChangeAbandoned`; revoking approval transitively invalidates `ApprovalCarriedForward`. |
| `/v1/repos/{repo}/reviews/{cid}/interdiff` | `GET` | Computes in-memory 3-way tree/text rebased interdiff (`v(k-1)` vs `v(k)`), returning `ConflictedInterdiff` badge when base and change overlapped. |
| `/v1/repos/{repo}/land` | `POST` | Atomic fast-forward-only landing of approved conflict-free prefix `C1..Cm` onto current `main`; verifies current review heads, approvals, policy union/intersection, locks (preserving grants needed by `C_{m+1}..Ck`), and idempotency key. |
| `/v1/repos/{repo}/pins/acquire` & `/release` | `POST` | Creates/verifies/releases non-expiring device-owned `client_pins` (checking `backup-ack` manifest `journal_seq >= pin_seq` when backups are configured) and returns signed `RetentionReceipt`. |
| `/v1/admin/*` | `POST` | Admin-only endpoints for `backup`, `scrub`, `offboard`, `pins/list`, `reincarnate`, and `doctor`. |

### Unreal Engine MVP Plugin (`plugins/unreal-vcs/`, Phase 3)
* Implements Unreal's `ISourceControlProvider` interface in lightweight C++ talking over local IPC to `vcs` (zero duplicated crypto/LMDB inside Unreal!).
* **Operations mapped:**
  * `UpdateStatus` → reads local SSE-backed lock cache (badging `"Unknown"` if disconnected) + local watcher dirty set in `< 5 ms`.
  * `CheckOut` (on `.uasset` edit/save) → synchronous `vcs lock <paths...>` RPC (bulk OFPA acquire + stale-base check); if offline, shows clear modal warning and allows local offline edit.
  * `Revert` / `MarkForAdd` / `MarkForDelete` → maps cleanly to local `vcs restore` / `vcs track` / file delete.
  * `CheckIn` → `vcs submit --land` (auto-approve artist path) or `vcs submit` (stacked review path).

---

## 6. CLI Surface (`vcs` & `vcs-server`)

### Developer & Artist CLI (`vcs`)
* **Daily & Offline:** `vcs init`, `vcs clone <url?ca=sha256:...>`, `vcs status`, `vcs log`, `vcs diff`, `vcs new [--before|--after]`, `vcs describe`, `vcs undo`, `vcs op log`, `vcs offline prepare [--workspace|--stack|--undo-depth]`, `vcs offline status`.
* **Stacked Diffs & Review:** `vcs split`, `vcs squash`, `vcs absorb`, `vcs prev`, `vcs next`, `vcs edit <cid>`, `vcs restack`, `vcs submit [--land]`, `vcs review <cid>` (ephemeral sparse worktree), `vcs land [--restack]`, `vcs web-login`.
* **Worktrees & Conflicts:** `vcs workspace add/list/forget/update-stale`, `vcs sparse add/remove/list`, `vcs resolve <path>`, `vcs graft-recover`.
* **Locking & Maintenance:** `vcs lock <paths...>`, `vcs unlock <paths...> [--force]`, `vcs locks`, `vcs fsck [--rebuild-index|--replay-journal]`, `vcs gc`.

### Studio Server CLI (`vcs-server`)
* `vcs-server init` (first-run admin user, studio CA + pinned fingerprint, private repo creation)
* `vcs-server serve --config server.toml` (single binary: HTTP/2 RPC + SSE + sandboxed Web Review UI + background GC/scrub)
* `vcs-server backup --to <dir|s3://...>` / `vcs-server restore --from <manifest> --to <dir>`
* `vcs-server reincarnate` (bump incarnation after NAS/VM snapshot rollback, freeze GC, owner-rebind active locks)
* `vcs-server doctor` / `vcs-server scrub` / `vcs-server offboard <user>` / `vcs-server pins list` / `vcs-server recover --recheckpoint`

---

## 7. Sprint-by-Sprint Execution Roadmap (Phases 1–3)

Each sprint is ~1–2 weeks for 1–2 systems engineers and closes with executable tests before advancing:

### Phase 1 — Durable Local Core & Stack DAG (Sprints 1–3)
* **Sprint 1 (`vcs-core` + `vcs-chunk` + `vcs-format`):**
  * Build domain-separated BLAKE3, RFC 8949 canonical CBOR, frozen FastCDC Gear table + exact seam-reconciled parallel chunker, trial-Zstd gate, nonce-qualified self-framed Xorb writer/reader, and CRC32C Metadata Pack + Control Journal + dual-slot `commit.witness`.
  * **Gate:** Cross-check single-vs-parallel FastCDC golden vectors (empty, 512 B, 40 KiB, 1 MiB, constant-byte 50 MiB, random 200 MiB) + Xorb fuzzing (malformed offsets, RFC 8878 Zstd bombs).
* **Sprint 2 (`vcs-store` + `vcs-dag`):**
  * Build split `control.lmdb` (`control.clean` unclean-stop rebuild) + `index.lmdb` (`fsck --rebuild-index`), Prolly manifests (`level: u8`), `Tree`/`MergedTree`, hybrid text (`<= 4 MiB`) + binary conflict merge, `Commit`, `View`, `Operation`, 3-way View merge, and `shallow_op_frontier`.
  * **Gate:** Property tests for Prolly history-independence, 3-way View merge convergence (no resurrected deletions), and crash-injection DST across all 6 transition rows.
* **Sprint 3 (`vcs-cli` local stack commands + Local SATB GC):**
  * Wire `init`, `status`, `log`, `diff`, `new`, `describe`, `split`, `squash`, `absorb`, `prev`/`next`, `restack`, `undo`, plus short-txn local SATB GC (Young-Gen wholesale unlink + Old-Gen compaction + fixpoint barrier).
  * **Gate:** Concurrent local snapshot + GC DST proving zero lost commits and full index/control recovery after simulated power loss.

### Phase 2 — Zero-Copy Worktrees, Offline Prep & Watcher (Sprints 4–5)
* **Sprint 4 (`vcs-worktree` Materializer + Multi-Workspace + Conflicts):**
  * Implement APFS `clonefile` (w/ `mtime` reset), Linux `FICLONE`, Windows ReFS segmented `< 4 GiB` cloning (w/ source identity recheck), safe Tier 3 sparse copy, multi-workspace `state.db` + `update-stale`, guarded binary conflicts in `.vcs/conflicts/`, `vcs review` sparse checkouts, and cross-platform path security validator.
  * **Gate:** 10-worktree disk-usage & isolation benchmark on macOS/Linux/Windows + path-traversal/case-folding/NFC adversarial tests.
* **Sprint 5 (Watcher Daemon + `vcs offline prepare`):**
  * Implement OS watcher daemon (`FSEvents`/`inotify`/`USN`), `.vcs-sync-sentinel` barrier, generation-gated background chunking, racy-clean + destructive-checkout guard, `snapshot.max-new-file-size`, and `vcs offline prepare`/`status` + checkout preflight.
  * **Gate:** Watcher queue-overflow, concurrent-save, and missing-offline-chunk preflight tests; verify `< 50 ms` warm `status` on 100k-file repo.

### Phase 3 — Self-Hosted `vcs-server`, Native Locking, Stacked Reviews & Unreal MVP (Sprints 6–9)
* **Sprint 6 (`vcs-server` Core, Group-Commit Journal & Sync):**
  * Implement `vcs-server init`/`serve`/`doctor`, HTTP/2 + TLS 1.3 + pinned studio CA + Ed25519 auth, tentative-overlay group-commit Control Journal + `commit.witness`, `BeginUpload`/negotiate/verified Xorb upload/Closure Certificates/`CommitUpload`, `fetch/meta`, and `Reconstruct`.
  * **Gate:** Same-batch concurrency DST (double lock/land), unclean power-loss `control.lmdb` rebuild test, `MDB_MAP_FULL` post-journal-`fsync` recovery test, and 100 GiB binary upload/download benchmark.
* **Sprint 7 (Native Binary Locking, SSE Ring & Unreal MVP):**
  * Implement `locks` DBI (`path_gen`, `server_incarnation`), bulk OFPA acquire, stale-base check, tamper-proof policy evaluation (`lockable` union, `auto-approve` intersection, policy files never auto-approvable), `<incarnation>:<lock_seq>` SSE stream, and `plugins/unreal-vcs` MVP (`UpdateStatus`, `CheckOut`, `CheckIn`).
  * **Gate:** Force-unlock/reacquire/rename stale-push rejection, self-granted auto-approve rejection, offline `LockDenied` policy test, SSE disconnect/resync test, and live Unreal Engine `.uasset` edit test.
* **Sprint 8 (Stacked Reviews, Interdiffs, `vcs land` & Sandboxed Web UI):**
  * Implement `review_events` log, `vcs submit` linear stack topology, server-computed interdiffs + `ConflictedInterdiff` + transitive approval carry-forward/revocation, fast-forward `vcs land` + artist auto-approve, and sandboxed Web Review UI (`vcs web-login`, CSP sandbox origin, CSRF).
  * **Gate:** Obsolete-version landing race test (`v3` vs `v2`), concurrent approval revocation vs carry-forward test, and Web UI XSS sandbox test.
* **Sprint 9 (Backups, Rollback Detection, Eviction Pins & Server GC):**
  * Implement serialized single-boundary `vcs-server backup`, `restore` (fresh incarnation + GC freeze + owner lock rebind), `reincarnate`, `seq_chain_index` rollback detection + write-refusal latch, non-expiring `client_pins` + online-validated eviction (`backup-ack` >= `pin_seq`) + `vcs graft-recover`, `scrub`, `offboard`, and server SATB GC.
  * **Gate:** Full §7.2 DST suite passing (concurrent backup + compaction, ZFS rollback after divergent advance, offline eviction prevention, NTFS Tier 3 eviction budget).

### Phase 4 — Studio Scale & Extensions (Post-MVP Milestones)
1. **Hybrid S3/R2 Backend** (hard-gated conditional `If-None-Match` + `If-Match`, `remote_durable_seq` watermark, presigned GETs + startup drain, delayed trash, restore quarantine).
2. **Server-Brokered mTLS LAN Chunk Cache** (15m repo-scoped tokens, `FetchChunks` RPC, 50 ms hedged racing, disabled by default).
3. **Unity & Blender Lock Plugins + Out-of-Process Media Preview Worker** (textures, audio waveforms, 3D thumbnails keyed by file identity).
4. **Tier 1B Raw-Extent CAS (`.rawmeta`), Zstd Dictionaries, Opt-In Linux FUSE / NTFS ProjFS VFS, `vcs bundle`, Sandboxed WASM Preflate, and Git Bridge.**
