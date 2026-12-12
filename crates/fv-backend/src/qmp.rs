//! Client QMP minimal (JSON ligne à ligne sur socket Unix).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::BackendError;

fn read_json_line<R: BufRead>(r: &mut R) -> Result<Value, BackendError> {
    let mut line = String::new();
    let n = r
        .read_line(&mut line)
        .map_err(|e| BackendError::io("lecture QMP", e))?;
    if n == 0 {
        return Err(BackendError::Qmp("connexion fermée par QEMU".into()));
    }
    serde_json::from_str(&line).map_err(|e| BackendError::Qmp(format!("réponse invalide : {e}")))
}

fn send<W: Write>(w: &mut W, cmd: &str, args: Option<&Value>) -> Result<(), BackendError> {
    let mut msg = match args {
        Some(a) => json!({ "execute": cmd, "arguments": a }),
        None => json!({ "execute": cmd }),
    }
    .to_string();
    msg.push('\n');
    w.write_all(msg.as_bytes())
        .and_then(|()| w.flush())
        .map_err(|e| BackendError::io("écriture QMP", e))
}

/// Session QMP : négociation des capacités faite, plusieurs commandes possibles.
///
/// Les événements asynchrones intercalés dans les réponses sont collectés (jamais perdus) et
/// consultables avec [`QmpClient::wait_event`].
pub struct QmpClient<S: Read + Write> {
    reader: BufReader<S>,
    events: VecDeque<Value>,
}

impl<S: Read + Write> QmpClient<S> {
    /// Lit la salutation et négocie les capacités.
    pub fn new(stream: S) -> Result<Self, BackendError> {
        let mut reader = BufReader::new(stream);
        let greeting = read_json_line(&mut reader)?;
        if greeting.get("QMP").is_none() {
            return Err(BackendError::Qmp("salutation QMP absente".into()));
        }
        let mut c = Self {
            reader,
            events: VecDeque::new(),
        };
        c.execute("qmp_capabilities", None)?;
        Ok(c)
    }

    /// Exécute une commande et renvoie son `return`. Les événements reçus entre-temps sont mis
    /// de côté. Pour `quit`, la fermeture de la connexion avant réponse est tolérée.
    pub fn execute(&mut self, command: &str, args: Option<&Value>) -> Result<Value, BackendError> {
        send(self.reader.get_mut(), command, args)?;
        match self.read_reply() {
            Err(BackendError::Qmp(m)) if command == "quit" && m.contains("connexion fermée") => {
                Ok(Value::Null)
            }
            other => other,
        }
    }

    fn read_reply(&mut self) -> Result<Value, BackendError> {
        loop {
            let v = read_json_line(&mut self.reader)?;
            if let Some(err) = v.get("error") {
                return Err(BackendError::Qmp(err.to_string()));
            }
            if let Some(ret) = v.get("return") {
                return Ok(ret.clone());
            }
            if v.get("event").is_some() {
                self.events.push_back(v);
            }
        }
    }

    /// Attend un événement vérifiant `pred(nom, données)` pendant au plus `timeout`.
    /// Le flux doit avoir un délai de lecture court (sinon l'attente peut durer plus longtemps).
    /// Renvoie `Ok(false)` si le délai expire.
    pub fn wait_event(
        &mut self,
        timeout: Duration,
        pred: impl Fn(&str, &Value) -> bool,
    ) -> Result<bool, BackendError> {
        let matches = |v: &Value| {
            pred(
                v.get("event").and_then(Value::as_str).unwrap_or(""),
                v.get("data").unwrap_or(&Value::Null),
            )
        };
        if let Some(i) = self.events.iter().position(matches) {
            self.events.remove(i);
            return Ok(true);
        }
        let start = Instant::now();
        while start.elapsed() < timeout {
            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) => return Err(BackendError::Qmp("connexion fermée par QEMU".into())),
                Ok(_) => {
                    let v: Value = serde_json::from_str(&line)
                        .map_err(|e| BackendError::Qmp(format!("réponse invalide : {e}")))?;
                    if v.get("event").is_some() {
                        if matches(&v) {
                            return Ok(true);
                        }
                        self.events.push_back(v);
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(BackendError::io("lecture QMP", e)),
            }
        }
        Ok(false)
    }
}

impl QmpClient<std::os::unix::net::UnixStream> {
    /// Exécute une commande en joignant un descripteur de fichier au message (`SCM_RIGHTS`) :
    /// c'est ainsi que `getfd` reçoit un descripteur (socket usbredir de l'assistant USB).
    pub fn execute_with_fd(
        &mut self,
        command: &str,
        args: Option<&Value>,
        fd: std::os::fd::RawFd,
    ) -> Result<Value, BackendError> {
        use std::os::fd::AsRawFd;
        let msg = match args {
            Some(a) => json!({ "execute": command, "arguments": a }),
            None => json!({ "execute": command }),
        }
        .to_string();
        fv_usb_proto::wire::send_line(self.reader.get_ref().as_raw_fd(), &msg, Some(fd))
            .map_err(|e| BackendError::io("écriture QMP (descripteur)", e))?;
        self.read_reply()
    }
}

/// Négocie les capacités puis exécute `command` (ex. `system_powerdown`, `quit`).
/// Pour `quit`, QEMU peut fermer la connexion avant de répondre : cela est toléré.
pub fn qmp_execute<S: Read + Write>(stream: S, command: &str) -> Result<Value, BackendError> {
    qmp_execute_with(stream, command, None)
}

/// Comme [`qmp_execute`], avec des arguments pour la commande.
pub fn qmp_execute_with<S: Read + Write>(
    stream: S,
    command: &str,
    arguments: Option<&Value>,
) -> Result<Value, BackendError> {
    QmpClient::new(stream)?.execute(command, arguments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::thread;

    fn fake_server(mut s: UnixStream, reply_to_command: bool) -> thread::JoinHandle<Vec<String>> {
        thread::spawn(move || {
            let mut got = Vec::new();
            s.write_all(b"{\"QMP\":{\"version\":{}}}\n").unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            for i in 0..2 {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let v: Value = serde_json::from_str(&line).unwrap();
                got.push(v["execute"].as_str().unwrap().to_string());
                if i == 0 || reply_to_command {
                    // Un événement parasite avant la réponse.
                    s.write_all(b"{\"event\":\"X\"}\n{\"return\":{}}\n")
                        .unwrap();
                }
            }
            got
        })
    }

    #[test]
    fn echange_nominal() {
        let (a, b) = UnixStream::pair().unwrap();
        let h = fake_server(b, true);
        qmp_execute(a, "system_powerdown").unwrap();
        assert_eq!(h.join().unwrap(), ["qmp_capabilities", "system_powerdown"]);
    }

    #[test]
    fn quit_sans_reponse_toleree() {
        let (a, b) = UnixStream::pair().unwrap();
        let h = fake_server(b, false);
        assert!(qmp_execute(a, "quit").is_ok());
        h.join().unwrap();
    }

    #[test]
    fn erreur_qmp_propagee() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let h = thread::spawn(move || {
            b.write_all(b"{\"QMP\":{}}\n").unwrap();
            let mut r = BufReader::new(b.try_clone().unwrap());
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            b.write_all(b"{\"error\":{\"class\":\"GenericError\"}}\n")
                .unwrap();
        });
        assert!(matches!(qmp_execute(a, "quit"), Err(BackendError::Qmp(_))));
        h.join().unwrap();
    }

    #[test]
    fn evenements_intercales_conserves_et_attendus() {
        let (a, mut b) = UnixStream::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let h = thread::spawn(move || {
            b.write_all(b"{\"QMP\":{}}\n").unwrap();
            let mut r = BufReader::new(b.try_clone().unwrap());
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            b.write_all(b"{\"return\":{}}\n").unwrap();
            l.clear();
            r.read_line(&mut l).unwrap();
            // L'événement arrive AVANT la réponse de la commande.
            b.write_all(
                b"{\"event\":\"DEVICE_DELETED\",\"data\":{\"device\":\"d1\"}}\n{\"return\":{\"ok\":1}}\n",
            )
            .unwrap();
            thread::sleep(Duration::from_millis(150));
            b.write_all(b"{\"event\":\"LATER\",\"data\":{}}\n").unwrap();
            thread::sleep(Duration::from_millis(300));
        });
        let mut c = QmpClient::new(a).unwrap();
        let r = c.execute("device_del", None).unwrap();
        assert_eq!(r["ok"], 1);
        // Événement déjà reçu : trouvé sans lecture.
        assert!(c
            .wait_event(Duration::from_secs(1), |n, d| n == "DEVICE_DELETED"
                && d["device"] == "d1")
            .unwrap());
        // Événement tardif : lu pendant l'attente (le délai de lecture court ne bloque pas).
        assert!(c
            .wait_event(Duration::from_secs(2), |n, _| n == "LATER")
            .unwrap());
        // Jamais reçu : expiration.
        assert!(!c
            .wait_event(Duration::from_millis(100), |n, _| n == "NEVER")
            .unwrap_or(false));
        h.join().unwrap();
    }

    #[test]
    fn commande_avec_descripteur_joint() {
        use std::os::fd::AsRawFd;
        let (a, b) = UnixStream::pair().unwrap();
        let (payload_a, payload_b) = UnixStream::pair().unwrap();
        let h = thread::spawn(move || {
            let mut b = b;
            b.write_all(b"{\"QMP\":{}}\n").unwrap();
            let mut r = BufReader::new(b.try_clone().unwrap());
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            b.write_all(b"{\"return\":{}}\n").unwrap();
            // `getfd` : la ligne et le descripteur arrivent ensemble (SCM_RIGHTS).
            drop(r);
            let (line, fds) =
                fv_usb_proto::wire::recv_line(b.as_raw_fd(), Duration::from_secs(2)).unwrap();
            assert!(String::from_utf8_lossy(&line).contains("\"getfd\""));
            assert_eq!(fds.len(), 1);
            let mut got = UnixStream::from(fds.into_iter().next().unwrap());
            got.write_all(b"ok").unwrap();
            b.write_all(b"{\"return\":{}}\n").unwrap();
        });
        let mut c = QmpClient::new(a).unwrap();
        c.execute_with_fd(
            "getfd",
            Some(&json!({ "fdname": "x" })),
            payload_a.as_raw_fd(),
        )
        .unwrap();
        let mut s = [0u8; 2];
        let mut pb = payload_b;
        std::io::Read::read_exact(&mut pb, &mut s).unwrap();
        assert_eq!(&s, b"ok");
        h.join().unwrap();
    }
}
