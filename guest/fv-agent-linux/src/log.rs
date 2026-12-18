//! Journal de l'agent : stderr (le journal systemd lit le préfixe `<N>` de syslog) et un tampon
//! circulaire repris par le diagnostic.

use std::collections::VecDeque;
use std::sync::Mutex;

const KEEP: usize = 200;

static RING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

fn level_prefix(level: &str) -> &'static str {
    match level {
        "ERROR" => "<3>",
        "WARN" => "<4>",
        "DEBUG" => "<7>",
        _ => "<6>",
    }
}

pub fn log(level: &str, text: &str) {
    eprintln!("{}{text}", level_prefix(level));
    let mut ring = RING.lock().unwrap_or_else(|p| p.into_inner());
    if ring.len() >= KEEP {
        ring.pop_front();
    }
    ring.push_back(format!("[{level}] {text}"));
}

/// Les `n` dernières lignes du journal de l'agent.
pub fn recent(n: usize) -> Vec<String> {
    let ring = RING.lock().unwrap_or_else(|p| p.into_inner());
    let skip = ring.len().saturating_sub(n);
    ring.iter().skip(skip).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tampon_circulaire() {
        for i in 0..(KEEP + 10) {
            log("INFO", &format!("ligne {i}"));
        }
        let r = recent(KEEP + 50);
        assert!(r.len() <= KEEP);
        assert!(r.last().unwrap().ends_with(&format!("ligne {}", KEEP + 9)));
        assert_eq!(recent(2).len(), 2);
    }
}
