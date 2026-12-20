#!/bin/bash
# End-to-end check through the HTTP API with the real OrcaSlicer.
set -euo pipefail
cd "$(dirname "$0")/.."; T=$(mktemp -d); trap 'kill $S 2>/dev/null || true; rm -rf "$T"' EXIT
B=http://127.0.0.1:8097
DATA_DIR=$T/data PORT=8097 target/debug/katana & S=$!
for i in $(seq 100); do curl -s -o /dev/null $B/ && break; sleep .1; done
python3 - "$T" "$B" <<'P'
import sys,json,time,io,zipfile,urllib.request as u,urllib.parse as q,urllib.error
T,B=sys.argv[1:]
def req(path,data=None,**h):
    try: return u.urlopen(u.Request(B+path,data,h)).read()
    except urllib.error.HTTPError as e: return e.read()
def box(a,b):
    v=[(x,y,z) for x in(a[0],b[0]) for y in(a[1],b[1]) for z in(a[2],b[2])]
    f=[(0,1,3,2),(4,6,7,5),(0,4,5,1),(2,3,7,6),(0,2,6,4),(1,5,7,3)]
    return [t for a,b,c,d in f for t in((v[a],v[b],v[c]),(v[a],v[c],v[d]))]
def stl(*boxes):
    return ('solid x\n'+''.join('facet normal 0 0 0\nouter loop\n'+''.join('vertex %g %g %g\n'%p for p in t)+'endloop\nendfacet\n' for b in boxes for t in box(*b))+'endsolid x\n').encode()
def run(model,ext='stl',**kw):
    o=dict(ext=ext,process='0.20mm Standard @BBL X1C',filament='Bambu PLA Basic @BBL X1C',plate='Textured PEI Plate',infill=25,supports='false')|kw
    r=json.loads(req('/api/jobs?'+q.urlencode(o),model,**{'Content-Type':'application/octet-stream'}))
    if 'id' not in r: return None,r
    while (j:=json.loads(req('/api/jobs/'+r['id'])))['state']=='slicing': time.sleep(.2)
    return r['id'],j
o=json.loads(req('/api/options')); print({k:len(v) for k,v in o.items() if k!='printer'})
cube=stl(((0,0,0),(20,20,20)))
i,j=run(cube); print(j); assert j['state']=='done' and j['summary']['layers']==100 and j['summary']['weight_g']
L=json.loads(req(f'/api/jobs/{i}/layers')); assert abs(L[-1]['z']-20)<.01 and all(l['lines'] for l in L)
xs=[v for l in L[5:] for s in l['lines'] for v in s[::2]]; assert 19<max(xs)-min(xs)<20.1,(min(xs),max(xs))
f=req(f'/api/jobs/{i}/download'); g=zipfile.ZipFile(io.BytesIO(f)).read('Metadata/plate_1.gcode').decode()
for s in ('; sparse_infill_density = 25%','; enable_support = 0','; printer_model = Bambu Lab X1 Carbon\n','\nM190 S55','\nM109 S220','G29.1 Z-0.04',';===== machine: X1-0.4'): assert s in g,s
i,j=run(f,'3mf',filament='Bambu PETG HF @BBL X1C'); print(j); assert j['state']=='done'
g=zipfile.ZipFile(io.BytesIO(req(f'/api/jobs/{i}/download'))).read('Metadata/plate_1.gcode').decode(); assert '; filament_type = PETG' in g and '\nM190 S70' in g
_,j=run(stl(((0,0,0),(10,10,20)),((0,0,20),(40,10,25)))); assert 'cantilever' in j['summary']['warnings'][0]
for kw,m,want in [({'plate':'Engineering Plate'},cube,'not compatible with the plate'),({'plate':'x'},cube,"isn't available"),({'process':'../x'},cube,"isn't available"),({},stl(((0,0,0),(400,20,20))),'print volume'),({'infill':101},cube,'0-100'),({'ext':'exe'},cube,'STL or 3MF')]:
    _,j=run(m,**kw); assert want in j.get('error',''),(kw,j)
assert b'Local requests' in req('/api/options',Origin='http://evil.example') and b'Local requests' in req('/api/options',Host='evil.example')
print('SMOKE OK')
P
