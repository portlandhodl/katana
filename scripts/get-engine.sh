#!/bin/bash
# Downloads OrcaSlicer and its matching preset sources into engine/.
set -euo pipefail
V=2.5.4
SHA=aea86c5739040cec064a9e39b60ed3ac2eaa9e8955d2f5a72a2dc021cb91f594
cd "$(dirname "$0")/.."; mkdir -p engine; cd engine
if [ ! -x squashfs-root/AppRun ]; then
  curl -fL -o OrcaSlicer.AppImage "https://github.com/OrcaSlicer/OrcaSlicer/releases/download/v$V/OrcaSlicer_Linux_AppImage_Ubuntu2404_V$V.AppImage"
  echo "$SHA  OrcaSlicer.AppImage" | sha256sum -c
  chmod +x OrcaSlicer.AppImage
  ./OrcaSlicer.AppImage --appimage-extract >/dev/null
fi
# The app ships presets in a compiled form; the CLI needs the JSON originals.
if [ ! -d profiles-src ]; then
  git clone -q --depth 1 --branch "v$V" --filter=blob:none --sparse https://github.com/OrcaSlicer/OrcaSlicer.git profiles-src
  git -C profiles-src sparse-checkout set --no-cone '/resources/profiles/BBL/' '/resources/profiles/BBL.json'
fi
echo "Engine ready"
