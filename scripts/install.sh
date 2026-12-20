#!/bin/bash
# Builds Katana and adds it to this user's application menu. Run it again to update.
set -euo pipefail
cd "$(dirname "$0")/.."; R=$PWD
[ -d engine/profiles-src ] || ./scripts/get-engine.sh
cargo build --release -j 4
D=${XDG_DATA_HOME:-$HOME/.local/share}
install -Dm644 assets/icon.png "$D/icons/hicolor/256x256/apps/katana.png"
mkdir -p "$D/applications"
cat > "$D/applications/katana.desktop" <<X
[Desktop Entry]
Type=Application
Name=Katana
Comment=Slice and print 3D models on a Bambu Lab X1 Carbon
Exec="$R/target/release/katana" %f
Icon=katana
Terminal=false
Categories=Graphics;3DGraphics;Engineering;
MimeType=model/stl;model/3mf;
StartupWMClass=katana
X
echo "Installed. Look for Katana in your applications."
