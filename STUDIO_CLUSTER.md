# Stacksave studio clusters

Use separate disks and failure domains for each voter. By default each holds the full repository. An optional [storage pool](BINARY_STORAGE.md) replicates asset packs independently. Keep the [single-server setup](README.md) for solo use. The cluster is experimental. Test with a disposable project and keep independent backups.

## Choose the number of voters

Create a group with any odd number of distinct addresses starting at three. Three voters need two for quorum. Five need three and can keep serving after two outages. Use all addresses in the client remote. The examples below use three. For five, append two addresses to the bootstrap command and distribute all five directories. The number of slots is fixed at bootstrap. [Add storage servers online](BINARY_STORAGE.md#add-storage-while-the-studio-is-working) without changing voter membership. Upgrade all voters together before using this command. Older versions cannot replay the new private storage entries. Before upgrading a pooled cluster, verify its references and keep an independent backup. The first open upgrades the pooled voter database to version 2 and seeds its inventory from the existing local references. Subsequent pack names commit with the Raft application cursor. Do not downgrade.

Check the reported quorum and voter IDs with `vcs admin status`. Replace one failed disk at a time with a healthy majority. Each new ID advances by the original group size in the same address slot. For example, voter 4 in a five-voter cluster becomes 9. While one slot is vacant, three of the four remaining voters are still required. Confirm convergence before starting a second replacement.

## Deploy

Build the same revision on all three machines with Rust 1.89 or newer, CMake, a C/C++ compiler and protoc. Use a new, private directory outside a checkout. The following example uses three resolvable DNS names. Substitute addresses that both clients and voters can reach. A local trial can use 127.0.0.1 with three different ports.

```sh
vcs-server init seed
vcs-server cluster-init seed studio studio-a:7443 studio-b:7443 studio-c:7443
```

An existing stopped, healthy hub can replace the newly initialized seed. Stop writers first. Protect the seed as an offline archive. **Never serve the seed alongside the cluster.** They share repository identity. Keep the seed's user secrets with their owners. The bootstrap copies server signing material, repository metadata and asset packs. It prints the remote URL and writes a certificate covering the chosen hosts.

Move each complete node directory to its assigned host before starting any of them. Start exactly one instance of each voter. Do not share a writable volume or duplicate a voter identity. Restrict access to the directories, the internal peer route and status route. The group shares a TLS key and peer secret. Compromise of a voter compromises the group.

```sh
# On studio-a, then the corresponding directory on each other host
vcs-server serve /srv/stacksave/node1
```

The default bind address comes from the node configuration. A separate local bind address can follow the directory. Preserve the advertised port and peer reachability. Check each member with the bootstrap certificate.

```sh
curl --cacert studio/cert.pem https://studio-a:7443/cluster/status
```

A healthy idle group reports three distinct node numbers, the same nonzero leader and the same applied index. Status reports a local observation. A successful authenticated read also requires a quorum.

## Connect and manage access

Give each client the new public certificate and the entire comma-separated remote. A client using just one URL loses failover. Each CLI process chooses an initial member and retries the same signed request across members. Reads can run on any voter after a quorum read barrier. The leader orders writes. A majority persists each log entry before the leader acknowledges local application. Adding voters does not multiply write throughput.

```sh
export STACK_CA=/absolute/path/to/studio/cert.pem
export STACK_USER=admin STACK_KEY=/absolute/path/to/seed/admin.secret
mkdir game && cd game
vcs clone https://studio-a:7443,https://studio-b:7443,https://studio-c:7443
vcs locks
```

For a new user, have the user run `vcs keygen /private/path/alex.secret` outside the checkout and share only the printed public key. The administrator runs `vcs admin enroll alex PUBLIC_KEY`. The user sets STACK_USER to alex and STACK_KEY to their secret path before cloning. The reserved ci identity has restricted permissions. Use `vcs admin offboard alex` to remove access and release locks. That username is retired to prevent old approvals from being reassigned. Local files already downloaded remain available offline.

## Concurrent review activity

Upgrade all voters together with the cluster stopped. Older servers cannot replay grouped events or voter changes. Do not downgrade a reconfigured cluster. Keep a verified independent backup before upgrading.

The leader groups up to 32 pending review events of at most 256 KiB each. It closes the group before checking quorum, validates each signature against committed state and removes identical retries. Each accepted event gets its own replay receipt. They share a Raft entry, journal sequence and durability boundary. Replies wait for local application after majority commit. Other writes, including whole-stack approvals, retain separate turns. Adding voters does not distribute write authority.

## Replace a permanently lost disk

Use this procedure when **one voter has permanently lost its disk** and both survivors are healthy. For a stopped process with an intact disk, restart that original process. This procedure keeps the same three transport addresses, repository identity, user grants, TLS certificate and client remotes. A replacement receives a new voter ID. The two surviving members continue serving reads and writes, but both are required until the replacement catches up.

1. Permanently isolate the failed machine and its disk. Disable service restarts and ensure the old process cannot reconnect. The command probes the address and refuses a responding server. A network timeout cannot prove physical isolation. If credentials may be compromised, recover into a separately secured group instead.
2. From a connected admin checkout run `vcs admin status` or `vcs admin status --json`. The command queries each configured endpoint, then performs a signed quorum read. Require agreement between the survivors. The members array follows the original cluster-init address order. The missing voter ID can exceed three. A zero denotes a vacant position. Keep a separate verified backup.
3. Provide free space on the elected leader for the repository, its Raft database, rebuilt indexes and additional writes during copying. For example, if voter 2 was lost, run the following command.

```sh
vcs admin replace-voter 2 --fenced
```

4. The command reports the donor endpoint on stderr and prints a directory under its `replacements` folder on stdout. **Move this directory exactly once** to the replacement disk using a private, integrity-checked transfer. It contains server credentials. Keep the new service stopped until transfer and verification finish. Never start a partial directory, a duplicate or a previously used image. Restrict access to the service account. The replacement must take over the original network address.
5. On the new host substitute the actual directory, then verify and start it.

```sh
vcs-server doctor /srv/stacksave/replacement
vcs-server serve /srv/stacksave/replacement
```

6. Run `vcs admin status` from the admin checkout. At idle, require three distinct live voter IDs, matching membership, leader and applied indexes, and a successful quorum read. Check a known file directly against the replacement. With the original voter 2 replaced once, its address now runs voter 5. Use its current ID in any future replacement.

### Interrupted recovery

- If status shows `retiring=2` in the endpoint JSON, the two-member configuration is durable. Fix the fault and repeat the same command with ID 2. Both survivors must remain available. Staging failures leave directories marked `STAGING`. They cannot serve. Account for their disk usage before retrying.
- If status shows the new ID, admission committed. Look for the completed directory on the donor. If it is missing or unusable, permanently fence that new ID too and replace it by its current ID. Never remove a staging marker manually or restore a previous voter database over the replacement.
- With fewer than two intact voters, this command cannot recover quorum. Restore an original survivor or follow the independent backup recovery procedure after fencing every old member. An older backup can lose later changes.

### What the cluster persists

Raft first commits removal of the fenced member. The pair then confirms quorum. The leader captures the journal boundary and pins a SQLite read transaction at the corresponding applied index. The bulk copy, pack verification and index rebuild run outside the writer lock. The new database retains the applied log prefix and pack references. It discards uncommitted entries and starts the fresh voter with no recorded vote. Admission uses a second Raft configuration change. The new member starts from the two-member snapshot and replays admission and later writes. Every membership change and its applied cursor share one SQLite transaction. Doctor checks the stored membership against the log.

## Failure and recovery

- **One process stops.** The other two elect a leader if needed. Clients configured with all endpoints retry. Restart the missing process with its original directory and identity. Compare applied indexes after catch-up. Verify a known label and file from each endpoint.
- **Two processes stop.** Shared reads and writes require a majority. Local recording, diff and undo still work on available files. Restore an original voter. Never force a minority to publish or delete a voter database to bypass quorum.
- **Backup.** Run `vcs admin backup`. The responding server prints its local snapshot path under its backups directory. The snapshot captures a single applied journal boundary, verified immutable packs and server secrets. It excludes voter state and client signing secrets. Move a complete copy off that machine and protect it. For a backup on a specific member use a dedicated admin checkout connected to only its URL. A timed-out backup may leave a snapshot on that member.
- **Eviction.** Pin the current revision before backing up. When you evict, a reachable voter must have a completed local backup covering the pin. The client checks the other configured endpoints if the first voter lacks one. Keep the local snapshot in place as well as the off-machine copy.
- **Capacity.** Retain all applied metadata entries and raw upload parts since bootstrap. An applied binary log entry references its local immutable pack or a pooled pack index. SQLite can reuse freed pages but its file may stay large. Cluster GC and checkpoint rotation are disabled. Monitor each disk, including WAL and backups. Plan a maintenance window to rebootstrap before space runs out.

The normal three-voter configuration tolerates one unavailable voter. The tests cover process deaths on loopback, [simulated peer partitions](STUDIO_REPORT.md#a-live-leader-behind-a-network-partition), replica catch-up, minority refusal, live disk replacement and restore. They do not establish cross-site performance, power-loss tolerance on your hardware, rolling upgrades or automatic replacement after disk loss.
