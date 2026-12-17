# Scaling asset storage

Choose a storage pool when creating a cluster if large assets dominate disk usage or downloads. The simpler [voter-only setup](STUDIO_CLUSTER.md) keeps everything on the voters. Single-server hosting and offline recording still work.

## Size the two groups separately

| Group | Example | Failure behavior |
|---|---|---|
| Metadata | 5 voters | 3 must agree to commit a write |
| Assets | 3 storage servers, 2 copies per pack | Any 2 can accept a new pack. A read needs 1 intact copy of that particular pack. |

The default requires two durable acknowledgements and at least three configured servers. Preferred pairs vary by pack, so every server can store data and take over for a failed peer. Use separate failure domains for every storage endpoint. With two copies, repair promptly after one loss. To tolerate two simultaneous storage failures and keep writing, choose at least three copies across five servers. A larger metadata group alone does nothing for asset durability.

```text
Submit ──► leader ──► ranked storage servers verify and persist pack
              │                       │
              ◄──── required acknowledgements
              │
              └─────► voters commit pack reference and chunk offsets

Pull ────► voter authorizes checkout ───► short-lived read tickets
Client ──► storage server ──► verified bytes, retry another copy on failure
```

The leader ranks endpoints per pack digest and address using rendezvous hashing. It uploads to the requested number in parallel and tries alternate servers on failure. After the first confirmation, if another confirmation takes more than 250 ms, the leader can start one extra upload to a spare. It counts only successful writes from distinct eligible endpoints. It returns at the configured copy count and cancels outstanding requests. A server that already received the body can still finish writing an extra copy. If no server has confirmed yet, the normal request timeout applies.

The metadata writer lock stays available during those transfers. A failed submit can leave unreferenced bytes. Inline content, upload parts, local metadata packs and history still consume voter disk. The leader remains on the upload path.

Clients rotate the preferred read endpoints. Tickets authorize reads of one complete pack on one server for five minutes, including byte ranges. Protect tickets like credentials. Removing a user does not revoke existing tickets immediately. Keep clocks synchronized. Clients can fall back to proxy downloads through a voter. Set `STACK_DIRECT_ONLY=1` to test direct connectivity. A range request saves network bytes but the storage process reads and verifies the whole pack.

## Create a pool

Run provisioning on a trusted machine in a private directory. Use stable addresses reachable from voters and, for direct downloads, clients. These commands assume the release binaries are on PATH.

```sh
vcs-server storage-init assets art-a:8443 art-b:8443 art-c:8443
```

To set the replication factor explicitly, insert the copy count after the directory name. For example, use `storage-init assets 3` followed by five addresses for three copies on five servers. An explicit count allows a pool with no spare.

Transfer each numbered server directory privately to its assigned host. Preserve a secure provisioning copy. Never give clients `storage.cbor`. It contains the storage access keys and certificate pins. Start each server on its own machine, substituting its directory and local bind address.

```sh
# On art-a
vcs-server storage-serve /srv/assets/store1 0.0.0.0:8443
```

With storage online, use a new seed or a healthy stopped standalone hub. Existing seed packs are copied into the pool during bootstrap. Do not serve the seed afterward.

```sh
vcs-server init seed
vcs-server cluster-init seed studio --storage "$PWD/assets/storage.cbor" \
  meta-a:7443 meta-b:7443 meta-c:7443 meta-d:7443 meta-e:7443
```

Follow the [voter deployment instructions](STUDIO_CLUSTER.md#deploy) for all five directories. Cluster creation binds the pool identity. There is no live conversion from local storage. A voter replacement carries the private pool configuration. A normal `vcs admin backup` materializes all needed packs for an independent restore. Budget full disk space for it and keep an off-site copy.

## Online recovery

Run `vcs admin status` or `vcs admin status --json`. The current leader reports its last completed scan, including the number of packs checked, restored to target, still below target and unavailable. Unavailable packs are a subset of those below target. An incomplete first scan leaves the completion timestamp at zero. Use the timestamp and scan failure flag to detect stale results. A healthy scan confirms the required number of copies at scan time. It does not verify every extra copy.

After election the leader confirms quorum and checks the committed pack inventory one pack at a time. Each scan captures a high-water mark and reads up to 256 names per database query. Storage servers verify the entire container locally. When the count falls short, the leader reads one verified source and tries additional destinations in placement order. It skips confirmed healthy copies. This work uses a separate thread and takes no repository writer lock. New references created during a scan may wait for the next pass. After a leadership change the new leader starts its own scan. A transfer already in progress can finish and leave an extra copy.

Each storage process gives checkouts and uploads priority over maintenance disk operations. Repair, placement, drain and audit requests share one maintenance slot per server. After obtaining the slot, an operation waits up to 500 ms for active foreground disk work to finish. New foreground requests bypass the queue. A busy team can therefore keep working while recovery advances. This scheduling applies after request bodies arrive. It does not interrupt disk operations already running or reserve network bandwidth. Upgrade both voter and storage processes to enable prioritization.

By default the next scan begins five minutes after the previous one completes. Set `STACK_STORAGE_SCAN_SECONDS` on all voter services to change the delay, or use zero to disable periodic checks and repair. Explicit drain commands still run. Each pass reads a full set of pack replicas from disk. Allow for this load when sizing storage.

If a pack is unavailable, check server connectivity and the leader log for its digest. Recover a verified copy from the failed server or backup. Repair resumes on the next pass. If all copies are lost, metadata quorum alone cannot recover the bytes.

## Add storage while the studio is working

Use matching server versions on all voters before the first online expansion. Check that the voters have the same starting pool and a working quorum. Keep a verified independent backup. On the original provisioning machine, append the new server to the existing pool. Copy only its numbered directory to the new machine and start it.

```sh
vcs-server storage-add assets art-d:8443
# On art-d
vcs-server storage-serve /srv/assets/store4 0.0.0.0:8443
```

Transfer the updated private `assets/storage.cbor` to a **separate staging path on one voter**. Keep all services running. Run the first command on that voter, then check the result from an admin checkout.

```sh
vcs-server storage-expand /srv/studio/node1 /private/staging/storage.cbor
vcs admin status
```

The command uses the voter credentials to contact the leader. The leader checks that the change preserves the pool identity, replication factor and every existing endpoint in order. It verifies TLS and storage credentials and checks that each added server can write and sync a temporary file. A majority of voters must persist the change. Offline voters replay it on return. The full pool configuration travels in the private Raft log. Protect the database, WAL and replacement images like private keys. The client journal and standalone backup exclude the pool credentials.

An unconfirmed reply can mean the leader changed after committing the expansion. Retry the same file. A previously applied expansion succeeds without another log entry. If another operator has already expanded the pool differently, reconcile against the current provisioning copy before trying again. Never overwrite a voter's active `storage.cbor` yourself. The former `storage-install` command now uses the online procedure and also requires a running quorum.

Check that every reachable voter reports four storage write destinations. New writes can use the fourth immediately. Existing uploads can finish using the old configuration. The leader schedules a new pass over referenced packs and adds verified copies to reachable preferred servers. In `vcs admin status --json`, compare the leader's `storage_scanned_nodes` with `storage_nodes` to see whether a scan of the new pool completed. `storage_placed` counts extra copies made during that pass. `storage_degraded` counts packs below the durability target. A healthy count alone does not establish balanced placement.

Provisioning records are append-only. Automatic placement leaves old copies in place, so budget for additional space. Reclaiming redundant copies and collecting orphan packs are unsupported. With automatic scanning disabled, use offline repair to populate the new server with existing packs.

## Retire a storage server online

Back up first. Keep the outgoing server running if its disk is readable. For the usual two-copy configuration, expand to four servers before retiring one to keep a spare throughout the operation. A three-to-two drain is possible, but both remaining servers must then confirm every new pack. Only one server can drain at a time.

Run the command on a voter host using the exact advertised storage address. The example retires the fourth server. Check progress from an admin checkout.

```sh
vcs-server storage-drain /srv/studio/node1 art-d:8443
vcs admin status
```

A successful reply means the cluster accepted the request. Keep the outgoing server online until the operation completes. Repeating the same request is safe. No files are deleted.

1. A quorum commits the drain. The leader immediately excludes that endpoint from new writes. Voters reject outstanding uploads that used the previous set of eligible servers. Clients can retry. Clients can still read the outgoing server as a last resort.
2. The leader checks every pack in the committed inventory. It copies missing data to active servers and verifies each new copy there. The outgoing server contributes zero toward the copy count. New uploads already require the full count on active servers.
3. If the leader changes, its successor starts a new pass. A missing local reference, unavailable pack or insufficient number of verified copies blocks retirement. Check the leader logs, restore connectivity or recover a missing source. The leader retries after a delay of 2 to 30 seconds between drain passes. More storage can be added during a drain.
4. Once the scan meets the target, the leader commits retirement automatically. Verify that `storage_draining` returned to zero, `storage_retired` increased and all reachable voters agree. Verify a known asset from a fresh checkout. Allow existing downloads and five-minute tickets to finish before disconnecting the old server.

The original slot stays reserved. Keep the complete provisioning history for future additions. Expanding the pool preserves committed retirements. Use a new advertised address for a replacement. Retirement does not revoke old credentials or wipe media. Protect the retired disk and historical Raft logs. There is no cancellation command.

## Offline inspection and repair

Use one stopped, caught-up voter with the storage servers running. The check covers the references on that voter at shutdown. It asks every active write destination to verify each pack locally and fails if there are too few verified copies.

```sh
vcs-server storage-check /srv/studio/node1
```

For a manual full pass, repair from verified copies and check again. This writes the configured number of copies using current placement. Allow enough bandwidth for the entire repository. Restart the voter and check convergence.

```sh
vcs-server storage-repair /srv/studio/node1
vcs-server storage-check /srv/studio/node1
```
