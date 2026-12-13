//! Console série de l'invité : sorties (stdout, fichier, socket Unix) et entrées vers le PL011.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::dev::pl011::Pl011;

type Sink = Box<dyn Write + Send>;

/// Console partagée entre les threads de vCPU (sortie) et les threads d'entrée.
#[derive(Default)]
pub struct Console {
    sinks: Mutex<Vec<Sink>>,
    uart: Mutex<Option<Arc<Mutex<Pl011>>>>,
}

impl Console {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Ajoute une destination pour les octets émis par l'invité.
    pub fn add_sink(&self, w: Sink) {
        self.sinks.lock().unwrap().push(w);
    }

    /// Émet un octet vers toutes les destinations ; celles qui échouent sont retirées.
    pub fn put(&self, b: u8) {
        let mut sinks = self.sinks.lock().unwrap();
        sinks.retain_mut(|s| s.write_all(&[b]).and_then(|()| s.flush()).is_ok());
    }

    /// Branche le PL011 courant (rappelé à chaque nouvelle machine après un redémarrage).
    pub fn attach_uart(&self, uart: Arc<Mutex<Pl011>>) {
        *self.uart.lock().unwrap() = Some(uart);
    }

    /// Envoie des octets à l'invité, en attendant la place dans la FIFO du PL011.
    pub fn input(&self, data: &[u8]) {
        let mut rest = data;
        while !rest.is_empty() {
            let uart = self.uart.lock().unwrap().clone();
            if let Some(u) = uart {
                let mut u = u.lock().unwrap();
                let n = u.rx_room().min(rest.len());
                if n > 0 {
                    u.push_rx(&rest[..n]);
                    rest = &rest[n..];
                    continue;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Entrée standard vers l'invité (thread détaché).
    pub fn spawn_stdin(self: &Arc<Self>) {
        let c = self.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let mut stdin = std::io::stdin().lock();
            while let Ok(n) = stdin.read(&mut buf) {
                if n == 0 {
                    break;
                }
                c.input(&buf[..n]);
            }
        });
    }

    /// Écoute sur une socket Unix : chaque client reçoit la sortie et envoie l'entrée.
    pub fn listen_unix(self: &Arc<Self>, path: &Path) -> std::io::Result<()> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        let c = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Ok(out) = stream.try_clone() else {
                    continue;
                };
                c.add_sink(Box::new(out));
                let cc = c.clone();
                std::thread::spawn(move || read_client(stream, &cc));
            }
        });
        Ok(())
    }
}

fn read_client(mut stream: UnixStream, c: &Console) {
    let mut buf = [0u8; 64];
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        c.input(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{MmioDevice, TestIrq};

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn sorties_multiples_et_destination_cassee() {
        let c = Console::new();
        let s = Shared::default();
        c.add_sink(Box::new(s.clone()));
        c.add_sink(Box::new(Broken));
        c.put(b'a');
        c.put(b'b');
        assert_eq!(s.0.lock().unwrap().as_slice(), b"ab");
        assert_eq!(
            c.sinks.lock().unwrap().len(),
            1,
            "la destination cassée est retirée"
        );
    }

    #[test]
    fn entree_vers_le_uart() {
        let c = Console::new();
        let uart = Arc::new(Mutex::new(Pl011::new(
            Box::new(|_| {}),
            Arc::new(TestIrq::default()),
        )));
        c.attach_uart(uart.clone());
        c.input(b"ls\r");
        let mut u = uart.lock().unwrap();
        assert_eq!(u.read(0, 4), u64::from(b'l'));
        assert_eq!(u.read(0, 4), u64::from(b's'));
        assert_eq!(u.read(0, 4), u64::from(b'\r'));
    }

    #[test]
    fn socket_unix_aller_retour() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.sock");
        let c = Console::new();
        let uart = Arc::new(Mutex::new(Pl011::new(
            Box::new(|_| {}),
            Arc::new(TestIrq::default()),
        )));
        c.attach_uart(uart.clone());
        c.listen_unix(&p).unwrap();
        let mut cl = UnixStream::connect(&p).unwrap();
        cl.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        cl.write_all(b"x").unwrap();
        for _ in 0..200 {
            if uart.lock().unwrap().rx_len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(uart.lock().unwrap().rx_len(), 1);
        // Attend l'enregistrement du client côté sortie, puis émet.
        for _ in 0..200 {
            if !c.sinks.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        c.put(b'Z');
        let mut b = [0u8; 1];
        cl.read_exact(&mut b).unwrap();
        assert_eq!(b[0], b'Z');
    }
}
