# Stacksave

[Studio evaluation and comparison](STUDIO_REPORT.md) · [Open the HTML report](STUDIO_REPORT.html)

An experimental offline-first version control system for small game teams. The Rust workspace builds a client named `vcs` and a single-repository studio hub named `vcs-server`. The [validation report](VALIDATION.md) separates tested behavior from open roadmap items. Use copies of projects while evaluating this build.

## Multi-agent coordination

[Set up coding and review agents](AGENT_WORKFLOWS.md) with independent workspaces, expiring identities, file intents and task-linked stacks. Check submitted work together with `vcs integration check TASK_A TASK_B` or build a disposable test tree. Review agents give advice. Humans approve and land. Use `vcs --json status` for scripts or `vcs mcp` for stdio tools. Upgrade the entire hub and all clients before enabling these roles. The studio comparison above describes the earlier frozen build.

## Programmer workflow and studio hosting

In Godot, check changed files under **Unassigned** and choose **Record layer…** to preview a new local layer. Use `vcs record "Tune speed" -- player.gd` to save one script while leaving other edits alone. [Create and review stacks](STACK_REVIEW.md) in the CLI or Godot. After a teammate updates a stack, choose **Since my previous review** in Godot or run `vcs review --stack TIP --since-last`. [Run three or more voters](STUDIO_CLUSTER.md) for quorum writes, replica reads and automatic leader election. [Scale binary storage separately](BINARY_STORAGE.md) for direct downloads, online expansion, [server retirement](BINARY_STORAGE.md#retire-a-storage-server-online) and automatic repair. The default pool requires two durable copies across at least three storage servers. Check membership with `vcs admin status`. The [disk replacement guide](STUDIO_CLUSTER.md#replace-a-permanently-lost-disk) covers recovery while the surviving pair stays online. See the [measured comparisons](COMPARISONS.md) for tested workloads and limitations.

New clients and hubs write incremental metadata journals. Back up before upgrading. Older binaries cannot safely read these journals. Deploy matching versions to all voters.

## Large studio simulation

See the [workload and measured results](STUDIO.md) for the generated Godot resources, terrain masters, 50,000 landed changes and 20 concurrent client workspaces. The generated hub lives outside version control and contains test credentials. Keep it local.

## History, migration and team workflows

Read the [studio guide](WORKFLOWS.md) before upgrading. It covers storage compatibility, shared build labels, offline restore, local branches, stack reordering, review checks and Git migration. Older clients cannot read newly paged trees or DLT2 journal entries. Upgrade all clients sharing a checkout before recording layers.

## Godot dock and selective submission

See the [Godot walkthrough](plugins/godot/README.md) for the playable dock demo, changelists, hunk selection, shelves, resource comparison and locks. Creating or staging a changelist switches that workspace to explicit submission. Choose `submit --only NAME` for one selection on an empty stack, `submit --stack` for saved layers, or `submit --all` to snapshot everything once selections are cleared. Approval requires reviewing the current revision locally.

## Try the game and its stack

Build with current stable Rust (1.89 or newer for the server), a C/C++ toolchain, CMake and the Protocol Buffers compiler (protoc on PATH or set PROTOC to the executable). The client runs in the project root or takes `-C PATH`. The hub is optional for local work.

```sh
cargo build --locked --release --bins --examples
export PATH="$PWD/target/release:$PATH"
vcs -C generated/BeaconDrift log
vcs -C generated/BeaconDrift diff
vcs -C generated/BeaconDrift prev
vcs -C generated/BeaconDrift diff
vcs -C generated/BeaconDrift next
```

The generated checkout is local and ignored by Git. Open its `project.godot` in Godot 4. Fly with the arrow keys, collect twelve lights before the timer runs out and press Enter to restart. The first change imports the game and four layered terrain source maps. The second paints a lagoon into one map. The third adjusts flight speed. The TIFFs are authoring sources excluded from Godot import by `.gdignore`. The runtime loads a PNG and stereo PCM WAV.

To create another checkout, choose a fresh path. Set `GODOT` to the executable to import and smoke-test the game alongside the storage and network tests.

```sh
python3 -m venv target/fixture-env
target/fixture-env/bin/pip install -r tools/fixture-requirements.txt
PYTHON=target/fixture-env/bin/python GODOT=/path/to/Godot tools/large_check.sh generated/SecondDemo
```

A standalone generator is available with `python tools/game.py DEST --tiles 4` in that environment. Each extra tile adds about 256 MiB. Run `python tools/seed_game.py DEST` once on the new project to create its history. Allow at least 20 GiB of free space for the full default integration tests including temporary stores, backups and clones.

## Start a local project

```sh
mkdir example && cd example
vcs init
echo 'speed = 310' > player.txt
vcs describe 'Add player'
vcs new 'Tune movement'
echo 'speed = 340' > player.txt
vcs snapshot
vcs stack log
vcs diff
```

`describe` captures the current files and updates the description. `new` snapshots before creating a child. `status` reports unsaved changes relative to the current snapshot. `diff` compares the working copy to its parent. The scanner skips .vcs, .git, .godot and watcher internals. Other untracked regular files are included. Review `status` before sharing. Explicitly opt into new assets larger than 64 MiB with `track PATH` or `track .`.

| Goal | Commands |
| --- | --- |
| Edit history | `prev`, `next`, `edit CHANGE_ID`, `new --before`, `split PATH...`, `squash`, `absorb`. Split and absorb operate on entire files. |
| Recover | `op log`, `undo`, `restore PATH`. Restore replaces the working file with the saved copy. For conflicts inspect .vcs/conflicts, edit the desired file and run `resolve PATH`. |
| Multiple checkouts | From the primary workspace use `workspace add ../art`, `workspace list`, `workspace update-stale ../art`, `workspace forget ../art`. Each linked workspace keeps its own stack and undo state. The canonical cache and immutable chunks are shared. |
| Limit checkout | `sparse add art`, `sparse remove art`, `sparse list`. An empty list means all files. |
| Work disconnected | `offline prepare --workspace`, `offline prepare --stack --undo-depth 5`, `offline status`. The last preparation replaces the previous selection. |
| Inspect storage | `fsck`, `fsck --rebuild-index`, `gc`. Use `checkpoint` to compact journal and metadata after a backup. |
| Accelerate warm status | Run `vcs watch` in a separate terminal at the primary checkout. Status falls back to scanning if the sentinel handshake fails. |

## Self-host a test studio

Run the server from a separate terminal. Use a new directory outside the checkout. The initial account is admin. The example adds a user offline. For a running hub use the [enrollment commands](STUDIO_CLUSTER.md#connect-and-manage-access).

```sh
vcs-server init "$HOME/stack-test"
vcs-server add-user "$HOME/stack-test" artist
vcs-server serve "$HOME/stack-test" 127.0.0.1:7443
```

This creates a self-signed TLS identity and separate Ed25519 signing keys. Give each person only their own secret and an authenticated copy of the public certificate. Keep private keys outside versioned directories. Run these commands from the example project to connect.

```sh
export STACK_CA="$HOME/stack-test/cert.pem"
export STACK_USER=admin
export STACK_KEY="$HOME/stack-test/admin.secret"
vcs remote https://127.0.0.1:7443
vcs submit
vcs log
```

Use a second directory and the artist identity for review. Use the IDs from the submitter's log, starting with the bottom change.

```sh
export STACK_USER=artist
export STACK_KEY="$HOME/stack-test/artist.secret"
mkdir ../reviewer && cd ../reviewer
vcs clone https://127.0.0.1:7443
vcs review CHANGE_ID
vcs comment CHANGE_ID 'Looks good'
vcs approve CHANGE_ID
vcs web-login
```

The review command produces a standalone escaped HTML report and accepts an optional fresh checkout path. Web login prints a single-use URL valid for 90 seconds. The browser must trust the studio certificate. The web queue is read-only. Use the CLI to approve, revoke, comment or abandon. The submitter can run `vcs land 1` for the bottom approved change or `vcs land` for the full approved stack. When main advances, use `vcs restack`, resolve conflicts and resubmit.

Locks are acquired atomically with `vcs lock PATH...` and released with `vcs unlock PATH...`. Read current ownership with `vcs locks`. PSD, Blend, UAsset and UMap files require locks by default. In a root .stackpolicy file add one rule per line such as `lock tiff` or `auto png`. Auto-approval must already be allowed on the parent and remain allowed on the result. The policy itself requires review. Offline saves are possible. A lock-required submission needs a current grant.

## Backups and eviction

- With the hub running, `vcs admin backup` writes a complete local snapshot under the hub's backups directory. Copy verified backups to independent storage. They contain the TLS private key. Keep user signing keys separately.
- For offline maintenance use `vcs-server backup HUB NEW_BACKUP`, `vcs-server doctor HUB` and `vcs-server restore NEW_HUB BACKUP`. Restore creates a fresh incarnation and freezes GC. After inspecting the restored state, run `vcs-server recover NEW_HUB`. Reconcile clients with `vcs graft-recover URL` and reacquire held grants using `vcs rebind PATH...`. Graft recovery requires local availability and refuses unresolved promises.
- A sparse clone uses `vcs clone URL --sparse PATH...`. On a full checkout run `vcs pin`, request a new hub backup, restrict the checkout and run `vcs evict PIN_ID`. Only backed, online-validated, unprotected chunks are eligible. `vcs unpin PIN_ID` rehydrates outstanding data before releasing the pin.
- Read the [architecture](vcs-architecture-plan.md), [roadmap](technical-implementation-plan.md) and [current test coverage](VALIDATION.md) before evaluating this on a shared project.
