//! Objets Secure Boot officiels de Microsoft : certificats (KEK, db) et liste de révocation dbx.
//!
//! Téléchargés depuis les URL officielles (go.microsoft.com / www.microsoft.com/pkiops) et
//! **vérifiés par empreinte SHA-256 inscrite dans le dépôt** : un fichier modifié est refusé.
//! Les certificats ne sont pas des exécutables.
//!
//! dbx : la liste de révocation de l'UEFI Forum (uefi.org/revocationlistfile) est derrière un
//! défi anti-robot ; on prend le même fichier `DBXUpdate.bin` (arm64) publié par Microsoft dans
//! `microsoft/secureboot_objects` (étiquette figée).

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::esl::hex;
use crate::SbError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Kek,
    Db,
    Dbx,
}

#[derive(Debug, Clone, Copy)]
pub struct MsObject {
    pub file: &'static str,
    /// Taille exacte attendue, en octets (épinglée avec l'empreinte).
    pub size: u64,
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub role: Role,
}

pub const OBJECTS: [MsObject; 8] = [
    MsObject {
        file: "kek-2011.der",
        size: 1516,
        name: "Microsoft Corporation KEK CA 2011",
        url: "https://go.microsoft.com/fwlink/p/?linkid=321185",
        sha256: "a1117f516a32cefcba3f2d1ace10a87972fd6bbe8fe0d0b996e09e65d802a503",
        role: Role::Kek,
    },
    MsObject {
        file: "kek-2023.der",
        size: 1462,
        name: "Microsoft Corporation KEK 2K CA 2023",
        url: "https://www.microsoft.com/pkiops/certs/microsoft%20corporation%20kek%202k%20ca%202023.crt",
        sha256: "3cd3f0309edae228767a976dd40d9f4affc4fbd5218f2e8cc3c9dd97e8ac6f9d",
        role: Role::Kek,
    },
    MsObject {
        file: "db-windows-production-pca-2011.der",
        size: 1499,
        name: "Microsoft Windows Production PCA 2011",
        url: "https://go.microsoft.com/fwlink/p/?linkid=321192",
        sha256: "e8e95f0733a55e8bad7be0a1413ee23c51fcea64b3c8fa6a786935fddcc71961",
        role: Role::Db,
    },
    MsObject {
        file: "db-windows-uefi-ca-2023.der",
        size: 1454,
        name: "Windows UEFI CA 2023",
        url: "https://www.microsoft.com/pkiops/certs/windows%20uefi%20ca%202023.crt",
        sha256: "076f1fea90ac29155ebf77c17682f75f1fdd1be196da302dc8461e350a9ae330",
        role: Role::Db,
    },
    MsObject {
        file: "db-uefi-ca-2011.der",
        size: 1556,
        name: "Microsoft Corporation UEFI CA 2011",
        url: "https://go.microsoft.com/fwlink/p/?linkid=321194",
        sha256: "48e99b991f57fc52f76149599bff0a58c47154229b9f8d603ac40d3500248507",
        role: Role::Db,
    },
    MsObject {
        file: "db-uefi-ca-2023.der",
        size: 1448,
        name: "Microsoft UEFI CA 2023",
        url: "https://www.microsoft.com/pkiops/certs/microsoft%20uefi%20ca%202023.crt",
        sha256: "f6124e34125bee3fe6d79a574eaa7b91c0e7bd9d929c1a321178efd611dad901",
        role: Role::Db,
    },
    MsObject {
        file: "db-option-rom-uefi-ca-2023.der",
        size: 1459,
        name: "Microsoft Option ROM UEFI CA 2023",
        url: "https://www.microsoft.com/pkiops/certs/microsoft%20option%20rom%20uefi%20ca%202023.crt",
        sha256: "e5be3e64c6e66a281457ecdece0d6d0787577aad2a3a0144262c10c14ba8d8f1",
        role: Role::Db,
    },
    MsObject {
        file: "dbx-arm64-v1.7.2.bin",
        size: 4613,
        name: "Liste de révocation dbx (arm64, Microsoft secureboot_objects v1.7.2)",
        url: "https://raw.githubusercontent.com/microsoft/secureboot_objects/v1.7.2/PostSignedObjects/DBX/arm64/DBXUpdate.bin",
        sha256: "ec68522271e9ac6c936c8731ce0d74417f8ed39296e85ab0e5801af195459214",
        role: Role::Dbx,
    },
];

/// Nom lisible d'un certificat Microsoft d'après son empreinte SHA-256.
pub fn name_for_sha256(sha: &str) -> Option<&'static str> {
    OBJECTS
        .iter()
        .find(|o| o.role != Role::Dbx && o.sha256 == sha)
        .map(|o| o.name)
}

/// Dossier de cache des objets Microsoft (publics) : `<clés>/microsoft`.
pub fn cache_dir() -> PathBuf {
    crate::keys::keys_dir().join("microsoft")
}

pub fn sha256_of(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Vérifie qu'un contenu correspond à l'empreinte attendue.
pub fn verify(o: &MsObject, content: &[u8]) -> Result<(), SbError> {
    let got = sha256_of(content);
    if got == o.sha256 {
        Ok(())
    } else {
        Err(SbError::Integrity(format!(
            "{} : empreinte SHA-256 {got} différente de celle attendue {} (fichier modifié ?)",
            o.name, o.sha256
        )))
    }
}

/// Garantit la présence (et l'intégrité) d'un objet dans `dir`, en le téléchargeant au besoin.
/// `offline_dir` : dossier local contenant déjà les fichiers (tests, machine sans réseau).
///
/// Le téléchargement passe par `fv-catalog` (`ureq` + `rustls`, aucun `curl`) : taille et
/// SHA-256 épinglées vérifiées sur un `.part` avant tout renommage, reprise après coupure, trois
/// essais. Un contenu différent est refusé et ne reste jamais dans le cache.
pub fn ensure(o: &MsObject, dir: &Path, offline_dir: Option<&Path>) -> Result<PathBuf, SbError> {
    ensure_with(o, dir, offline_dir, None)
}

/// [`ensure`] avec une base d'URL de test (`http://127.0.0.1:port/`, serveur local seulement) qui
/// remplace l'URL officielle par `<base><nom du fichier>`.
pub fn ensure_with(
    o: &MsObject,
    dir: &Path,
    offline_dir: Option<&Path>,
    test_base: Option<&str>,
) -> Result<PathBuf, SbError> {
    fs::create_dir_all(dir).map_err(|e| SbError::io("création du cache Microsoft", e))?;
    let dest = dir.join(o.file);
    if let Ok(b) = fs::read(&dest) {
        if verify(o, &b).is_ok() {
            return Ok(dest);
        }
        let _ = fs::remove_file(&dest); // fichier corrompu : on recommence
    }
    if let Some(off) = offline_dir {
        let bytes = fs::read(off.join(o.file))
            .map_err(|e| SbError::io(format!("lecture de {}", off.join(o.file).display()), e))?;
        verify(o, &bytes)?;
        let tmp = dir.join(format!(".{}.part", o.file));
        fs::write(&tmp, &bytes).map_err(|e| SbError::io("écriture du cache Microsoft", e))?;
        fs::rename(&tmp, &dest).map_err(|e| SbError::io("installation dans le cache", e))?;
        return Ok(dest);
    }
    let target = fv_catalog::Target {
        file_name: o.file,
        size: o.size,
        checksum: fv_catalog::Checksum::Sha256(o.sha256),
        hint: "",
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let opts = fv_catalog::FetchOptions {
        progress: &|_| {},
        cancel: &cancel,
        test_base: test_base.map(str::to_string),
    };
    fv_catalog::fetch_file(
        &target,
        &fv_catalog::Cache::new(dir),
        &opts,
        &[o.url.to_string()],
    )
    .map_err(|e| match e {
        fv_catalog::CatalogError::Checksum { actual, .. } => SbError::Integrity(format!(
            "{} : empreinte SHA-256 {actual} différente de celle attendue {} (fichier modifié ?)",
            o.name, o.sha256
        )),
        other => SbError::Tool(format!(
            "téléchargement de {} impossible ({}) : {other}",
            o.name, o.url
        )),
    })
}

/// Objets Microsoft vérifiés, prêts à être enrôlés.
#[derive(Debug, Clone)]
pub struct MsBundle {
    pub kek: Vec<Vec<u8>>,
    pub db: Vec<Vec<u8>>,
    /// Liste de signatures dbx (déjà privée de l'enveloppe signée).
    pub dbx: Vec<u8>,
}

pub fn load_all(dir: &Path, offline_dir: Option<&Path>) -> Result<MsBundle, SbError> {
    let mut b = MsBundle {
        kek: vec![],
        db: vec![],
        dbx: vec![],
    };
    for o in &OBJECTS {
        let p = ensure(o, dir, offline_dir)?;
        let bytes =
            fs::read(&p).map_err(|e| SbError::io(format!("lecture de {}", p.display()), e))?;
        match o.role {
            Role::Kek => b.kek.push(bytes),
            Role::Db => b.db.push(bytes),
            Role::Dbx => b.dbx = crate::esl::strip_auth2(&bytes)?.to_vec(),
        }
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empreintes_bien_formees_et_uniques() {
        let mut seen = std::collections::HashSet::new();
        for o in &OBJECTS {
            assert_eq!(o.sha256.len(), 64, "{}", o.name);
            assert!(o.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(seen.insert(o.sha256));
            assert!(o.url.starts_with("https://"));
            assert!(
                o.url.contains("go.microsoft.com")
                    || o.url.contains("www.microsoft.com/pkiops")
                    || o.url.contains("raw.githubusercontent.com/microsoft/")
            );
        }
    }

    #[test]
    fn objet_modifie_refuse_et_hors_ligne() {
        let t = tempfile::tempdir().unwrap();
        let (off, cache) = (t.path().join("off"), t.path().join("cache"));
        fs::create_dir_all(&off).unwrap();
        fs::write(off.join(OBJECTS[0].file), b"pas le bon contenu").unwrap();
        let e = ensure(&OBJECTS[0], &cache, Some(&off)).unwrap_err();
        assert!(matches!(e, SbError::Integrity(_)), "{e}");
        assert!(!cache.join(OBJECTS[0].file).exists());
    }

    /// Objet factice dont le contenu valide est `abc` (SHA-256 connue).
    const ABC: MsObject = MsObject {
        file: "essai.der",
        size: 3,
        name: "essai",
        url: "https://exemple.invalid/essai.der",
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        role: Role::Db,
    };

    #[test]
    fn telechargement_local_verifie_et_repris() {
        use fv_catalog::testserver::{Fault, TestServer};
        let t = tempfile::tempdir().unwrap();
        let (served, cache) = (t.path().join("served"), t.path().join("cache"));
        fs::create_dir_all(&served).unwrap();
        fs::write(served.join("essai.der"), b"abc").unwrap();
        let srv = TestServer::start(&served);
        let base = srv.base_url();

        // Coupure après 1 octet : la reprise (Range) termine le fichier, vérifié par SHA-256.
        srv.set_fault("essai.der", Fault::CutOnce(1));
        let p = ensure_with(&ABC, &cache, None, Some(&base)).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"abc");
        assert!(srv.requests().iter().any(|(_, r)| *r == Some(1)));
        assert!(!cache.join("essai.der.part").exists());

        // Déjà en cache et valide : aucun accès réseau.
        let n = srv.requests().len();
        ensure_with(&ABC, &cache, None, Some(&base)).unwrap();
        assert_eq!(srv.requests().len(), n);

        // Fichier du cache altéré : refait depuis le serveur.
        fs::write(&p, b"xyz").unwrap();
        srv.clear_faults();
        ensure_with(&ABC, &cache, None, Some(&base)).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"abc");
    }

    #[test]
    fn telechargement_corrompu_refuse() {
        use fv_catalog::testserver::{Fault, TestServer};
        let t = tempfile::tempdir().unwrap();
        let (served, cache) = (t.path().join("served"), t.path().join("cache"));
        fs::create_dir_all(&served).unwrap();
        // Même taille, autre contenu : seule l'empreinte peut le détecter.
        fs::write(served.join("essai.der"), b"abd").unwrap();
        let srv = TestServer::start(&served);
        let base = srv.base_url();
        let e = ensure_with(&ABC, &cache, None, Some(&base)).unwrap_err();
        assert!(matches!(e, SbError::Integrity(_)), "{e}");
        assert!(!cache.join("essai.der").exists() && !cache.join("essai.der.part").exists());
        // Page de blocage ou 404 : refusés.
        for f in [Fault::Html, Fault::Status(404)] {
            srv.set_fault("essai.der", f);
            assert!(ensure_with(&ABC, &cache, None, Some(&base)).is_err());
            assert!(!cache.join("essai.der").exists());
        }
        // Taille annoncée différente : refusée sans rien conserver.
        srv.clear_faults();
        fs::write(served.join("essai.der"), b"abcd").unwrap();
        assert!(ensure_with(&ABC, &cache, None, Some(&base)).is_err());
        assert!(!cache.join("essai.der").exists());
        // Une base de test non locale est refusée.
        let e = ensure_with(&ABC, &cache, None, Some("http://exemple.org/")).unwrap_err();
        assert!(e.to_string().contains("serveur local"), "{e}");
    }

    #[test]
    fn tailles_epinglees_plausibles() {
        for o in &OBJECTS {
            assert!(o.size > 1000 && o.size < 10_000, "{}", o.name);
        }
    }

    #[test]
    fn nom_par_empreinte() {
        assert_eq!(
            name_for_sha256(OBJECTS[1].sha256),
            Some("Microsoft Corporation KEK 2K CA 2023")
        );
        assert_eq!(name_for_sha256("00"), None);
    }
}
