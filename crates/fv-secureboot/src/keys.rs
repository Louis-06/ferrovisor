//! Clés Ferrovisor : PK, KEK et signature de pilotes, générées localement (une fois par
//! installation) dans `~/Library/Application Support/Ferrovisor/keys` (dossier 0700, clés 0600).
//! Jamais dans le dépôt. Les clés privées ne quittent pas ce dossier : seuls les certificats
//! (publics) sont inscrits dans les variables UEFI des VM.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::SbError;

/// Dossier des clés (`<données>/keys`).
pub fn keys_dir() -> PathBuf {
    fv_config::data_root().join("keys")
}

/// Une clé Ferrovisor : nom de fichier, sujet du certificat, durée de validité, usage.
#[derive(Debug, Clone, Copy)]
pub struct KeySpec {
    pub id: &'static str,
    pub common_name: &'static str,
    pub days: u32,
    /// Ajoute l'usage « signature de code » (certificat de pilotes).
    pub code_signing: bool,
}

pub const PK: KeySpec = KeySpec {
    id: "pk",
    common_name: "Ferrovisor Platform Key",
    days: 3650,
    code_signing: false,
};
pub const KEK: KeySpec = KeySpec {
    id: "kek",
    common_name: "Ferrovisor Key Exchange Key",
    days: 3650,
    code_signing: false,
};
pub const DRIVER: KeySpec = KeySpec {
    id: "driver-signing",
    common_name: "Ferrovisor Driver Signing",
    days: 3650,
    code_signing: true,
};
pub const ALL: [KeySpec; 3] = [PK, KEK, DRIVER];

impl KeySpec {
    pub fn key_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.key", self.id))
    }
    /// Certificat DER (c'est lui qui entre dans les listes de signatures).
    pub fn cert_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.der", self.id))
    }
    /// Certificat PEM (pratique pour `signtool`, `openssl`).
    pub fn pem_path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.crt.pem", self.id))
    }
}

/// Le binaire `openssl` à utiliser (Homebrew de préférence, sinon celui de macOS).
pub fn openssl() -> PathBuf {
    for p in [
        "/opt/homebrew/opt/openssl@3/bin/openssl",
        "/usr/bin/openssl",
    ] {
        if Path::new(p).is_file() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("openssl")
}

fn run(cmd: &mut Command, what: &str) -> Result<(), SbError> {
    let out = cmd
        .output()
        .map_err(|e| SbError::Tool(format!("{what} : lancement impossible ({e})")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(SbError::Tool(format!(
            "{what} : {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

fn set_mode(p: &Path, mode: u32) -> Result<(), SbError> {
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
        .map_err(|e| SbError::io(format!("permissions de {}", p.display()), e))
}

/// Crée le dossier des clés en 0700.
pub fn ensure_dir(dir: &Path) -> Result<(), SbError> {
    fs::create_dir_all(dir)
        .map_err(|e| SbError::io(format!("création de {}", dir.display()), e))?;
    set_mode(dir, 0o700)
}

/// Génère une clé RSA 2048 et son certificat auto-signé (SHA-256) si absents. Renvoie `true` si
/// la clé vient d'être créée. Ne remplace jamais une clé existante.
pub fn ensure_key(dir: &Path, spec: KeySpec) -> Result<bool, SbError> {
    ensure_dir(dir)?;
    let (key, der, pem) = (spec.key_path(dir), spec.cert_path(dir), spec.pem_path(dir));
    if key.exists() && der.exists() {
        return Ok(false);
    }
    let tmp = dir.join(format!(".{}.tmp", spec.id));
    let cfg = dir.join(format!(".{}.cnf", spec.id));
    let eku = if spec.code_signing {
        "extendedKeyUsage = codeSigning\n"
    } else {
        ""
    };
    let ku = if spec.code_signing {
        "keyUsage = critical, digitalSignature"
    } else {
        "keyUsage = critical, digitalSignature, keyCertSign"
    };
    let config = format!(
        "[req]\ndistinguished_name = dn\nprompt = no\nx509_extensions = ext\n\
         [dn]\nCN = {}\nO = Ferrovisor\n\
         [ext]\nbasicConstraints = critical, CA:{}\n{ku}\nsubjectKeyIdentifier = hash\n{eku}",
        spec.common_name,
        if spec.code_signing { "FALSE" } else { "TRUE" },
    );
    // La clé privée est créée avec les bons droits avant d'y écrire quoi que ce soit.
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| SbError::io(format!("création de {}", tmp.display()), e))?;
    f.flush().ok();
    drop(f);
    let ssl = openssl();
    let res = (|| {
        fs::write(&cfg, config).map_err(|e| SbError::io("écriture de la configuration", e))?;
        run(
            Command::new(&ssl)
                .args([
                    "genpkey",
                    "-algorithm",
                    "RSA",
                    "-pkeyopt",
                    "rsa_keygen_bits:2048",
                    "-out",
                ])
                .arg(&tmp),
            "openssl genpkey",
        )?;
        set_mode(&tmp, 0o600)?;
        run(
            Command::new(&ssl)
                .args(["req", "-new", "-x509", "-sha256", "-days"])
                .arg(spec.days.to_string())
                .arg("-key")
                .arg(&tmp)
                .arg("-config")
                .arg(&cfg)
                .args(["-outform", "DER", "-out"])
                .arg(&der),
            "openssl req",
        )?;
        run(
            Command::new(&ssl)
                .args(["x509", "-inform", "DER", "-in"])
                .arg(&der)
                .args(["-out"])
                .arg(&pem),
            "openssl x509",
        )?;
        fs::rename(&tmp, &key).map_err(|e| SbError::io("installation de la clé", e))?;
        set_mode(&key, 0o600)?;
        set_mode(&der, 0o644)?;
        set_mode(&pem, 0o644)
    })();
    let _ = fs::remove_file(&cfg);
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&der);
        let _ = fs::remove_file(&pem);
    }
    res.map(|()| true)
}

/// Génère toutes les clés manquantes ; renvoie les identifiants créés.
pub fn ensure_all(dir: &Path) -> Result<Vec<&'static str>, SbError> {
    let mut created = Vec::new();
    for spec in ALL {
        if ensure_key(dir, spec)? {
            created.push(spec.id);
        }
    }
    Ok(created)
}

/// Les certificats publics Ferrovisor (DER).
#[derive(Debug, Clone)]
pub struct FerrovisorCerts {
    pub pk: Vec<u8>,
    pub kek: Vec<u8>,
    pub driver: Vec<u8>,
}

impl FerrovisorCerts {
    pub fn load(dir: &Path) -> Result<Self, SbError> {
        let rd = |s: KeySpec| {
            let p = s.cert_path(dir);
            fs::read(&p).map_err(|_| {
                SbError::Missing(format!(
                    "clé Ferrovisor « {} » absente ({}) : `fvctl firmware keys init`",
                    s.id,
                    p.display()
                ))
            })
        };
        Ok(Self {
            pk: rd(PK)?,
            kek: rd(KEK)?,
            driver: rd(DRIVER)?,
        })
    }
}

/// Vérifie les droits des clés privées (0600) et du dossier (0700) ; renvoie les écarts.
pub fn audit_permissions(dir: &Path) -> Vec<String> {
    let mut issues = Vec::new();
    let mode = |p: &Path| fs::metadata(p).map(|m| m.permissions().mode() & 0o777).ok();
    if let Some(m) = mode(dir).filter(|m| m & 0o077 != 0) {
        issues.push(format!("{} : droits {m:o} (attendu 700)", dir.display()));
    }
    for s in ALL {
        let k = s.key_path(dir);
        if let Some(m) = mode(&k).filter(|m| m & 0o077 != 0) {
            issues.push(format!("{} : droits {m:o} (attendu 600)", k.display()));
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_droits_et_idempotence() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("keys");
        let made = ensure_all(&dir).unwrap();
        assert_eq!(made, ["pk", "kek", "driver-signing"]);
        assert!(audit_permissions(&dir).is_empty());
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let k = PK.key_path(&dir);
        assert_eq!(
            fs::metadata(&k).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let before = fs::read(PK.cert_path(&dir)).unwrap();
        assert!(ensure_all(&dir).unwrap().is_empty());
        assert_eq!(before, fs::read(PK.cert_path(&dir)).unwrap());
        let c = FerrovisorCerts::load(&dir).unwrap();
        assert_ne!(c.pk, c.kek);
        // la clé privée n'est jamais dans le certificat
        assert!(!String::from_utf8_lossy(&c.pk).contains("PRIVATE"));
    }

    #[test]
    fn droits_trop_larges_signales() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("keys");
        ensure_all(&dir).unwrap();
        set_mode(&PK.key_path(&dir), 0o644).unwrap();
        assert_eq!(audit_permissions(&dir).len(), 1);
    }
}
