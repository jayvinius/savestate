#!/bin/sh
# Keep the generated checkout available for manual exploration.
set -eu
cd "$(dirname "$0")/.."
python="${PYTHON:-python3}"
dest="${1:-generated/BeaconDrift}"
if [ -e "$dest" ]; then
    echo "Please provide a fresh destination. Existing checkout left untouched." >&2
    exit 1
fi
cargo build --release --locked --bins --examples
"$python" tools/game.py "$dest"
if [ -n "${GODOT:-}" ]; then
    "$GODOT" --headless --path "$dest" --import
fi
"$python" tools/asset_test.py "$dest/masters/terrain-0000.tiff"
"$python" tools/seed_game.py "$dest"
if [ -n "${GODOT:-}" ]; then
    "$GODOT" --headless --path "$dest" --script smoke.gd
fi
"$python" tools/e2e.py "$dest"
"$python" tools/watch_test.py
