#!/bin/bash
# End-to-end check against a FAKE engine: proves the app's plumbing, not real slicing.
set -eu
cd "$(dirname "$0")/.."; T=$(mktemp -d); trap 'kill $S 2>/dev/null || true; rm -rf "$T"' EXIT
P=$T/engine/resources/profiles/BBL; mkdir -p "$P"/{machine,process,filament}
N="Bambu Lab X1 Carbon 0.4 nozzle"
echo "{\"name\":\"$N\"}" >"$P/machine/m.json"
echo "{\"name\":\"Q\",\"instantiation\":\"true\",\"compatible_printers\":[\"$N\"]}" | tee "$P/process/q.json" >"$P/filament/q.json"
cat >"$T/engine/AppRun" <<'X'
#!/usr/bin/python3
import zipfile,json
assert json.load(open('process.json'))['sparse_infill_density']=='25%'
zipfile.ZipFile('out.gcode.3mf','w').writestr('Metadata/plate_1.gcode','; total estimated time: 5m\nM83\nG1 Z0.2\nG1 X9 Y9 E1\n')
X
chmod +x "$T/engine/AppRun"
B=http://127.0.0.1:8097
ENGINE_DIR=$T/engine DATA_DIR=$T/data PORT=8097 target/debug/katana & S=$!
for i in $(seq 30); do curl -s -o /dev/null $B/ && break; sleep .1; done
curl -sf $B/api/options; echo
printf 'solid x\nendsolid x\n' >"$T/a.stl"
post(){ curl -s -X POST --data-binary @"$T/a.stl" "$B/api/jobs?ext=$1&process=$2&filament=Q&infill=25&supports=false" "${@:3}"; }
wait_job(){ for i in $(seq 50); do R=$(curl -s $B/api/jobs/$1); [[ $R == *slicing* ]] || break; sleep .1; done; echo "$R"; }
ID=$(post stl Q | grep -o '[0-9]\+'); wait_job $ID | grep '"done"'
curl -sf $B/api/jobs/$ID/layers | grep '9.0'; curl -sf $B/api/jobs/$ID/download | head -c2 | grep PK
ID=$(post stl Nope | grep -o '[0-9]\+'); wait_job $ID | grep "isn't available"
post exe Q | grep 'STL or 3MF'
post stl Q -H 'Origin: http://evil.example' | grep 'Local requests'
curl -s -H 'Host: evil.example' $B/api/options | grep 'Local requests'
echo SMOKE OK
