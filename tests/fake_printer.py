"""A stand-in printer for the tests: just enough FTPS and MQTT. Usage: DIR MODE"""
import json, os, re, socket, ssl, struct, subprocess, sys, threading
D, MODE = sys.argv[1:]
def sh(*a): subprocess.run(['openssl', *a], cwd=D, check=True, capture_output=True)
sh('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'ca.key', '-out', 'ca.pem', '-subj', '/CN=Fake CA', '-days', '2')
sh('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', 'p.key', '-out', 'p.csr', '-subj', '/CN=TEST123')
sh('x509', '-req', '-in', 'p.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key', '-CAcreateserial', '-out', 'p.pem', '-days', '2')
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); ctx.load_cert_chain(f'{D}/p.pem', f'{D}/p.key'); os.mkdir(f'{D}/cache')
def listen(): s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen(); return s

def ftp(c):
    c = ctx.wrap_socket(c, server_side=True); f = c.makefile('rb')
    say = lambda t: c.sendall((t+'\r\n').encode())
    say('220 hi')
    for l in f:
        cmd, _, arg = l.decode().strip().partition(' ')
        if cmd == 'USER': say('331 pw')
        elif cmd == 'PASS': say('230-welcome\r\n230 ok' if arg == 'secret' else '530 no')
        elif cmd == 'PASV': d = listen(); p = d.getsockname()[1]; say(f'227 Passive (0,0,0,0,{p >> 8},{p & 255})')
        elif cmd == 'STOR':
            if MODE == 'nosave' or MODE == 'cache' and '/' not in arg: say('553 Could not create file.'); d.close(); continue
            say('150 go'); s = ctx.wrap_socket(d.accept()[0], server_side=True)
            if not s.session_reused: say('522 session reuse required'); continue
            data = b''
            while b := s.recv(65536): data += b
            open(f'{D}/{arg}', 'wb').write(data); say('226 done')
        elif cmd == 'SIZE': say(f'213 {os.path.getsize(f"{D}/{arg}")}')
        elif cmd == 'QUIT': say('221 bye'); return
        else: say('200 ok')

def mqtt(c):
    c = ctx.wrap_socket(c, server_side=True); f = c.makefile('rb')
    def packet():
        h = f.read(1)
        if not h: return None, b''
        n = i = 0
        while True:
            b = f.read(1)[0]; n |= (b & 127) << 7*i; i += 1
            if b < 128: return h[0], f.read(n)
    def push(v):
        t = b'device/TEST123/report'; b = struct.pack('>H', len(t))+t+json.dumps({'print': v}).encode(); n = len(b); o = b'\x30'
        while True:
            o += bytes([n % 128 | (128 if n > 127 else 0)]); n //= 128
            if not n: break
        c.sendall(o+b)
    _, b = packet()
    if not b: return
    open(f'{D}/logins', 'a').write('x')
    ok = b.endswith(b'\x00\x04bblp\x00\x06secret'); c.sendall(bytes([0x20, 2, 0, 0 if ok else 5]))
    if not ok: return
    while True:
        h, b = packet()
        if h is None: return
        if h == 0x82: c.sendall(b'\x90\x03\x00\x01\x00')
        elif h == 0xC0: c.sendall(b'\xd0\x00')
        elif h == 0x30:
            n = struct.unpack('>H', b[:2])[0]; assert b[2:2+n] == b'device/TEST123/request'; m = json.loads(b[2+n:])
            if 'info' in m: continue
            if 'pushing' in m:
                push({'command': 'push_status', 'gcode_state': 'IDLE', 'home_flag': 0 if MODE == 'nosave' else 256, 'sdcard': False, 'nozzle_diameter': '0.4', 'nozzle_temper': 25.5, 'pad': 'x'*20000,
                      'ams': {'ams': [{'id': '0', 'tray': [{'id': '1'}, {'id': '2', 'tray_type': 'PLA', 'tray_color': 'FF0010FF'}]}]},
                      'vt_tray': {'id': '254', 'tray_type': 'PETG', 'tray_color': '000000FF'}})
                continue
            p = m['print']; cmd = p['command']
            if MODE == 'blocked': push({'command': cmd, 'result': 'failed', 'reason': 'mqtt message verify failed'}); continue
            if cmd == 'project_file':
                json.dump(m, open(f'{D}/command.json', 'w'))
                push({'command': cmd, 'result': 'success'}); push({'command': 'push_status', 'gcode_state': 'PREPARE', 'subtask_name': p['subtask_name']})
            elif cmd == 'stop': push({'gcode_state': 'FAILED'})

def camera(c):
    import base64, hashlib
    c = ctx.wrap_socket(c, server_side=True); f = c.makefile('rb'); md = lambda s: hashlib.md5(s.encode()).hexdigest()
    h264 = subprocess.run(['ffmpeg', '-loglevel', 'error', '-f', 'lavfi', '-i', 'color=red:s=1280x720:d=2', '-c:v', 'libx264', '-g', '10', '-bsf:v', 'h264_mp4toannexb', '-f', 'h264', '-'], capture_output=True, check=True).stdout
    units = [u.rstrip(b'\0') for u in re.split(b'\0\0\1', h264) if u]
    while l := f.readline():
        method, url, _ = l.decode().split(); h = {}
        while (l := f.readline()) not in (b'\r\n', b''): k, _, v = l.decode().partition(':'); h[k] = v.strip()
        say = lambda code, extra='', body='': c.sendall(f'RTSP/1.0 {code}\r\nCSeq: {h["CSeq"]}\r\n{extra}Content-Length: {len(body)}\r\n\r\n{body}'.encode())
        want = md(md('bblp:cam:secret')+':abc:'+md(f'{method}:{url}'))
        if f'response="{want}"' not in h.get('Authorization', ''): say('401 Unauthorized', 'WWW-Authenticate: Basic realm="cam"\r\nWWW-Authenticate: Digest realm="cam", nonce="abc"\r\n'); continue
        if method == 'DESCRIBE': say('200 OK', 'Content-Base: '+url+'/\r\n', 'v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n')
        elif method == 'SETUP': assert url.endswith('/live/1/track1'); say('200 OK', 'Session: 7;timeout=60\r\nTransport: RTP/AVP/TCP;interleaved=0-1\r\n')
        elif method == 'PLAY':
            assert h['Session'] == '7'; say('200 OK'); n = 0
            def rtp(b):
                nonlocal n; n += 1; p = struct.pack('>BBHII', 128, 96, n & 65535, n, 1)+b; c.sendall(b'$\0'+struct.pack('>H', len(p))+p)
            for u in units*20:                       # whole if small, else in parts
                if len(u) < 100: rtp(u); continue
                parts = [u[1:][i:i+90] for i in range(0, len(u)-1, 90)]
                for i, b in enumerate(parts): rtp(bytes([u[0] & 224 | 28, (128 if i == 0 else 0) | (64 if i == len(parts)-1 else 0) | u[0] & 31])+b)
def shut():                                          # a port nobody answers
    s = socket.socket(); s.bind(('127.0.0.1', 0)); return s

def serve(s, h):
    while True: threading.Thread(target=h, args=(s.accept()[0],), daemon=True).start()
m, f, r = listen(), listen(), listen() if MODE == 'camera' else shut()
if MODE == 'camera': threading.Thread(target=serve, args=(r, camera), daemon=True).start()
threading.Thread(target=serve, args=(f, ftp), daemon=True).start()
print(m.getsockname()[1], f.getsockname()[1], r.getsockname()[1], flush=True); serve(m, mqtt)
