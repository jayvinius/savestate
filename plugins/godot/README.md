# Stacksave for Godot 4

## Playable example

On this Mac run `tools/open_dock_demo.command` from the repository. It opens the separate, local-only AgentDemo project in Godot with the release CLI configured. Press F5 to play. To generate the project in a fresh checkout, build the release binaries, generate BeaconDrift as described in the root README, set GODOT to the full path of the Godot executable, then run `python3 tools/dock_demo.py`. The generator leaves the original checkout alone and omits its large authoring masters.

1. In the Stacksave dock, select hull.tres under Paint and choose Compare. The two spheres show the saved and staged materials.
2. Select drift.tres under Movement and choose Compare. Scrub or pause the synchronized motion. The two sample resources exercise the review tools independently of the 2D game.
3. Select pilot.gd under Unassigned. Choose Movement in the dropdown, open Hunks and tick only the speed change. Diff on Movement now shows the animation and speed edit. The pickup radius stays unassigned.
4. Drag the animation to Paint. Shelve Movement to remove only the speed change. Select the shelf and choose Apply shelf to merge it back into the workspace. Save editor buffers before these operations and reload changed files if prompted.

## Install in your own project

Copy the addons/stacksave folder into the project's addons folder. The Godot project directory must be the Stacksave root. Initialize with `vcs init` or open a clone. Launch the editor with STACKSAVE_BIN set to the absolute path of the built vcs executable, or have vcs on PATH. Enable Stacksave in Project Settings → Plugins. For team commands, configure the remote and launch with STACK_KEY, STACK_CA and STACK_USER as described in the repository README. Keep credentials outside the game.

Save files and choose Refresh to see changes. Dragging a staged file preserves its saved selection. Dragging from Unassigned stages the entire file and replaces any existing hunk selection for that path. Drag back to Unassigned to clear it. Each path has one staged selection at a time. To split one file across stack layers, capture the first selection locally, then stage the remaining hunks.

Stack opens the saved layers in base-first order. Use Diff to inspect a layer, Edit to check it out, or the arrows to reorder independent layers. Compare supports a wipe for PNG, JPEG and WebP images, paired WAV playback with a crossfader, standalone Godot materials and animations. The dock renders 3D materials on a sphere and samples position, rotation and scale tracks on a reference box at the same time in seconds. Choose a track path with the dropdown. Dependencies resolve from the open project. 2D position, rotation and scale value tracks are mapped onto the box at 100 pixels per unit. Embedded scene resources, rig playback and versioned dependency reconstruction are outside this preview. Load resources only in trusted projects.

Select an asset in Godot's FileSystem dock to lock or unlock it. Owners refreshes the server's lock list on demand. With STACK_KEY configured, selecting a file while the dock is visible also checks its owner and offers to lock an available exclusive asset. This is advisory while editing. Saving in Godot does not acquire a lock automatically.

## Record a stack

Save edits in Godot and click **Refresh**. Under **Unassigned**, check the files for one layer, including any changed companion files. Click **Record layer…**, read the patch, give it a title and confirm. This works offline. Repeat for the next layer. Use **Stack** to inspect the result, then **Submit stack…** when ready. Files staged in a changelist need **Capture locally** or unstaging first.

If a selected file changes during preview, confirmation fails. Reopen **Record layer…** to check the new patch. The dock keeps the draft title.

## Team review

Open **Review inbox** to read an entire stack or one layer at a time. Returning to a stack always opens its combined diff and clears the selection. The layer picker distinguishes direct approvals, unchanged patches that kept approval and layers needing review. Click **Since last review** beside the layer picker after opening a newer version. Reopening it preserves the comparison until the next version you open. Use **Next needing review** to skip approved layers without selecting them. Choose individual layers or select all, then confirm the approval. See [Stack review](../../STACK_REVIEW.md) for credentials, exact revision checks and comments.

## CLI equivalent

```sh
vcs change Movement
vcs stage Movement drift.tres
vcs hunks pilot.gd
# Substitute the token from the JSON response and the desired hunk numbers.
vcs stage Movement --hunks TOKEN:1 pilot.gd
vcs staged Movement
vcs move Paint drift.tres
vcs pending
vcs shelve Movement
vcs unshelve Movement
vcs drop-shelf Movement
```

Hunks work on existing UTF-8 text files up to 4 MiB. New files, deletions and binaries use whole-file staging. Explicit staging opts in to large files. Changes to the source or base invalidate the hunk token. Shelves start locally, survive garbage collection and stay available after applying. Applying returns work to disk for fresh selection. Overlapping edits can block application. Use `vcs share NAME` for a studio handoff. See the [studio guide](../../WORKFLOWS.md) for dependency selection, sidecars, shared shelves and recovery.

- Use `vcs submit --only Movement` on an empty local stack to send exactly the staged bytes. The dock checks that the selection still matches its confirmation diff. Later edits stay on disk.
- For dependent work, use `vcs capture Movement` to create a local layer, then repeat for other groups. Inspect `vcs log` and use `vcs submit --stack` to send the captured stack without snapshotting loose files. The demo starts with a local game layer and a route change. The playtest tag points at the first layer.
- After creating or staging a group, bare submit is disabled in that workspace. Explicit `vcs submit --all` snapshots everything when no staged selections remain. Existing snapshot, describe and new commands still capture the whole working tree.
- After a new revision, run `vcs review CHANGE_ID` again before approving it.

Run `GODOT=/absolute/path/to/godot python3 tools/godot_dock_test.py` after the release build for a temporary headless editor integration test.
