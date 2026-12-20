//! The printer's camera: H.264 over RTSP inside the same verified TLS as everything else.
//! ffmpeg only decodes; it never sees the address or access code.
use crate::printer::Printer;
use eframe::egui::ColorImage;
use openssl::{base64, hash::{hash, MessageDigest}, ssl::SslStream};
use std::{
    io::{Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const W: usize = 960;
const H: usize = 540;

#[derive(Default)]
pub struct Feed {
    /// Taken by the window when it draws.
    pub frame: Option<ColorImage>,
    pub error: Option<String>,
}
/// Streams until dropped.
pub struct Camera {
    pub feed: Arc<Mutex<Feed>>,
    stop: Arc<AtomicBool>,
}
impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}
impl Camera {
    pub fn start(p: Printer, code: String, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let c = Self { feed: Default::default(), stop: Default::default() };
        let (feed, stop, wake) = (c.feed.clone(), c.stop.clone(), Arc::new(wake));
        std::thread::spawn(move || {
            if let Err(e) = stream(&p, &code, &feed, &stop, wake.clone()) {
                feed.lock().unwrap().error = Some(e);
                wake();
            }
        });
        c
    }
}

struct Rtsp<'a> {
    tls: SslStream<TcpStream>,
    buf: Vec<u8>,
    seq: u32,
    code: &'a str,
    /// The server's challenge: scheme, realm, nonce, and whether it wants qop.
    auth: Option<(bool, String, String, bool)>,
    session: String,
}
struct Reply {
    status: u16,
    head: String,
    body: String,
}
impl Reply {
    fn get(&self, key: &str) -> Option<&str> {
        self.head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.trim())
    }
}
fn md5(s: String) -> String {
    hash(MessageDigest::md5(), s.as_bytes()).map(|d| d.iter().map(|b| format!("{b:02x}")).collect()).unwrap_or_default()
}

impl Rtsp<'_> {
    fn fill(&mut self) -> Result<(), String> {
        let mut b = [0; 32 * 1024];
        match self.tls.read(&mut b) {
            Ok(0) => Err("The printer closed the camera stream".into()),
            Ok(n) => {
                self.buf.extend(&b[..n]);
                Ok(())
            }
            Err(_) => Err("The camera stopped sending".into()),
        }
    }
    fn write(&mut self, method: &str, url: &str, extra: &str) -> Result<(), String> {
        self.seq += 1;
        let mut s = format!("{method} {url} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: Katana\r\n{extra}", self.seq);
        if !self.session.is_empty() {
            s += &format!("Session: {}\r\n", self.session);
        }
        match &self.auth {
            Some((true, realm, nonce, qop)) => {
                let (a, b) = (md5(format!("bblp:{realm}:{}", self.code)), md5(format!("{method}:{url}")));
                let (nc, cn) = (format!("{:08x}", self.seq), md5(format!("{nonce}{}", self.seq)));
                let response = if *qop { md5(format!("{a}:{nonce}:{nc}:{cn}:auth:{b}")) } else { md5(format!("{a}:{nonce}:{b}")) };
                s += &format!("Authorization: Digest username=\"bblp\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{url}\", response=\"{response}\"");
                if *qop {
                    s += &format!(", qop=auth, nc={nc}, cnonce=\"{cn}\"");
                }
                s += "\r\n";
            }
            Some(_) => s += &format!("Authorization: Basic {}\r\n", base64::encode_block(format!("bblp:{}", self.code).as_bytes())),
            None => {}
        }
        self.tls.write_all((s + "\r\n").as_bytes()).map_err(|e| format!("Camera connection lost: {e}"))
    }
    /// The next reply or video packet.
    fn next(&mut self) -> Result<Result<Reply, (u8, Vec<u8>)>, String> {
        loop {
            if self.buf.first() == Some(&b'$') {
                if self.buf.len() >= 4 {
                    let n = 4 + u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                    if self.buf.len() >= n {
                        let p: Vec<u8> = self.buf.drain(..n).collect();
                        return Ok(Err((p[1], p[4..].to_vec())));
                    }
                }
            } else if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&self.buf[..end]).into_owned();
                let mut r = Reply { status: head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0), head, body: String::new() };
                let n = r.get("Content-Length").and_then(|n| n.parse().ok()).unwrap_or(0usize).min(1 << 16);
                if self.buf.len() >= end + 4 + n {
                    r.body = String::from_utf8_lossy(&self.buf[end + 4..end + 4 + n]).into_owned();
                    self.buf.drain(..end + 4 + n);
                    return Ok(Ok(r));
                }
            } else if self.buf.len() > 1 << 16 {
                return Err("The camera sent something unreadable".into());
            }
            self.fill()?;
        }
    }
    fn ask(&mut self, method: &str, url: &str, extra: &str) -> Result<Reply, String> {
        for _ in 0..2 {
            self.write(method, url, extra)?;
            let r = loop {
                if let Ok(r) = self.next()? {
                    break r;
                }
            };
            if r.status == 401 && self.auth.is_none() {
                // Digest if offered, since it never sends the code itself.
                let offers: Vec<&str> = r.head.lines().filter_map(|l| l.split_once(':')).filter(|(k, _)| k.eq_ignore_ascii_case("WWW-Authenticate")).map(|(_, v)| v.trim()).collect();
                let offer = offers.iter().find(|o| o.starts_with("Digest")).or(offers.first()).ok_or("The camera refused the connection")?;
                let part = |k: &str| offer.split_once(&format!("{k}=\"")).and_then(|(_, v)| v.split('"').next()).unwrap_or("").to_string();
                self.auth = Some((offer.starts_with("Digest"), part("realm"), part("nonce"), offer.contains("qop")));
                continue;
            }
            return match r.status {
                200 => Ok(r),
                401 => Err("The camera rejected the access code".into()),
                n => Err(format!("The camera refused to start ({n})")),
            };
        }
        Err("The camera rejected the access code".into())
    }
}

const START: [u8; 4] = [0, 0, 0, 1];

/// Adds the H.264 carried by an RTP packet to `out`.
fn unpack(p: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut at = 12 + 4 * (p.first()? & 15) as usize;
    if p[0] & 16 != 0 {
        at += 4 + 4 * u16::from_be_bytes([*p.get(at + 2)?, *p.get(at + 3)?]) as usize;
    }
    let end = if p[0] & 32 != 0 { p.len().checked_sub(*p.last()? as usize)? } else { p.len() };
    let d = p.get(at..end)?;
    match d.first()? & 31 {
        1..=23 => {
            out.extend(START);
            out.extend(d);
        }
        // Several small units together.
        24 => {
            let mut d = &d[1..];
            while d.len() > 2 {
                let n = u16::from_be_bytes([d[0], d[1]]) as usize;
                out.extend(START);
                out.extend(d.get(2..2 + n)?);
                d = &d[2 + n..];
            }
        }
        // One part of a large unit.
        28 => {
            let h = *d.get(1)?;
            if h & 128 != 0 {
                out.extend(START);
                out.push(d[0] & 0xE0 | h & 31);
            }
            out.extend(&d[2..]);
        }
        _ => {}
    }
    Some(())
}

/// ffmpeg, stopped when dropped.
struct Decoder(Child);
impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stream(p: &Printer, code: &str, feed: &Arc<Mutex<Feed>>, stop: &Arc<AtomicBool>, wake: Arc<impl Fn() + Send + Sync + 'static>) -> Result<(), String> {
    let tls = p.video().map_err(|e| {
        if e.contains("refused") { "The camera is switched off for other apps. On the printer's screen, turn on LAN Mode Liveview.".into() } else { e }
    })?;
    let url = p.video_url();
    let mut r = Rtsp { tls, buf: vec![], seq: 0, code, auth: None, session: String::new() };
    let about = r.ask("DESCRIBE", &url, "Accept: application/sdp\r\n")?;
    let video = about.body.split("\nm=").find(|m| m.starts_with("video")).ok_or("The camera isn't offering any video")?;
    if !video.to_uppercase().contains("H264") {
        return Err("The camera uses a video format Katana can't show".into());
    }
    let attr = |k: &str| video.lines().find_map(|l| l.trim().strip_prefix(k));
    let track = match attr("a=control:") {
        Some(c) if c.starts_with("rtsp") => c.to_string(),
        Some(c) if c != "*" => format!("{}/{c}", about.get("Content-Base").unwrap_or(&url).trim_end_matches('/')),
        _ => url.clone(),
    };
    let setup = r.ask("SETUP", &track, "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n")?;
    r.session = setup.get("Session").and_then(|s| s.split(';').next()).unwrap_or("").into();
    r.ask("PLAY", &url, "Range: npt=0.000-\r\n")?;

    let size = format!("scale={W}:{H}");
    let mut c = Command::new("ffmpeg");
    c.args(["-hide_banner", "-loglevel", "quiet", "-threads", "2", "-probesize", "32768", "-fflags", "nobuffer", "-flags", "low_delay", "-f", "h264", "-i", "pipe:0"]);
    c.args(["-vf", &size, "-fps_mode", "passthrough", "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"]);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut ffmpeg = Decoder(c.spawn().map_err(|_| "Install ffmpeg to see the camera (sudo apt install ffmpeg)")?);
    let (mut to, mut from) = (ffmpeg.0.stdin.take().unwrap(), ffmpeg.0.stdout.take().unwrap());
    let pictures = feed.clone();
    std::thread::spawn(move || {
        let (mut b, mut last) = (vec![0; W * H * 3], None::<Instant>);
        while from.read_exact(&mut b).is_ok() {
            // 15 a second is plenty.
            if last.is_none_or(|t| t.elapsed() > Duration::from_millis(60)) {
                last = Some(Instant::now());
                let mut f = pictures.lock().unwrap();
                (f.frame, f.error) = (Some(ColorImage::from_rgb([W, H], &b)), None);
                drop(f);
                wake();
            }
        }
    });

    let mut out = vec![];
    for set in attr("a=fmtp:").and_then(|f| f.split_once("sprop-parameter-sets=")).into_iter().flat_map(|(_, s)| s.split([';', ' ']).next().unwrap_or("").split(',')) {
        if let Ok(b) = base64::decode_block(set) {
            out.extend(START);
            out.extend(b);
        }
    }
    let mut alive = Instant::now();
    while !stop.load(Relaxed) {
        if let Err((0, packet)) = r.next()? {
            unpack(&packet, &mut out);
            if !out.is_empty() {
                to.write_all(&out).map_err(|_| "The video decoder stopped")?;
                out.clear();
            }
        }
        if alive.elapsed() > Duration::from_secs(25) {
            alive = Instant::now();
            r.write("GET_PARAMETER", &url, "")?;
        }
    }
    let _ = r.write("TEARDOWN", &url, "");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::tests::fake;

    fn watch(p: Printer, code: &str) -> Result<ColorImage, String> {
        let c = Camera::start(p, code.into(), || {});
        for _ in 0..200 {
            let mut f = c.feed.lock().unwrap();
            if let Some(e) = f.error.take() {
                return Err(e);
            }
            if let Some(i) = f.frame.take() {
                return Ok(i);
            }
            drop(f);
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("no picture".into())
    }

    #[test]
    fn shows_the_camera() {
        let f = fake("camera");
        let i = watch(f.1.clone(), "secret").unwrap();
        // The test stream is plain red.
        let c = i.pixels()[W * H / 2 + W / 2];
        assert!(c.r() > 200 && c.g() < 60 && c.b() < 60, "{c:?}");
        assert!(watch(f.1.clone(), "nope").unwrap_err().contains("access code"));
        let mut other = f.1.clone();
        other.serial = "OTHER".into();
        assert!(watch(other, "secret").unwrap_err().contains("different printer"));
    }

    #[test]
    fn says_if_the_camera_is_off() {
        assert!(watch(fake("id").1.clone(), "secret").unwrap_err().contains("Liveview"));
    }
}
