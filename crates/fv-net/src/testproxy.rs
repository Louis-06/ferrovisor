//! Proxy de test (étape 15d) : SOCKS5 (avec ou sans mot de passe, `CONNECT` et `UDP ASSOCIATE`)
//! et HTTP CONNECT sur le même port, détectés au premier octet. **Écoute sur 127.0.0.1
//! seulement.** Sert aux tests de `egress` et au binaire `fv-testproxy` (essais réels). Le
//! journal ne contient jamais de mot de passe.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct ProxyOpts {
    /// Nom d'utilisateur et mot de passe exigés (SOCKS5 : RFC 1929 ; HTTP : Basic).
    pub auth: Option<(String, String)>,
    /// Refuse `UDP ASSOCIATE`.
    pub no_udp: bool,
    /// Port d'écoute (sinon un port libre).
    pub port: Option<u16>,
    /// Les lignes du journal sont aussi écrites sur la sortie standard.
    pub echo: bool,
    /// Un `CONNECT` SOCKS5 vers cette adresse aboutit sur 127.0.0.1 : le NAT refuse la boucle
    /// locale comme destination d'une VM.
    pub alias: Option<Ipv4Addr>,
}

pub struct TestProxy {
    port: u16,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

struct Ctx {
    opts: ProxyOpts,
    log: Arc<Mutex<Vec<String>>>,
}

impl Ctx {
    fn note(&self, s: String) {
        if self.opts.echo {
            println!("{s}");
            let _ = std::io::stdout().flush();
        }
        self.log.lock().unwrap().push(s);
    }
}

impl TestProxy {
    pub fn start(opts: ProxyOpts) -> std::io::Result<TestProxy> {
        let l = TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            opts.port.unwrap_or(0),
        ))?;
        let port = l.local_addr()?.port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = Arc::new(Ctx {
            opts,
            log: log.clone(),
        });
        let st = stop.clone();
        std::thread::Builder::new()
            .name("testproxy".into())
            .spawn(move || {
                for c in l.incoming() {
                    if st.load(Ordering::Relaxed) {
                        return;
                    }
                    let Ok(c) = c else { continue };
                    let ctx = ctx.clone();
                    let _ = std::thread::Builder::new().spawn(move || {
                        let _ = serve(&ctx, c);
                    });
                }
            })?;
        Ok(TestProxy { port, log, stop })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for TestProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port));
    }
}

fn pipe(a: TcpStream, b: TcpStream) {
    let (Ok(mut a2), Ok(mut b2)) = (a.try_clone(), b.try_clone()) else {
        return;
    };
    let (mut a, mut b) = (a, b);
    let t = std::thread::spawn(move || {
        let _ = std::io::copy(&mut b2, &mut a2);
        let _ = a2.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut a, &mut b);
    let _ = b.shutdown(std::net::Shutdown::Write);
    let _ = t.join();
}

fn serve(ctx: &Ctx, mut c: TcpStream) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut first = [0u8; 1];
    c.read_exact(&mut first)?;
    match first[0] {
        5 => socks5(ctx, c),
        b'C' => http(ctx, c),
        _ => Ok(()),
    }
}

fn socks5(ctx: &Ctx, mut c: TcpStream) -> std::io::Result<()> {
    let mut n = [0u8; 1];
    c.read_exact(&mut n)?;
    let mut methods = vec![0u8; usize::from(n[0])];
    c.read_exact(&mut methods)?;
    let user = if let Some((u, p)) = &ctx.opts.auth {
        if !methods.contains(&2) {
            c.write_all(&[5, 0xff])?;
            return Ok(());
        }
        c.write_all(&[5, 2])?;
        let mut v = [0u8; 2];
        c.read_exact(&mut v)?;
        let mut ub = vec![0u8; usize::from(v[1])];
        c.read_exact(&mut ub)?;
        let mut pl = [0u8; 1];
        c.read_exact(&mut pl)?;
        let mut pb = vec![0u8; usize::from(pl[0])];
        c.read_exact(&mut pb)?;
        if ub != u.as_bytes() || pb != p.as_bytes() {
            c.write_all(&[1, 1])?;
            ctx.note("SOCKS5 authentification refusée".into());
            return Ok(());
        }
        c.write_all(&[1, 0])?;
        Some(String::from_utf8_lossy(&ub).into_owned())
    } else {
        if !methods.contains(&0) {
            c.write_all(&[5, 0xff])?;
            return Ok(());
        }
        c.write_all(&[5, 0])?;
        None
    };
    let mut h = [0u8; 4];
    c.read_exact(&mut h)?;
    let dst = match h[3] {
        1 => {
            let mut b = [0u8; 6];
            c.read_exact(&mut b)?;
            SocketAddrV4::new(
                Ipv4Addr::new(b[0], b[1], b[2], b[3]),
                u16::from_be_bytes([b[4], b[5]]),
            )
        }
        _ => {
            c.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0])?;
            return Ok(());
        }
    };
    let who = user.map(|u| format!(" user={u}")).unwrap_or_default();
    match h[1] {
        1 => {
            ctx.note(format!("SOCKS5 CONNECT {dst}{who}"));
            let mut real = dst;
            if Some(*dst.ip()) == ctx.opts.alias {
                real.set_ip(Ipv4Addr::LOCALHOST);
            }
            match TcpStream::connect_timeout(&SocketAddr::V4(real), Duration::from_secs(5)) {
                Ok(up) => {
                    c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
                    c.set_read_timeout(None)?;
                    pipe(c, up);
                }
                Err(_) => {
                    c.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])?;
                }
            }
        }
        3 => {
            if ctx.opts.no_udp {
                ctx.note("SOCKS5 UDP ASSOCIATE refusé".into());
                c.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])?;
                return Ok(());
            }
            ctx.note(format!("SOCKS5 UDP ASSOCIATE{who}"));
            let u = UdpSocket::bind("127.0.0.1:0")?;
            let port = u.local_addr()?.port();
            let mut r = vec![5, 0, 0, 1, 127, 0, 0, 1];
            r.extend_from_slice(&port.to_be_bytes());
            c.write_all(&r)?;
            c.set_read_timeout(None)?;
            let done = Arc::new(AtomicBool::new(false));
            let d2 = done.clone();
            let c2 = c.try_clone()?;
            std::thread::spawn(move || {
                let mut b = [0u8; 16];
                let mut c2 = c2;
                while let Ok(n) = c2.read(&mut b) {
                    if n == 0 {
                        break;
                    }
                }
                d2.store(true, Ordering::Relaxed);
            });
            u.set_read_timeout(Some(Duration::from_millis(500)))?;
            let mut client: Option<SocketAddr> = None;
            let mut buf = vec![0u8; 65535];
            while !done.load(Ordering::Relaxed) {
                let Ok((n, from)) = u.recv_from(&mut buf) else {
                    continue;
                };
                if client.is_none() || client == Some(from) {
                    client = Some(from);
                    if n > 10 && buf[3] == 1 {
                        let d = SocketAddrV4::new(
                            Ipv4Addr::new(buf[4], buf[5], buf[6], buf[7]),
                            u16::from_be_bytes([buf[8], buf[9]]),
                        );
                        ctx.note(format!("SOCKS5 UDP {d} ({} octets)", n - 10));
                        let _ = u.send_to(&buf[10..n], d);
                    }
                } else if let (Some(cl), SocketAddr::V4(f)) = (client, from) {
                    let mut p = vec![0, 0, 0, 1];
                    p.extend_from_slice(&f.ip().octets());
                    p.extend_from_slice(&f.port().to_be_bytes());
                    p.extend_from_slice(&buf[..n]);
                    let _ = u.send_to(&p, cl);
                }
            }
        }
        _ => {
            c.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])?;
        }
    }
    Ok(())
}

fn http(ctx: &Ctx, mut c: TcpStream) -> std::io::Result<()> {
    let mut head = vec![b'C'];
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 {
            return Ok(());
        }
        c.read_exact(&mut b)?;
        head.push(b[0]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let line = text.lines().next().unwrap_or("");
    let mut it = line.split_whitespace();
    let (m, target) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    if m != "CONNECT" {
        c.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")?;
        return Ok(());
    }
    let mut who = String::new();
    if let Some((u, p)) = &ctx.opts.auth {
        let want = format!(
            "Basic {}",
            crate::egress::base64_for_test(format!("{u}:{p}").as_bytes())
        );
        let got = text
            .lines()
            .find_map(|l| l.strip_prefix("Proxy-Authorization:"))
            .map(|v| v.trim().to_string());
        if got.as_deref() != Some(want.as_str()) {
            ctx.note("HTTP authentification refusée".into());
            c.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\n\r\n")?;
            return Ok(());
        }
        who = format!(" user={u}");
    }
    ctx.note(format!("HTTP CONNECT {target}{who}"));
    let Ok(dst) = target.parse::<SocketAddrV4>() else {
        c.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n")?;
        return Ok(());
    };
    match TcpStream::connect_timeout(&SocketAddr::V4(dst), Duration::from_secs(5)) {
        Ok(up) => {
            c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
            c.set_read_timeout(None)?;
            pipe(c, up);
        }
        Err(_) => {
            c.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")?;
        }
    }
    Ok(())
}
