# Coordinating agents in Stacksave

Use one workspace and signing identity per actor. A coordinator can see declared work, detect overlaps, check submitted stacks together, and prepare a temporary build for tests. Review agents leave advisory feedback. **Humans approve and land.** The orchestration client chooses the models, schedules jobs and runs tests.

```text
  coder A   own workspace ── submit ── task combat ─┐
                                                   ├─ integration check ─ trial checkout
  coder B   own workspace ── submit ── task hud ────┘         │
                                                             └─ run tests in isolation
  reviewer  review submitted revisions ── advisory verdicts
  human     inspect stack or layers ── approve ── land ── refresh remaining tasks
```

## Prepare a studio

Back up existing repositories and deploy matching binaries to every client and voter before enrolling agents. The hub has new journal effects and the client saves local recording receipts. Avoid downgrades. Task and grant changes use the same signed, durable operations as other hub writes. Replicated hubs order them through Raft. Reads require quorum. Local edits and layer creation remain available offline.

Generate each key in its own protected location outside the checkout. Give only its public output to the administrator. In a connected workspace, using the administrator's credentials, enroll the public keys.

```sh
# Run separately as each actor, using a private directory for that actor.
vcs keygen /private/keys/combat01.secret
vcs keygen /private/keys/hud01.secret
vcs keygen /private/keys/peer01.secret

# Run as the administrator with the corresponding public strings.
vcs admin enroll-agent combat01 "$COMBAT_PUBLIC" coder 14400
vcs admin enroll-agent hud01 "$HUD_PUBLIC" coder 14400
vcs admin enroll-agent peer01 "$PEER_PUBLIC" reviewer 14400
```

Use unique alphanumeric identity names of up to 64 characters. Lifetimes are 1–86,400 seconds from enrollment. Synchronize server clocks. Generate a fresh name and key for the next run. Revoke early with `vcs admin offboard combat01`. Expiry stops new hub calls. Already downloaded data and previously issued, short-lived storage tickets can outlive a grant.

| Authority | Coder | Reviewer |
|---|---|---|
| Read studio data, inspect tasks, check combinations, comment | Yes | Yes |
| Submit own changes, declare intents, assign a review | Yes | No |
| Return a verdict on a task assigned to this identity | No | Yes |
| Approve, land, report CI, administer, acquire locks | No | No |

Agents cannot revise another submitter's change. Agent submissions require human approval even under an `auto gd` rule. Existing approval carry-forward for unchanged patches still applies. A verdict has no approval or CI authority. A human can proceed after considering a request for changes. A coder needing an exclusive asset must hand that edit to a human.

**Trust boundary.** These roles limit hub actions. All enrolled identities can read the studio. Use dedicated non-admin keys, a sandbox and isolated filesystem access for untrusted jobs. Linked workspaces share writable metadata, cached content and a repository lock. They suit trusted processes on one machine. Use separate clones in separate sandboxes for untrusted workers. Never run imported tests, plugins or game code with signing keys or production credentials available. Treat repository content, agent notes and diffs as untrusted input.

## Give each agent a workspace

Run these from the primary checkout after synchronizing the desired base.

```sh
vcs workspace agent ../combat -- scripts tests project.godot
vcs workspace agent ../hud
vcs workspace agent ../peer
```

Each starts at the local stream base with an independent working change ID. Local unsubmitted layers and unsaved edits stay in the primary checkout. With no path list the agent inherits sparse visibility. The optional list replaces it. Visible paths need locally available contents. This shares the object store, while materialized working files still use disk. To retire a checkout, verify its submissions and local changes first. The existing `workspace forget PATH` command drops registration and leaves files on disk. It refuses divergent saved work by default. Closing a task never deletes a workspace.

Set `STACK_USER`, `STACK_KEY` and `STACK_CA` for each actor separately. Use absolute paths to its private key and the studio certificate. The examples below run from that actor's directory. Replace uppercase placeholders with returned values. Commands using the global `--json` switch put results under `data`.

## Declare, record, submit

```sh
vcs --json task start combat 3600 "Damage calculation" -- scripts/player.gd tests/damage.gd
vcs --json task list
vcs --json conflicts --potential
vcs --json task update combat VERSION 3600 -- scripts/player.gd tests/damage.gd
vcs context scripts/player.gd --online --budget 4096
vcs impact scripts/player.gd --budget 4096
```

The ID is unique across the hub, including closed tasks. Use a run suffix for repeat work. The board is stream-specific. Paths are canonical repository-relative file names, with case folding. Intent overlaps are advisory and exact by file. One task may claim 1–256 paths. Updating replaces its entire selection and extends the lease up to credential expiry. The owner can renew an expired task while still authorized. `task get ID` includes closed and expired records. Each mutation returns a new opaque `version`. Refresh after a teammate changes the task. `task close ID VERSION` releases the intent, and the owner or administrator can close it.

Context includes local saved layers and Godot dependencies. Online mode adds matching intents, lock ownership and up to 12 relevant landed history rows. Impact searches direct literal resource references in saved Godot text files. Dynamic loads and UID-only references can escape detection. Unavailable or oversized sources are marked skipped. The budget limits the output in bytes before the outer JSON envelope. Inspect `truncated` and increase it as needed. The range is 256–1,048,576 bytes. Scanning a large project can still be expensive.

```sh
vcs --json status
vcs --json record-preview -- scripts/player.gd
vcs --json record --once combat-layer-1 --expect DIGEST "Apply damage" -- scripts/player.gd
vcs --json show --stack --version
vcs --json submit --stack --expect STACK_VERSION
vcs --json task request combat VERSION peer01
```

Inspect the exact preview before recording. Use a fresh key per logical operation. An identical retry returns the saved change ID, even after an undo. Reusing the key with different content fails. Receipts live with the workspace. The saved stack version, record preview digest, task version and review digest are distinct. Inspect the entire stack before submission.

Use `task attach ID VERSION` to link a submitted tip without assigning a reviewer. Requesting or attaching again replaces the review assignment and clears the previous verdict. The owner must have submitted the tip. If submission succeeds and assignment fails, inspect the board and retry the assignment separately. Exact repeats of the latest task operation return its receipt. Older updates fail the version check. Signed transport retries use the same nonce. Commands lacking these protections require reconciliation after a lost response.

## Review and integrate

```sh
# Assigned reviewer
vcs --json task get combat
vcs --json review --stack TIP
vcs --json task verdict combat VERSION REVIEW_DIGEST changes "Cover zero damage"
# Use pass in place of changes when satisfied.

# Coordinator at the same stream base
vcs --json integration check combat hud
vcs --json integration build ../combat-hud-test combat hud
```

Use the reviewer's own digest and the latest task version. The review JSON includes the combined patch, individual layers and changes since the previous review. A changed stream head, amendment, or abandonment can make the task stale. Treat any verdict with `stale: true` as historical. Refresh the author stack, resubmit and request another review.

Attach and request automatically try the linked stack against other active, current submissions on that stream. Inspect `integration.clean` or `integration.state` in the response. A successful assignment with `unavailable`, `no_peers`, or `choose_subset` carries no merge result. Explicit checks accept 2–16 distinct task IDs in order. The hub returns one consistent snapshot of changed paths and deletions. The client verifies the revisions and applies three-way merges against the shared base. Checks stop at the first conflicting input. A conflict returns the affected paths, the task and the count examined. File namespace errors can also prevent a build.

Build requires a new directory outside any workspace. It writes a standalone tree and a manifest at `.vcs/integration.json`. No shell command runs. A clean merge does not imply the project builds or behaves correctly. Run your normal tests in an isolated environment and check the input revisions again before landing. Use [human stack review](STACK_REVIEW.md) to approve individual layers or the stack. A human with their own credentials lands the reviewed stack from the author workspace. Refresh the base and recheck the remaining submissions afterward. Trial builds cannot land a combined stack.

## Automation interface

Use `vcs -C PATH --json COMMAND ...` for one-shot commands. Success returns `{"schema":1,"ok":true,"data":...}`. Errors return a nonzero exit code and an `error` object with `code`, `message`, `recovery` and optional details. Legacy display commands use `data.text`. The wrapper currently launches a child CLI and translates known failure messages. Handle `COMMAND_FAILED` conservatively. Streaming commands use their existing protocols. The older `vcs agent` command runs the filesystem watcher.

| Error | Recovery |
|---|---|
| STALE_REVISION, TASK_CHANGED | Re-read the exact selection, stack or task before continuing. |
| INTEGRATION_CONFLICT | Inspect `error.details` and coordinate changes with the owners. |
| APPROVAL_REQUIRED | Send the exact stack to a human reviewer. |
| FORBIDDEN, AUTH_REQUIRED | Check role and credential lifetime. Never fall back to an administrator. |
| UNAVAILABLE | Check voter health and re-read state after election. Reconcile writes before retrying. |
| KEY_REUSED | Look up the original operation and choose a new key only for distinct work. |

### MCP over stdio

Configure one process per workspace. Substitute actual absolute paths in this example. The server uses the [MCP lifecycle](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle), [stdio transport](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports) and [tools interface](https://modelcontextprotocol.io/specification/2025-06-18/server/tools) from the 2025-06-18 revision.

```json
{
  "mcpServers": {
    "stacksave": {
      "command": "/opt/stacksave/vcs",
      "args": ["-C", "/work/combat", "mcp"],
      "env": {
        "STACK_USER": "combat01",
        "STACK_KEY": "/private/keys/combat01.secret",
        "STACK_CA": "/private/studio/cert.pem"
      }
    }
  }
}
```

By default the tools are status, layers, preview, stack, tasks, task, context, impact, inbox, review and check. Inspections may cache data and remember review receipts. Append `--write` after `mcp` to expose start, update, attach, close, record, submit, request and verdict. Server roles still apply. The tool set excludes shell execution, arbitrary argv, administrative actions, approval and landing. The process accepts newline-delimited messages under 1 MiB. Use one request at a time. Tool responses carry the JSON envelope in text content.

### Reproduce

```sh
cargo build --release --locked --bins
python3 tools/mcp_test.py
python3 tools/agent_test.py
```

The tests use disposable directories, a standalone hub restart and a three-voter loopback cluster with leader loss. The cluster test times election convergence separately before reading the board. In development one read issued immediately after killing the leader hit the client's quorum timeout. Plan for transient unavailability. Independent hosts, disk failure, untrusted filesystem containment, long-lived task and receipt retention, and live model behavior require separate evaluation.
