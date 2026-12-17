# Studio workflows

This build reads earlier Stacksave snapshots. On the next write it can store commit trees as references to immutable metadata pages. **Back up the full repository and upgrade the CLI and hub together before writing.** Large saved trees can now mix loose files with directory references on the same page. Older binaries may fail to open these pages. Upgrade every client sharing local metadata, including the Godot dock executable. Reopen pending stack reviews after upgrading the hub to refresh their approval receipts. Retain the entire meta directory with the journal. A standalone copy of the latest control pack is insufficient.

## Small local edits

The local recorder can include up to 64 KiB of new chunk data in a `DLT2` journal frame. The journal and witness are synced before acknowledgement. File identities, chunk boundaries and network formats are unchanged. Regular snapshots, uploads and maintenance commands consolidate those chunks into ordinary immutable packs before use. The next full snapshot ends the active suffix. A checkpoint after a backup removes superseded journal records. This trades additional journal space and replay work for fewer independent disk flushes during editing.

Keep the whole repository together. In particular, copying just the pack directories misses recent script changes. Upgrade every tool opening the same local repository before recording. Older readers cannot interpret these frames.

## Find a working build

On a connected checkout, create an immutable label after landing. The hub checks that the local base is current. Anyone with studio write access can create a label.

```sh
vcs label playtest-07
vcs labels
vcs history art/hero.png
vcs fetch-revision playtest-07
vcs restore art/hero.png --from playtest-07
```

History lists landed revisions newest first. Omit the path for all revisions. Fetch accepts a label or the exact landed commit hash. It hydrates the entire revision, including files outside a sparse checkout. The saved local tag keeps those bytes available after disconnecting or running GC. Restore replaces one visible path and prints a backup shelf name. Apply that shelf with `vcs unshelve NAME` to get back the previous contents. Restore requires the source path to exist at that revision. For one file, use `vcs fetch-file playtest-07 art/hero.png ../hero-old.png` with a fresh destination. Remote history follows a move backwards when exactly one removed and one added file share the same content. Copies, ambiguous moves and simultaneous edits can break the chain.

## Branch locally and move changes

```sh
vcs tag before-tuning
vcs branch prototype
vcs new 'Try a faster dodge'
# Edit and save a file.
vcs snapshot
vcs history --local
vcs switch default
vcs cherry-pick COMMIT_HASH
vcs undo
vcs redo
vcs revert COMMIT_HASH
```

A branch copies the visible stack through the active layer and assigns fresh review identities to the editable layers. Switching requires a clean checkout and no staged selection. Branches have separate undo logs. Switching clears redo. Tags and local shelves are shared within the workspace. Tags reference saved contents only. Picking or reverting needs the source and parent locally. Resolve conflicts with the existing resolve workflow. Local branches remember their active remote stream. The history model remains single-parent.

`vcs layers` prints JSON with stable change IDs and immutable revision hashes. `vcs show CHANGE` prints a saved layer's diff. `vcs reorder CHANGE 1` moves it immediately above main and rebases descendants. The operation rejects conflicts and any change to the final tree. The selected layer stays selected. Use the **Stack** button in Godot to inspect, edit or move layers. Clean or shelve loose work first.

## Work together on a release

Use a clean, synchronized main checkout. A new stream starts with the current main history and labels. Each stream can advance separately. Locks and shared shelves remain studio-wide.

```sh
vcs stream create release
vcs stream list
vcs stream switch release
# Stage, review and land here.
vcs stream switch main
```

Switching downloads the target head and requires an empty editable layer, clean files and no staged selections. Each stream has its own undo log. A stream does not automatically merge changes from main. Review identifiers are bound to their original stream.

For a handoff, stage files in a named group and run `vcs shelve Paint` followed by `vcs share Paint`. The shared copy is immutable. Another user can run `vcs shelves`, `vcs receive artist/Paint Incoming` and `vcs unshelve Incoming`. Use a new name to share a revision. Keep private work local.

## Godot scenes and resources

Run `vcs dependencies res://room.tscn` on a saved snapshot to list its dependencies. `vcs focus room.tscn` replaces the sparse selection with that set. Start from a clean, hydrated workspace. The scanner follows literal res:// paths in project settings, scripts, scenes, resources, imports and shader text. Dynamic paths, UID-only links and binary resources may need explicit sparse additions. It skips generated .godot files.

Whole-file staging includes changed .import and .uid companions. Move or unstage the asset to move or unstage those companions. Hunk selection remains explicit. Scene and resource merges accept independent single-line property edits in matching, ordered sections. Divergent values, reordered nodes and unsupported syntax require manual resolution.

## Workspace safety

- On interrupted stack checkout or shelf application the next ordinary CLI command checks a durable intent. An unpublished operation rolls back from independent preimages. Published operations retain the new files. If a file matches neither side, recovery stops and identifies the backup location. Preserve the new edit before resolving the mismatch. This is recovery across commands, not an instantaneous multi-file swap for other processes.
- A root `.vcsignore` accepts one glob per line. A trailing slash matches directories, a leading slash anchors at the root, `!` includes a match again and `#` starts a comment. The last match wins. Existing versioned files and explicitly tracked files stay visible. Explicit staging can include ignored files. Symlinks remain unsupported.
- Unix executable status is stored in the tree. Other permission bits, owners, special files and ACLs are outside the format.
- File scan, stage, restore, checkout and server upload verification stream large content. Chunk manifests still grow with file size. The hub preauthorizes and leases downloads under its mutex, then reads packs outside it. Submissions transfer each layer’s changed paths and deletions in parts up to 8 MiB. Landing references reviewed revisions. Pull uses a delta when the hub knows the base. Review previews request changed files. Clones, CI checkouts, stream switches and unknown-base pulls can still transfer a full tree. Ordinary hub writes journal replayable edits. Checkpoints and standalone maintenance can still serialize the full state.
- Run `vcs agent` in the primary checkout for incremental status and pending queries. The Godot dock starts it automatically. Snapshots still enumerate files. Unix scans reuse unchanged content based on file identity, size and high-resolution timestamps. Use `vcs fsck --deep` to rebuild this cache and report workspace differences. The checkout preflight estimates space for new files, missing cache entries and rollback copies plus a 16 MiB reserve. Other writers can consume free space after the check.
- After a backup, run `vcs checkpoint` locally or `vcs-server checkpoint HUB` with the hub stopped. This replaces the journal with a witnessed checkpoint and removes unreachable metadata packs. Retained history, reviews and undo entries remain reachable. Run chunk GC separately. Older binaries cannot open a checkpointed journal.

## Review and CI

See [the stack review walkthrough](STACK_REVIEW.md) for the inbox, combined and per-layer patches, and exact-revision approvals.

After `vcs review CHANGE`, use `vcs comment CHANGE --line player.gd 42 'Check this speed'` to attach a path and line reference to the reviewed version. The server records the original file identity and line content. Reports relocate an unchanged, unique line after insertions or deletions and can follow an exact rename. Missing or ambiguous matches appear as outdated. Approval still requires reviewing the current revision.

The reserved hub username `ci` can read revisions and report check results. Create it with `vcs-server add-user HUB_DIR ci` while the server is stopped. Configure its own checkout and signing key. A studio can require a check by placing `require ci` on its own line in .stackpolicy. A pass is needed for the change enabling the policy and for a change disabling it.

```sh
revision=$(vcs ci checkout "$change" "$fresh_directory")
# Run the studio's checks in an isolated runner without the signing key.
vcs ci report "$change" "$revision" pass 'Godot tests passed'
```

Use fail for a failed build. The latest result for the exact revision wins. The hub rejects reports against outdated revisions. The runner must schedule and execute its own checks. No webhook service is included.

## Local Git migration

```sh
python3 tools/git_bridge.py import ../git-project ../new-stacksave
python3 tools/git_bridge.py export ../new-stacksave ../export.git
git clone ../export.git ../inspect
```

Use fresh destinations. Import reads HEAD's first-parent snapshots, including deletions, with one local tag per original Git commit. It verifies and expands standard pointers from the local Git LFS cache. Missing objects stop import. Export writes the saved base and current stack to a new bare Git repository with ordinary blobs. It excludes uncommitted edits, other branches and older landed history. It preserves messages and file contents but does not preserve original authorship, commit IDs, merge topology or LFS pointers. Symlinks, submodules and reserved paths stop import. This bridge favors small histories. It walks each snapshot and uses a temporary directory for export.
