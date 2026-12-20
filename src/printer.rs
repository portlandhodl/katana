//! Talks to a Bambu printer on the local network: MQTT for status and commands, FTPS
//! for files. The printer must prove its identity with a certificate issued by Bambu
//! Lab, for the expected serial number, before the access code is sent.
use openssl::{
    nid::Nid,
    ssl::{SslConnector, SslMethod, SslSessionRef, SslStream, SslVersion},
    x509::{store::X509StoreBuilder, X509},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        mpsc::{Receiver, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const BAMBU_CA: &[u8] = include_bytes!("../assets/bbl_ca.pem");
const NET_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Serialize, Deserialize)]
pub struct Printer {
    pub host: String,
    pub serial: String,
    #[serde(skip, default = "mqtt_port")]
    mqtt: u16,
    #[serde(skip, default = "ftps_port")]
    ftps: u16,
    #[serde(skip, default = "rtsp_port")]
    rtsp: u16,
    #[serde(skip, default = "bambu_ca")]
    ca: Vec<u8>,
}
fn mqtt_port() -> u16 {
    8883
}
fn ftps_port() -> u16 {
    990
}
fn rtsp_port() -> u16 {
    322
}
fn bambu_ca() -> Vec<u8> {
    BAMBU_CA.to_vec()
}

fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    base.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")).join("katana")
}
/// Never shown or logged; returned only to be sent to the verified printer.
pub fn access_code() -> Option<String> {
    let s = fs::read_to_string(config_dir().join("access-code")).ok()?;
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}
pub fn save_access_code(code: &str) -> Result<(), String> {
    let path = config_dir().join("access-code");
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(config_dir())?;
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(code.trim().as_bytes())
    };
    write().map_err(|e| format!("Couldn't save the access code: {e}"))
}

impl Printer {
    pub fn load() -> Option<Self> {
        serde_json::from_slice(&fs::read(config_dir().join("printer.json")).ok()?).ok()
    }
    pub fn save(&self) -> Result<(), String> {
        fs::create_dir_all(config_dir())
            .and_then(|_| fs::write(config_dir().join("printer.json"), serde_json::to_vec_pretty(self).unwrap()))
            .map_err(|e| format!("Couldn't save the printer: {e}"))
    }

    /// Finds out which printer is at `host`. Sends no access code.
    pub fn identify(host: &str) -> Result<Self, String> {
        let mut p = Self { host: host.trim().into(), serial: String::new(), mqtt: mqtt_port(), ftps: ftps_port(), rtsp: rtsp_port(), ca: bambu_ca() };
        let tls = p.tls(p.mqtt, None)?;
        p.serial = common_name(&tls)?;
        Ok(p)
    }

    /// A verified connection for the camera.
    pub fn video(&self) -> Result<SslStream<TcpStream>, String> {
        self.tls(self.rtsp, None)
    }
    pub fn video_url(&self) -> String {
        format!("rtsps://{}:{}/streaming/live/1", self.host, self.rtsp)
    }

    fn tcp(&self, port: u16) -> Result<TcpStream, String> {
        let unreachable = |e: std::io::Error| format!("Can't reach the printer at {}: {e}", self.host);
        let addr = (self.host.as_str(), port).to_socket_addrs().map_err(unreachable)?.next();
        let s = TcpStream::connect_timeout(&addr.ok_or("Unknown printer address")?, NET_TIMEOUT).map_err(unreachable)?;
        s.set_read_timeout(Some(NET_TIMEOUT)).and_then(|_| s.set_write_timeout(Some(NET_TIMEOUT))).map_err(unreachable)?;
        Ok(s)
    }

    fn tls(&self, port: u16, resume: Option<&SslSessionRef>) -> Result<SslStream<TcpStream>, String> {
        self.secure(self.tcp(port)?, resume)
    }

    fn secure(&self, tcp: TcpStream, resume: Option<&SslSessionRef>) -> Result<SslStream<TcpStream>, String> {
        let setup = || -> Result<_, openssl::error::ErrorStack> {
            let mut store = X509StoreBuilder::new()?;
            for cert in X509::stack_from_pem(&self.ca)? {
                store.add_cert(cert)?;
            }
            let mut b = SslConnector::builder(SslMethod::tls_client())?;
            b.set_cert_store(store.build());
            b.set_max_proto_version(Some(SslVersion::TLS1_2))?;
            // Bambu puts the serial number where a hostname would be; it's checked below.
            let mut c = b.build().configure()?.verify_hostname(false).use_server_name_indication(!self.serial.is_empty());
            if let Some(s) = resume {
                // SAFETY: the session came from a connection made with the same settings.
                unsafe { c.set_session(s)? };
            }
            Ok(c)
        };
        let name = if self.serial.is_empty() { "printer" } else { &self.serial };
        let tls = setup()
            .map_err(|e| e.to_string())?
            .connect(name, tcp)
            .map_err(|e| format!("Couldn't confirm this is a genuine Bambu printer: {e}"))?;
        let found = common_name(&tls)?;
        if !self.serial.is_empty() && found != self.serial {
            return Err(format!("A different printer answered ({found}, expected {}). The access code wasn't sent.", self.serial));
        }
        Ok(tls)
    }

    /// Copies `file` to the printer's storage as `name` and returns the path it was saved at.
    fn upload(&self, code: &str, file: &Path, name: &str, progress: impl Fn(f32)) -> Result<String, String> {
        let data = fs::read(file).map_err(|e| e.to_string())?;
        let mut ftp = Ftp { tls: self.tls(self.ftps, None)?, buf: vec![] };
        ftp.expect(None, "220")?;
        ftp.expect(Some("USER bblp"), "331")?;
        ftp.expect(Some(&format!("PASS {code}")), "230").map_err(|_| "The printer rejected the access code")?;
        for cmd in ["PBSZ 0", "PROT P", "TYPE I"] {
            ftp.expect(Some(cmd), "200")?;
        }
        // Some firmware refuses files in the top folder but takes them in cache/.
        let (path, tcp) = match self.store(&mut ftp, name.to_string()) {
            Err(e) if e.contains(NO_SAVE) => self.store(&mut ftp, format!("cache/{name}"))?,
            r => r?,
        };
        let mut out = self.secure(tcp, ftp.tls.ssl().session())?;
        for (i, chunk) in data.chunks(32 * 1024).enumerate() {
            out.write_all(chunk).map_err(|e| format!("Upload interrupted: {e}"))?;
            progress(((i * 32 * 1024 + chunk.len()) as f32) / data.len() as f32);
        }
        out.flush().map_err(|e| e.to_string())?;
        let _ = out.shutdown();
        drop(out);
        let _ = ftp.tls.get_ref().set_read_timeout(Some(Duration::from_secs(60)));
        ftp.expect(None, "226")?;
        let size = ftp.expect(Some(&format!("SIZE {path}")), "213")?;
        if size[3..].trim() != data.len().to_string() {
            return Err("The file arrived incomplete, so nothing was started".into());
        }
        let _ = ftp.expect(Some("QUIT"), "221");
        Ok(path)
    }

    /// Asks to save a file at `path`, returning it with the connection to send the data on.
    fn store(&self, ftp: &mut Ftp, path: String) -> Result<(String, TcpStream), String> {
        let reply = ftp.expect(Some("PASV"), "227")?;
        let nums: Vec<u16> = reply
            .rsplit_once('(')
            .and_then(|(_, r)| r.split_once(')'))
            .map(|(r, _)| r.split(',').filter_map(|n| n.trim().parse().ok()).collect())
            .unwrap_or_default();
        let [.., hi @ 0..=255, lo @ 0..=255] = nums[..] else { return Err(format!("Unexpected reply: {reply}")) };
        // Always use the printer's known address, not the one in the reply.
        let tcp = self.tcp(hi * 256 + lo)?;
        ftp.expect(Some(&format!("STOR {path}")), "1")?;
        Ok((path, tcp))
    }
}

fn common_name(tls: &SslStream<TcpStream>) -> Result<String, String> {
    let cert = tls.ssl().peer_certificate().ok_or("The printer sent no certificate")?;
    let cn = cert.subject_name().entries_by_nid(Nid::COMMONNAME).next().and_then(|e| e.data().to_string().ok());
    cn.map(|s| s.to_string()).ok_or_else(|| "The printer's certificate has no serial number".into())
}

struct Ftp {
    tls: SslStream<TcpStream>,
    buf: Vec<u8>,
}
impl Ftp {
    fn line(&mut self) -> Result<String, String> {
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let l: Vec<u8> = self.buf.drain(..=i).collect();
                return Ok(String::from_utf8_lossy(&l).trim_end().to_string());
            }
            let mut b = [0; 512];
            match self.tls.read(&mut b) {
                Ok(0) => return Err("The printer closed the file connection".into()),
                Ok(n) => self.buf.extend(&b[..n]),
                Err(e) => return Err(format!("No answer from the printer's file service: {e}")),
            }
        }
    }
    /// Sends `cmd`, if any, and returns the reply if its code starts with `want`.
    fn expect(&mut self, cmd: Option<&str>, want: &str) -> Result<String, String> {
        if let Some(c) = cmd {
            self.tls.write_all(format!("{c}\r\n").as_bytes()).map_err(|e| e.to_string())?;
        }
        loop {
            let l = self.line()?;
            // "230-text" continues; "230 text" ends the reply.
            if l.len() >= 4 && l.as_bytes()[3] == b' ' && l[..3].bytes().all(|b| b.is_ascii_digit()) {
                return if l.starts_with(want) { Ok(l) } else { Err(format!("The printer refused the file: {l}")) };
            }
        }
    }
}

/// The start of our message for the printer's "553 Could not create file".
const NO_SAVE: &str = "The printer refused the file: 553";

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Card {
    #[default]
    Unknown,
    Missing,
    Good,
    Faulty,
    ReadOnly,
}

/// Explains an upload the printer had nowhere to save.
fn no_save(card: Card, firmware: &str) -> String {
    let why = match card {
        Card::Missing => "It reports no microSD card. Put one in, wait a minute and try again.".into(),
        Card::Faulty => "It reports a problem with its microSD card. Format the card on the printer (this erases it) or try another.".into(),
        Card::ReadOnly => "It reports that its microSD card is read-only. Try another card.".into(),
        Card::Good => format!(
            "It reports a working microSD card, so check that the card isn't full and restart the printer. If that doesn't help, its firmware ({}) may be blocking uploads from other apps.",
            if firmware.is_empty() { "version unknown" } else { firmware }
        ),
        Card::Unknown => "Check that it has a microSD card with free space.".into(),
    };
    format!("The printer couldn't save the file, so nothing was printed. {why}")
}

#[derive(Clone, PartialEq, Debug)]
pub struct Tray {
    /// None is the external spool.
    pub slot: Option<u8>,
    pub kind: String,
    pub color: [u8; 3],
}

#[derive(Clone, Default, Debug)]
pub struct Status {
    pub state: String,
    pub job: String,
    pub percent: u64,
    pub minutes_left: u64,
    pub layer: (u64, u64),
    /// Current and target.
    pub nozzle: (f64, f64),
    pub bed: (f64, f64),
    pub chamber: f64,
    pub nozzle_size: String,
    /// What it's doing besides printing, as a number; see `stage`.
    pub stage: i64,
    /// G-code line, if the printer reports it.
    pub line: u64,
    pub error: u64,
    pub trays: Vec<Tray>,
    pub card: Card,
}
impl Status {
    pub fn ready(&self) -> bool {
        matches!(self.state.as_str(), "IDLE" | "FINISH" | "FAILED")
    }
    pub fn busy(&self) -> bool {
        matches!(self.state.as_str(), "PREPARE" | "RUNNING" | "PAUSE" | "SLICING")
    }

    /// What it's doing, if that isn't plain printing.
    pub fn stage(&self) -> Option<&'static str> {
        Some(match self.stage {
            1 => "Levelling the bed",
            2 => "Heating the bed",
            3 => "Checking vibration",
            4 => "Changing filament",
            7 => "Heating the nozzle",
            8 | 19 => "Calibrating flow",
            9 => "Scanning the bed",
            10 => "Inspecting the first layer",
            11 => "Identifying the build plate",
            12 | 18 => "Calibrating the lidar",
            13 => "Homing",
            14 => "Cleaning the nozzle",
            15 => "Checking the nozzle temperature",
            22 => "Unloading filament",
            24 => "Loading filament",
            25 => "Calibrating motor noise",
            29 => "Cooling the chamber",
            5 | 6 | 16 | 17 | 20 | 21 | 23 | 26..=28 | 30 | 32..=35 => "Paused",
            _ => return None,
        })
    }

    fn read(p: &Map<String, Value>) -> Self {
        let v = |k: &str| p.get(k).unwrap_or(&Value::Null);
        let num = |k: &str| v(k).as_f64().or_else(|| v(k).as_str()?.parse().ok()).unwrap_or(0.0);
        let text = |k: &str| v(k).as_str().unwrap_or("").to_string();
        let id = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse().ok());
        let tray = |t: &Value, slot| {
            let kind = t["tray_type"].as_str().filter(|k| !k.is_empty())?.to_string();
            let c = u32::from_str_radix(t["tray_color"].as_str()?.get(..6)?, 16).ok()?;
            Some(Tray { slot, kind, color: [(c >> 16) as u8, (c >> 8) as u8, c as u8] })
        };
        let mut trays = vec![];
        for unit in v("ams")["ams"].as_array().into_iter().flatten() {
            for t in unit["tray"].as_array().into_iter().flatten() {
                if let (Some(u @ 0..=3), Some(n @ 0..=3)) = (id(&unit["id"]), id(&t["id"])) {
                    trays.extend(tray(t, Some((u * 4 + n) as u8)));
                }
            }
        }
        trays.extend(tray(v("vt_tray"), None));
        Self {
            state: text("gcode_state"),
            job: text("subtask_name"),
            percent: num("mc_percent") as u64,
            minutes_left: num("mc_remaining_time") as u64,
            layer: (num("layer_num") as u64, num("total_layer_num") as u64),
            nozzle: (num("nozzle_temper"), num("nozzle_target_temper")),
            bed: (num("bed_temper"), num("bed_target_temper")),
            chamber: num("chamber_temper"),
            stage: v("stg_cur").as_i64().unwrap_or(-1),
            line: num("mc_print_line_number") as u64,
            nozzle_size: v("nozzle_diameter").as_str().map(String::from).unwrap_or_else(|| {
                v("nozzle_diameter").as_f64().map(|n| n.to_string()).unwrap_or_default()
            }),
            error: num("print_error") as u64,
            trays,
            // As OrcaSlicer reads it: two bits of home_flag, or the older yes/no.
            card: match (v("home_flag").as_i64(), v("sdcard").as_bool()) {
                (Some(f), _) if f != 0 => [Card::Missing, Card::Good, Card::Faulty, Card::ReadOnly][(f >> 8 & 3) as usize],
                (_, Some(true)) => Card::Good,
                (_, Some(false)) => Card::Missing,
                _ => Card::Unknown,
            },
        }
    }
}

pub struct Job {
    pub file: PathBuf,
    /// Shown on the printer; also the basis of the uploaded file's name.
    pub name: String,
    pub slot: Option<u8>,
    pub level_bed: bool,
}

pub enum Cmd {
    Print(Job),
    Pause,
    Resume,
    Stop,
    Disconnect,
}

#[derive(Clone, Default)]
pub enum Link {
    #[default]
    Off,
    Connecting,
    On,
    Lost(String),
}

/// What the window shows. Written only by the printer thread.
#[derive(Clone, Default)]
pub struct Shared {
    pub link: Link,
    pub status: Option<Status>,
    /// Upload progress, 0 to 1.
    pub upload: Option<f32>,
    /// Result of the last command: Ok for good news.
    pub note: Option<Result<String, String>>,
}

/// The name the printer will show for a print.
pub fn job_name(name: &str) -> String {
    remote_name(name).trim_end_matches(".gcode.3mf").into()
}

/// Files we upload carry a prefix, so they can't overwrite anyone else's.
fn remote_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(60).collect();
    format!("katana_{clean}.gcode.3mf")
}

/// `path` is where the file is on the printer, and `remote` its name.
fn print_command(job: &Job, path: &str, remote: &str) -> Value {
    json!({ "print": {
        "sequence_id": "0",
        "command": "project_file",
        "param": "Metadata/plate_1.gcode",
        "url": format!("ftp:///{path}"),
        "file": "",
        "md5": "",
        "subtask_name": remote.trim_end_matches(".gcode.3mf"),
        "project_id": "0", "profile_id": "0", "task_id": "0", "subtask_id": "0",
        "bed_type": "auto",
        "timelapse": false,
        // Both spellings are in use, depending on firmware.
        "bed_leveling": job.level_bed,
        "bed_levelling": job.level_bed,
        "auto_bed_leveling": job.level_bed as u8,
        // Off: its test lines use the front 12 mm of the bed, where a model may be.
        "flow_cali": false,
        "extrude_cali_flag": 0,
        "vibration_cali": true,
        "layer_inspect": false,
        "use_ams": job.slot.is_some(),
        "ams_mapping": [job.slot.unwrap_or(0)],
    }})
}

struct Mqtt {
    tls: SslStream<TcpStream>,
    buf: Vec<u8>,
    request: String,
    last_sent: Instant,
    last_heard: Instant,
    firmware: String,
}

fn mqtt_str(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u16).to_be_bytes());
    out.extend(s.as_bytes());
}

impl Mqtt {
    fn open(p: &Printer, code: &str) -> Result<Self, String> {
        let tls = p.tls(p.mqtt, None)?;
        let request = format!("device/{}/request", p.serial);
        let mut m = Self { tls, buf: vec![], request, last_sent: Instant::now(), last_heard: Instant::now(), firmware: String::new() };
        let mut b = vec![];
        mqtt_str(&mut b, "MQTT");
        b.extend([4, 0b1100_0010, 0, 60]); // v3.1.1, name + password + clean session, 60 s keepalive
        mqtt_str(&mut b, &format!("katana-{}", std::process::id()));
        mqtt_str(&mut b, "bblp");
        mqtt_str(&mut b, code);
        m.send(0x10, &b)?;
        match m.packet()? {
            Some((0x20, r)) if r.get(1) == Some(&0) => {}
            Some((0x20, r)) if matches!(r.get(1), Some(4 | 5)) => return Err("The printer rejected the access code".into()),
            _ => return Err("The printer didn't accept the connection".into()),
        }
        let mut b = vec![0, 1];
        mqtt_str(&mut b, &format!("device/{}/report", p.serial));
        b.push(0);
        m.send(0x82, &b)?;
        m.publish(&json!({"info": {"sequence_id": "0", "command": "get_version"}}))?;
        m.publish(&json!({"pushing": {"sequence_id": "0", "command": "pushall"}}))?;
        m.tls.get_ref().set_read_timeout(Some(Duration::from_millis(250))).map_err(|e| e.to_string())?;
        Ok(m)
    }

    fn send(&mut self, head: u8, body: &[u8]) -> Result<(), String> {
        let mut out = vec![head];
        let mut n = body.len();
        loop {
            out.push((n % 128) as u8 | if n > 127 { 128 } else { 0 });
            n /= 128;
            if n == 0 {
                break;
            }
        }
        out.extend(body);
        self.last_sent = Instant::now();
        self.tls.write_all(&out).map_err(|e| format!("Connection lost: {e}"))
    }

    fn publish(&mut self, v: &Value) -> Result<(), String> {
        let mut b = vec![];
        mqtt_str(&mut b, &self.request.clone());
        b.extend(v.to_string().as_bytes());
        self.send(0x30, &b)
    }

    /// The next packet, or None if nothing arrived within the read timeout.
    fn packet(&mut self) -> Result<Option<(u8, Vec<u8>)>, String> {
        loop {
            let (mut len, mut at) = (0usize, 1);
            while let Some(b) = self.buf.get(at) {
                len |= ((b & 127) as usize) << (7 * (at - 1));
                at += 1;
                if b & 128 == 0 {
                    if self.buf.len() >= at + len {
                        let p: Vec<u8> = self.buf.drain(..at + len).collect();
                        return Ok(Some((p[0], p[at..].to_vec())));
                    }
                    break;
                }
                if at > 4 {
                    return Err("The printer sent something unreadable".into());
                }
            }
            let mut b = [0; 16 * 1024];
            match self.tls.read(&mut b) {
                Ok(0) => return Err("The printer closed the connection".into()),
                Ok(n) => {
                    self.buf.extend(&b[..n]);
                    self.last_heard = Instant::now();
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(format!("Connection lost: {e}")),
            }
        }
    }

    /// Handles one incoming message. Returns the printer's reply to a command, if it was one.
    fn poll(&mut self, seen: &mut Map<String, Value>) -> Result<Option<Map<String, Value>>, String> {
        if self.last_sent.elapsed() > Duration::from_secs(20) {
            self.send(0xC0, &[])?;
        }
        if self.last_heard.elapsed() > Duration::from_secs(70) {
            return Err("The printer stopped answering".into());
        }
        let Some((head, body)) = self.packet()? else { return Ok(None) };
        if head & 0xF0 != 0x30 || body.len() < 2 {
            return Ok(None);
        }
        let skip = 2 + u16::from_be_bytes([body[0], body[1]]) as usize + if head & 6 != 0 { 2 } else { 0 };
        let Ok(Value::Object(mut msg)) = serde_json::from_slice(body.get(skip..).unwrap_or(&[])) else { return Ok(None) };
        for part in msg.get("info").and_then(|i| i["module"].as_array()).into_iter().flatten() {
            if part["name"] == "ota" {
                self.firmware = part["sw_ver"].as_str().unwrap_or("").into();
            }
        }
        let Some(Value::Object(print)) = msg.remove("print") else { return Ok(None) };
        if print.get("command").and_then(Value::as_str).is_some_and(|c| c != "push_status") {
            return Ok(Some(print));
        }
        // Reports may hold only what changed.
        seen.extend(print);
        Ok(None)
    }
}

/// Some(Err) if the printer refused the command.
fn refusal(reply: &Map<String, Value>, command: &str) -> Option<String> {
    let text = |k: &str| reply.get(k).and_then(Value::as_str).unwrap_or("").to_lowercase();
    if text("command") != command || !text("result").starts_with("fail") {
        return None;
    }
    let why = text("reason");
    Some(if why.contains("verify") {
        "The printer blocked the command. On its screen, turn on LAN Only Mode and then Developer Mode, and try again.".into()
    } else {
        format!("The printer refused: {}", if why.is_empty() { "no reason given" } else { &why })
    })
}

/// Runs until told to disconnect. `wake` is called whenever `shared` changes.
pub fn run(p: Printer, code: String, rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>, wake: impl Fn()) {
    let set = |f: &dyn Fn(&mut Shared)| {
        f(&mut shared.lock().unwrap());
        wake();
    };
    set(&|s| *s = Shared { link: Link::Connecting, ..Default::default() });
    let mut mqtt = match Mqtt::open(&p, &code) {
        Ok(m) => m,
        Err(e) => return set(&|s| s.link = Link::Lost(e.clone())),
    };
    set(&|s| s.link = Link::On);
    let mut seen = Map::new();
    // The command awaiting an answer, when it was sent, and the job name to look for.
    let mut waiting: Option<(&'static str, Instant, String)> = None;
    loop {
        let done = (|| -> Result<bool, String> {
            match rx.recv_timeout(Duration::from_millis(1)) {
                Ok(Cmd::Disconnect) | Err(RecvTimeoutError::Disconnected) => return Ok(true),
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Cmd::Print(job)) => {
                    if !Status::read(&seen).ready() {
                        set(&|s| s.note = Some(Err("The printer is busy, so nothing was sent".into())));
                        return Ok(false);
                    }
                    set(&|s| (s.upload, s.note) = (Some(0.0), None));
                    let remote = remote_name(&job.name);
                    let sent = p.upload(&code, &job.file, &remote, |f| set(&|s| s.upload = Some(f)));
                    set(&|s| s.upload = None);
                    let path = match sent {
                        Ok(p) => p,
                        Err(e) => {
                            let e = if e.contains(NO_SAVE) { no_save(Status::read(&seen).card, &mqtt.firmware) } else { e };
                            set(&|s| s.note = Some(Err(e.clone())));
                            return Ok(false);
                        }
                    };
                    // Someone may have started a print at the printer during the upload.
                    while mqtt.packet_ready()? {
                        mqtt.poll(&mut seen)?;
                    }
                    if !Status::read(&seen).ready() {
                        set(&|s| s.note = Some(Err("The printer became busy, so the print wasn't started".into())));
                        return Ok(false);
                    }
                    mqtt.publish(&print_command(&job, &path, &remote))?;
                    waiting = Some(("project_file", Instant::now(), remote.trim_end_matches(".gcode.3mf").into()));
                    set(&|s| s.note = Some(Ok("Sent. Waiting for the printer to start…".into())));
                }
                Ok(c) => {
                    let name = match c {
                        Cmd::Pause => "pause",
                        Cmd::Resume => "resume",
                        _ => "stop",
                    };
                    mqtt.publish(&json!({"print": {"sequence_id": "0", "command": name, "param": ""}}))?;
                    waiting = Some((name, Instant::now(), String::new()));
                }
            }
            let reply = mqtt.poll(&mut seen)?;
            let status = Status::read(&seen);
            if let Some((cmd, since, job)) = waiting.clone() {
                let refused = reply.and_then(|r| refusal(&r, cmd));
                let worked = match cmd {
                    "project_file" => status.busy() && status.job == job,
                    "pause" => status.state == "PAUSE",
                    "resume" => status.state == "RUNNING",
                    _ => status.ready(),
                };
                let note = if let Some(e) = refused {
                    Some(Err(e))
                } else if worked {
                    Some(Ok(match cmd { "project_file" => "The print has started", "pause" => "Paused", "resume" => "Resumed", _ => "Stopped" }.to_string()))
                } else if since.elapsed() > Duration::from_secs(45) {
                    Some(Err("The printer hasn't confirmed this. Check its screen before trying again.".into()))
                } else {
                    None
                };
                if let Some(n) = note {
                    waiting = None;
                    set(&|s| s.note = Some(n.clone()));
                }
            }
            if !seen.is_empty() {
                set(&|s| s.status = Some(status.clone()));
            }
            Ok(false)
        })();
        match done {
            Ok(false) => {}
            Ok(true) => return set(&|s| *s = Shared::default()),
            Err(e) => {
                let e = if waiting.is_some() { format!("{e}. Check the printer's screen to see whether it got the last command.") } else { e };
                return set(&|s| *s = Shared { link: Link::Lost(e.clone()), ..Default::default() });
            }
        }
    }
}

impl Mqtt {
    fn packet_ready(&mut self) -> Result<bool, String> {
        if !self.buf.is_empty() {
            return Ok(true);
        }
        let mut b = [0; 16 * 1024];
        match self.tls.read(&mut b) {
            Ok(0) => Err("The printer closed the connection".into()),
            Ok(n) => {
                self.buf.extend(&b[..n]);
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }
}

pub fn start(p: Printer, code: String, shared: Arc<Mutex<Shared>>, wake: impl Fn() + Send + 'static) -> Sender<Cmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || run(p, code, rx, shared, wake));
    tx
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::{io::BufRead, process::{Child, Command, Stdio}};

    /// tests/fake_printer.py, which speaks just enough FTPS and MQTT.
    pub struct Fake(Child, pub Printer, PathBuf);
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = fs::remove_dir_all(&self.2);
        }
    }
    pub fn fake(mode: &str) -> Fake {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("katana-fake-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_printer.py");
        let mut c = Command::new("python3").arg(script).arg(&dir).arg(mode).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(c.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let ports: Vec<u16> = line.split_whitespace().map(|p| p.parse().unwrap()).collect();
        let p = Printer { host: "127.0.0.1".into(), serial: "TEST123".into(), mqtt: ports[0], ftps: ports[1], rtsp: ports[2], ca: fs::read(dir.join("ca.pem")).unwrap() };
        Fake(c, p, dir)
    }
    fn wait(s: &Arc<Mutex<Shared>>, what: &str, ok: impl Fn(&Shared) -> bool) -> Shared {
        for _ in 0..200 {
            let now = s.lock().unwrap().clone();
            if ok(&now) {
                return now;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for {what}");
    }
    fn job(f: &Fake) -> Job {
        let file = f.2.join("local.3mf");
        fs::write(&file, vec![7u8; 300_000]).unwrap();
        Job { file, name: "my cat/../x".into(), slot: Some(2), level_bed: true }
    }

    #[test]
    fn uploads_prints_and_stops() {
        let f = fake("ok");
        let s = Arc::new(Mutex::new(Shared::default()));
        let tx = start(f.1.clone(), "secret".into(), s.clone(), || {});
        let st = wait(&s, "status", |s| s.status.is_some()).status.unwrap();
        assert!(st.ready());
        assert_eq!(st.nozzle_size, "0.4");
        assert_eq!(st.trays, vec![
            Tray { slot: Some(2), kind: "PLA".into(), color: [255, 0, 16] },
            Tray { slot: None, kind: "PETG".into(), color: [0, 0, 0] },
        ]);
        tx.send(Cmd::Print(job(&f))).unwrap();
        wait(&s, "start", |s| matches!(&s.note, Some(Ok(n)) if n.contains("started")));
        assert_eq!(fs::read(f.2.join("katana_my_cat____x.gcode.3mf")).unwrap(), vec![7u8; 300_000]);
        let sent: Value = serde_json::from_slice(&fs::read(f.2.join("command.json")).unwrap()).unwrap();
        assert_eq!(sent["print"]["url"], "ftp:///katana_my_cat____x.gcode.3mf");
        assert_eq!((&sent["print"]["ams_mapping"], &sent["print"]["use_ams"]), (&json!([2]), &json!(true)));
        // Busy now, so a second print must not go out.
        tx.send(Cmd::Print(job(&f))).unwrap();
        wait(&s, "busy", |s| matches!(&s.note, Some(Err(n)) if n.contains("busy")));
        tx.send(Cmd::Stop).unwrap();
        wait(&s, "stop", |s| matches!(&s.note, Some(Ok(n)) if n == "Stopped"));
    }

    /// Run by hand: KATANA_HOST=<ip> cargo test -- --ignored. Sends no access code.
    #[test]
    #[ignore]
    fn identifies_a_real_printer() {
        let p = Printer::identify(&std::env::var("KATANA_HOST").unwrap()).unwrap();
        p.tls(p.ftps, None).unwrap();
        println!("found {}", p.serial);
    }

    #[test]
    fn saves_in_cache_if_the_top_folder_is_refused() {
        let f = fake("cache");
        let s = Arc::new(Mutex::new(Shared::default()));
        let tx = start(f.1.clone(), "secret".into(), s.clone(), || {});
        assert_eq!(wait(&s, "status", |s| s.status.is_some()).status.unwrap().card, Card::Good);
        tx.send(Cmd::Print(job(&f))).unwrap();
        wait(&s, "start", |s| matches!(&s.note, Some(Ok(n)) if n.contains("started")));
        assert_eq!(fs::read(f.2.join("cache/katana_my_cat____x.gcode.3mf")).unwrap().len(), 300_000);
        let sent: Value = serde_json::from_slice(&fs::read(f.2.join("command.json")).unwrap()).unwrap();
        assert_eq!(sent["print"]["url"], "ftp:///cache/katana_my_cat____x.gcode.3mf");
    }

    #[test]
    fn explains_a_missing_card() {
        let f = fake("nosave");
        let s = Arc::new(Mutex::new(Shared::default()));
        let tx = start(f.1.clone(), "secret".into(), s.clone(), || {});
        wait(&s, "status", |s| s.status.is_some());
        tx.send(Cmd::Print(job(&f))).unwrap();
        wait(&s, "refusal", |s| matches!(&s.note, Some(Err(n)) if n.contains("no microSD card")));
        assert!(!f.2.join("command.json").exists(), "a print was started without its file");
    }

    #[test]
    fn explains_blocked_commands() {
        let f = fake("blocked");
        let s = Arc::new(Mutex::new(Shared::default()));
        let tx = start(f.1.clone(), "secret".into(), s.clone(), || {});
        wait(&s, "status", |s| s.status.is_some());
        tx.send(Cmd::Print(job(&f))).unwrap();
        wait(&s, "refusal", |s| matches!(&s.note, Some(Err(n)) if n.contains("Developer Mode")));
    }

    #[test]
    fn wrong_code_and_wrong_printer() {
        let f = fake("id");
        let lost = |p: Printer, code: &str| {
            let s = Arc::new(Mutex::new(Shared::default()));
            let _tx = start(p, code.into(), s.clone(), || {});
            match wait(&s, "failure", |s| matches!(s.link, Link::Lost(_))).link {
                Link::Lost(e) => e,
                _ => unreachable!(),
            }
        };
        assert!(lost(f.1.clone(), "nope").contains("access code"));
        fs::remove_file(f.2.join("logins")).unwrap();
        assert!(lost(Printer { serial: "OTHER".into(), ..f.1.clone() }, "secret").contains("different printer"));
        assert!(lost(Printer { ca: bambu_ca(), ..f.1.clone() }, "secret").contains("genuine"));
        assert!(!f.2.join("logins").exists(), "the access code was sent to the wrong printer");
    }
}
