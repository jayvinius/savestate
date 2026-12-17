#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export STACKSAVE_BIN="$PWD/target/release/vcs"
exec "${GODOT:-$PWD/target/Godot.app/Contents/MacOS/Godot}" --editor --path "$PWD/generated/AgentDemo"
