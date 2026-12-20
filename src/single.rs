//! Keeps Katana to one window: a second launch hands its files to the first and quits.
use std::{
    ffi::OsStr,
    io::{ErrorKind, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub enum Launch {
    /// Another window took the files.
    HandedOver,
    /// This is the only window. The listener is None if later launches can't be caught.
    Run(Option<UnixListener>),
}

/// XDG_RUNTIME_DIR is private to this user.
pub fn socket() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| Path::new(&d).join("katana.sock"))
}

pub fn launch(socket: &Path, files: &[PathBuf]) -> Launch {
    match UnixStream::connect(socket) {
        Ok(s) => {
            if hand_over(s, files).is_ok() {
                Launch::HandedOver
            } else {
                Launch::Run(None)
            }
        }
        Err(e) => {
            // Left behind by a window that didn't close cleanly.
            if e.kind() == ErrorKind::ConnectionRefused {
                let _ = std::fs::remove_file(socket);
            }
            Launch::Run(UnixListener::bind(socket).ok())
        }
    }
}

fn hand_over(mut s: UnixStream, files: &[PathBuf]) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(3)))?;
    let list: Vec<&[u8]> = files.iter().map(|f| f.as_os_str().as_bytes()).collect();
    s.write_all(&list.join(&0))?;
    s.shutdown(std::net::Shutdown::Write)?;
    s.read_exact(&mut [0])
}

/// Calls `got` with the files of each later launch, until it returns false.
pub fn listen(l: UnixListener, got: impl Fn(Vec<PathBuf>) -> bool + Send + 'static) {
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut b = vec![];
            if (&mut s).take(1 << 20).read_to_end(&mut b).is_err() {
                continue;
            }
            let files = b.split(|c| *c == 0).map(|f| PathBuf::from(OsStr::from_bytes(f))).filter(|f| f.is_absolute()).collect();
            if !got(files) {
                return;
            }
            let _ = s.write_all(&[1]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_launch_hands_over() {
        let socket = std::env::temp_dir().join(format!("katana-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let files = vec![PathBuf::from("/a b/ü.stl"), PathBuf::from("/c.3mf")];
        let Launch::Run(Some(l)) = launch(&socket, &files) else { panic!("should be the first") };
        let (tx, rx) = std::sync::mpsc::channel();
        listen(l, move |f| tx.send(f).is_ok());
        assert!(matches!(launch(&socket, &files), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), files);
        assert!(matches!(launch(&socket, &[]), Launch::HandedOver));
        assert!(rx.recv().unwrap().is_empty());
        std::fs::remove_file(&socket).unwrap();
        // A socket nobody listens on is replaced.
        drop(UnixListener::bind(&socket).unwrap());
        assert!(matches!(launch(&socket, &files), Launch::Run(Some(_))));
        std::fs::remove_file(&socket).unwrap();
    }
}
