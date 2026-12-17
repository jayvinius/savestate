# Create and review a stack

## Author

In Godot, save the files, click **Refresh** and check the files under **Unassigned** that belong together. Choose **Record layer…**, review the patch, enter a title and confirm. With no boxes checked you can select a single unassigned file. Include any changed `.uid` or `.import` companions explicitly. To split one file across layers, use **Hunks…** and **Capture locally**. Record layer rejects files that already have a staged selection.

The preview covers files saved to disk. Editing a selected file or changing the stack invalidates confirmation. Reopen the preview to see the new patch. Changes elsewhere in the workspace stay private. Recording works offline. **Submit stack…** publishes the saved layers later.

For a scripted confirmation, run `vcs record-preview -- player.gd camera.gd`. Inspect the returned JSON patch and pass its digest to `vcs record --expect DIGEST "Tune movement" -- player.gd camera.gd`. Keep the paths in the same order. The token covers the saved tip, stream, checkout repository, paths, content and executable bits. Choose the title at confirmation. Previews summarize large files and cap total patch text at 16 MiB.

Save one logical edit at a time. Start at the tip of the local stack.

```sh
vcs record "Separate movement input"
# Edit and save the movement script again
vcs record "Apply acceleration"
vcs show --stack
vcs submit --stack
```

To leave unrelated work out, use `vcs record "Apply acceleration" -- player.gd movement.gd`. List repository-relative file paths, including any deletions. This records whole files from disk and skips scanning unrelated assets. New ignored files or files over 64 MiB need `vcs track` first. Use `vcs show --stack --from 2` to skip the first layer when reading a long series.

Without paths, record captures all visible on-disk edits into a new layer. It reuses the blank initial working layer. Use stage and capture for selective changes. Use snapshot to amend the active layer, or new to finish it and start the next. After review, run `vcs land` from the author's checkout. Existing CI, stale-base, approval and lock checks still apply.

In Godot use **Submit stack** and **Land stack** to preview the saved layers before confirmation. These commands exclude later working-directory edits. The CLI equivalent is to copy the first line from `vcs show --stack --version` and pass it to `vcs submit --stack --expect VERSION` or `vcs land --expect VERSION`. A changed stream, remote or layer invalidates that preview.

For editor integrations, keep `vcs record --stdin` open. Append `-- player.gd` to keep a fixed file selection for the session. Send one JSON string containing the message followed by a newline after each save. Wait for the change ID on stdout before the next edit. The process opens and releases the repository lock for each request, stops on the first error and exits at EOF. Every reply follows durable publication. A missing reply after interruption warrants inspecting `vcs layers` before retrying.

## Reviewer

Run `vcs inbox` to find the tip ID, approval count and status for each pending stack on the current stream. Replace TIP below with that ID.

```sh
vcs review --stack TIP
vcs comment CHANGE_ID --line player.gd 12 "Should acceleration use delta here?"
vcs approve --stack TIP --layers 1,3-5
```

Alternatively use `vcs approve --stack TIP --all`. The CLI requires an explicit selection. Layer numbers start at one, from base to tip. Overlapping ranges, unknown revisions, self-approval, abandoned changes and stale stacks fail before any selected approvals are recorded. The server binds the complete ordered revision list to the reviewer, stream and repository incarnation. Every new submission changes the stack receipt, even if a later edit restores an earlier revision ID. Reopen the stack before sending another approval.

An existing approval survives an unrelated parent edit only if every intervening version keeps the same author, message, changed paths and before-and-after file versions. A parent change to the same file or to `.stackpolicy` requires review again. Revocation, abandonment, a removed reviewer or a reviewer submitting the current revision disqualifies that vote. For example, editing credits in layer 1 preserves approval of a movement script in layer 2. Editing the script in layer 1 invalidates both approvals.

The review prints each layer's patch against its immediate parent. Open the printed HTML file for the combined diff, layer navigation, comments and approval commands. Commands from that page include an expected digest to protect against a newer review replacing the local receipt. Binary patches give summaries. Inspect important assets in a preview workspace with `vcs review CHANGE_ID ../preview`. If the layer patches exceed 16 MiB, review the changes individually. A combined diff beyond the limit is omitted with a notice. A restack is required when the submitted chain no longer reaches the stream head.

In Godot choose **Review inbox**, pick a stack, and switch between combined changes and each layer in the dropdown. Tick individual checkboxes or **Select all layers** and confirm **Approve selected**. Every open starts on the combined diff with no boxes checked. **Next needing review** skips approved layers and wraps to the first outstanding layer without ticking any boxes. **Unchanged patch** identifies an approval carried from an earlier review. **Approved** marks a direct approval and **Needs review** identifies outstanding work. Refresh the inbox after publishing. The editor uses the same signed CLI workflow and expected digest. Open the editor with STACKSAVE_BIN, STACK_CA, STACK_USER and STACK_KEY configured.

For scripts, `vcs inbox --json` returns a list of display rows starting with the tip ID. `vcs review --stack TIP --json` returns the digest, combined patch, notice and ordered layer objects. Use the digest with `--expect DIGEST` at the end of the approval command.

## Return to a review

Open the stack from **Review inbox**. The dock starts on **Combined changes**. After a newer submission, click **Since last review** or choose **Since my previous review** from the dropdown. Click **Combined diff** to switch back. In a terminal use `vcs review --stack TIP --since-last`. The HTML report includes the comparison, and JSON exposes `since_review`.

Opening a different submitted version advances the comparison point. Reopening the same version keeps the same comparison. For example, open version 1, skip version 2, then open version 3 twice. Both visits to version 3 compare against version 1. Opening version 4 compares against version 3. Approving, commenting and viewing the inbox do not move it.

The checkout remembers two ordered lists of layer IDs and version numbers per reviewer, remote, repository incarnation, stream and tip. Starting in another checkout or changing tip IDs starts a new history. The first visit has no comparison. Refresh old approval receipts after upgrading by opening the stack again.

The server matches layers by change ID. Each layer shows edits to its own files, including differences in a parent file it also touches. An unrelated parent edit appears only where it was made. A layer that left the pending stack, including one already landed, shows its previous patch. The comparison covers patches, position, author and description. Comments and current approvals remain in the individual layer views. A missing baseline or a comparison over 16 MiB leaves the full stack available with a notice.
