# Stacksave Unreal Editor bridge

This experimental UE5 editor module adds commands to the Level Editor Tools menu. It has not been compiled against an installed Unreal Engine. It does not register an ISourceControlProvider. There is no automatic checkout on save or built-in editor asset badging.

1. Build the release client and initialize a disposable project with its repository root at the directory containing the uproject.
2. Copy this plugin directory under Plugins/Stacksave and rebuild the editor target.
3. Set STACK_VCS to the absolute executable path. Set STACK_CA, STACK_KEY and STACK_USER as described in the [workspace guide](../../README.md). Launch the editor from that environment.
4. Select saved assets in the Content Browser to lock, release or track them. The status and submit commands apply to the project, including untracked project files. Save changes before submitting. The prototype scanner does not yet filter Unreal build output, so check status first.

The module uses direct process execution on a worker thread. The client owns authentication, path validation, storage and lock checks. An unconfirmed lock is unsafe to rely on. Explicitly resolve any competing edits before landing.
