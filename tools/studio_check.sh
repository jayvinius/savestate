#!/bin/sh
# Seed and serve a disposable benchmark repository. Never reuse existing data.
set -eu
cd "$(dirname "$0")/.."
hub="${1:-generated/WorldStudio}"
fixture="${2:-generated/BeaconDrift}"
test -f "$fixture/art/nebula.png.import" || { echo "Import BeaconDrift in Godot first"; exit 1; }
test ! -e "$hub" || { echo "Choose a new hub directory"; exit 1; }
cargo build --release --locked --bins --example studio
target/release/vcs-server init "$hub"
for n in 00 01 02 03 04 05 06 07 08 09 10 11; do
    target/release/vcs-server add-user "$hub" "dev$n"
done
target/release/examples/studio "$hub" "$fixture"
du -sk "$hub"
python3 tools/studio_load.py "$hub" "$fixture"
