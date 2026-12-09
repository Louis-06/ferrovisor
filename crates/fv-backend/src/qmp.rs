//! Client QMP minimal (JSON ligne à ligne sur socket Unix).

use std::io::{BufRead, BufReader, Read, Write};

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

/// Lit jusqu'à la prochaine réponse `return`/`error` (ignore les événements).
fn read_reply<R: BufRead>(r: &mut R) -> Result<Value, BackendError> {
    loop {
        let v = read_json_line(r)?;
        if let Some(err) = v.get("error") {
            return Err(BackendError::Qmp(err.to_string()));
        }
        if let Some(ret) = v.get("return") {
            return Ok(ret.clone());
        }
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
    let mut reader = BufReader::new(stream);
    let greeting = read_json_line(&mut reader)?;
    if greeting.get("QMP").is_none() {
        return Err(BackendError::Qmp("salutation QMP absente".into()));
    }
    send(reader.get_mut(), "qmp_capabilities", None)?;
    read_reply(&mut reader)?;
    send(reader.get_mut(), command, arguments)?;
    match read_reply(&mut reader) {
        Err(BackendError::Qmp(m)) if command == "quit" && m.contains("connexion fermée") => {
            Ok(Value::Null)
        }
        other => other,
    }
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
}
