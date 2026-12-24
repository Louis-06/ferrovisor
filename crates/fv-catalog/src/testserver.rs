//! Petit serveur HTTP local (127.0.0.1 uniquement) pour tester le téléchargement sans réseau :
//! sert les fichiers d'un dossier avec `Range`, et sait injecter des pannes (statut d'erreur,
//! coupure en cours de route, `Range` ignoré, page de blocage). Réservé aux tests.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Panne injectée pour un nom de fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Répond toujours avec ce statut (403, 404, 500…).
    Status(u16),
    /// Coupe la connexion après `n` octets de corps, une seule fois.
    CutOnce(u64),
    /// Coupe chaque connexion après `n` octets de corps.
    CutAlways(u64),
    /// Ignore `Range` : répond 200 avec tout le fichier.
    IgnoreRange,
    /// Répond 200 avec une courte page HTML (comme une page de blocage anti-robots).
    Html,
}

#[derive(Default)]
struct State {
    faults: HashMap<String, Fault>,
    /// (nom, début de plage demandé)
    requests: Vec<(String, Option<u64>)>,
}

pub struct TestServer {
    port: u16,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<State>>,
    thread: Option<JoinHandle<()>>,
}

impl TestServer {
    /// Démarre un serveur sur un port libre de 127.0.0.1, qui sert les fichiers de `dir`.
    pub fn start(dir: impl Into<PathBuf>) -> Self {
        let dir: PathBuf = dir.into();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(State::default()));
        let (s2, st2) = (stop.clone(), state.clone());
        let thread = std::thread::spawn(move || {
            while !s2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((conn, _)) => {
                        let (d, st) = (dir.clone(), st2.clone());
                        std::thread::spawn(move || {
                            let _ = serve(conn, &d, &st);
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Self {
            port,
            stop,
            state,
            thread: Some(thread),
        }
    }

    /// `http://127.0.0.1:PORT/`
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    pub fn set_fault(&self, name: &str, fault: Fault) {
        self.state.lock().unwrap().faults.insert(name.into(), fault);
    }

    pub fn clear_faults(&self) {
        self.state.lock().unwrap().faults.clear();
    }

    /// Requêtes reçues : (nom de fichier, début de plage).
    pub fn requests(&self) -> Vec<(String, Option<u64>)> {
        self.state.lock().unwrap().requests.clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn reply(
    conn: &mut TcpStream,
    status: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    conn.write_all(head.as_bytes())?;
    conn.write_all(body)
}

fn serve(
    mut conn: TcpStream,
    dir: &std::path::Path,
    state: &Arc<Mutex<State>>,
) -> std::io::Result<()> {
    conn.set_nonblocking(false)?;
    conn.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut rd = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    rd.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let name = target.trim_start_matches('/').to_string();
    let mut range: Option<u64> = None;
    loop {
        let mut h = String::new();
        rd.read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("range") {
                range = v
                    .trim()
                    .strip_prefix("bytes=")
                    .and_then(|r| r.split('-').next())
                    .and_then(|n| n.parse().ok());
            }
        }
    }
    let fault = {
        let mut s = state.lock().unwrap();
        s.requests.push((name.clone(), range));
        let f = s.faults.get(&name).copied();
        if matches!(f, Some(Fault::CutOnce(_))) {
            s.faults.remove(&name);
        }
        f
    };
    if name.contains("..") || name.contains('/') || name.is_empty() {
        return reply(&mut conn, "400 Bad Request", &[], b"");
    }
    match fault {
        Some(Fault::Status(c)) => return reply(&mut conn, &format!("{c} Erreur"), &[], b"erreur"),
        Some(Fault::Html) => {
            let body = b"<html>Verification anti-robots</html>";
            return reply(
                &mut conn,
                "200 OK",
                &[("Content-Length", body.len().to_string())],
                body,
            );
        }
        _ => {}
    }
    let path = dir.join(&name);
    let Ok(mut f) = std::fs::File::open(&path) else {
        return reply(&mut conn, "404 Not Found", &[], b"introuvable");
    };
    let total = f.metadata()?.len();
    let (status, start, extra) = match (range, fault) {
        (Some(s), f) if f != Some(Fault::IgnoreRange) => {
            if s >= total {
                return reply(
                    &mut conn,
                    "416 Range Not Satisfiable",
                    &[("Content-Range", format!("bytes */{total}"))],
                    b"",
                );
            }
            (
                "206 Partial Content",
                s,
                Some(format!("bytes {s}-{}/{total}", total - 1)),
            )
        }
        _ => ("200 OK", 0, None),
    };
    f.seek(SeekFrom::Start(start))?;
    let len = total - start;
    let mut head = vec![
        ("Content-Length", len.to_string()),
        ("Accept-Ranges", "bytes".into()),
    ];
    if let Some(cr) = extra {
        head.push(("Content-Range", cr));
    }
    if method == "HEAD" {
        return reply(&mut conn, status, &head, b"");
    }
    let mut h = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in &head {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    conn.write_all(h.as_bytes())?;
    let mut remaining = match fault {
        Some(Fault::CutOnce(n) | Fault::CutAlways(n)) => n.min(len),
        _ => len,
    };
    let mut buf = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let n = f.read(&mut buf[..remaining.min(64 * 1024) as usize])?;
        if n == 0 {
            break;
        }
        conn.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}
