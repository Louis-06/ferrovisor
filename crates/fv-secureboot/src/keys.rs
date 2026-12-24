//! Clés Ferrovisor : PK, KEK et signature de pilotes, générées localement (une fois par
//! installation) dans `~/Library/Application Support/Ferrovisor/keys` (dossier 0700, clés 0600).
//! Jamais dans le dépôt. Les clés privées ne quittent pas ce dossier : seuls les certificats
//! (publics) sont inscrits dans les variables UEFI des VM.

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rand_core::OsRng;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::sha2::Sha256;
use rsa::signature::{Keypair, SignatureEncoding, Signer};
use rsa::RsaPrivateKey;
use x509_cert::der::oid::ObjectIdentifier;
use x509_cert::der::referenced::OwnedToRef;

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

/// Taille des clés RSA (bits).
pub const RSA_BITS: usize = 2048;

fn x509_err(what: &str, e: impl std::fmt::Display) -> SbError {
    SbError::Tool(format!("{what} : {e}"))
}

/// Nom `CN=<cn>, O=Ferrovisor` dans l'ordre DER d'`openssl req` (CN puis O), en UTF8String.
fn subject_name(cn: &str) -> Result<x509_cert::name::Name, SbError> {
    use x509_cert::attr::AttributeTypeAndValue;
    use x509_cert::der::asn1::{SetOfVec, Utf8StringRef};
    use x509_cert::der::{Any, Tag};
    use x509_cert::name::{RdnSequence, RelativeDistinguishedName};
    const CN: x509_cert::der::oid::ObjectIdentifier =
        x509_cert::der::oid::ObjectIdentifier::new_unwrap("2.5.4.3");
    const O: x509_cert::der::oid::ObjectIdentifier =
        x509_cert::der::oid::ObjectIdentifier::new_unwrap("2.5.4.10");
    let rdn = |oid, value: &str| -> Result<RelativeDistinguishedName, SbError> {
        let v = Any::new(
            Tag::Utf8String,
            Utf8StringRef::new(value)
                .map_err(|e| x509_err("nom", e))?
                .as_bytes(),
        )
        .map_err(|e| x509_err("nom", e))?;
        let atv = AttributeTypeAndValue { oid, value: v };
        let set = SetOfVec::try_from(vec![atv]).map_err(|e| x509_err("nom", e))?;
        Ok(RelativeDistinguishedName::from(set))
    };
    Ok(RdnSequence::from(vec![rdn(CN, cn)?, rdn(O, "Ferrovisor")?]))
}

/// Certificat auto-signé SHA-256 / RSA PKCS#1 v1.5 pour `key`, avec les extensions de
/// l'ancien `openssl req -x509` : `basicConstraints` critique, `keyUsage` critique,
/// `subjectKeyIdentifier` (SHA-1 de la clé publique) et, pour la signature de pilotes,
/// `extendedKeyUsage = codeSigning`. Numéro de série aléatoire de 160 bits.
pub fn self_signed_cert(spec: KeySpec, key: &RsaPrivateKey) -> Result<Vec<u8>, SbError> {
    use rand_core::{OsRng, RngCore};
    use x509_cert::der::asn1::{BitString, OctetString};
    use x509_cert::der::Encode;
    use x509_cert::ext::pkix::{
        BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages, SubjectKeyIdentifier,
    };
    use x509_cert::ext::Extension;
    use x509_cert::serial_number::SerialNumber;
    use x509_cert::spki::{DynSignatureAlgorithmIdentifier, SubjectPublicKeyInfoOwned};
    use x509_cert::time::Validity;
    use x509_cert::{Certificate, TbsCertificate, Version};

    let e = |what: &'static str| move |er: x509_cert::der::Error| x509_err(what, er);
    let signing_key = SigningKey::<Sha256>::new(key.clone());
    let spki = SubjectPublicKeyInfoOwned::from_key(signing_key.verifying_key())
        .map_err(|er| x509_err("clé publique", er))?;
    let alg = signing_key
        .signature_algorithm_identifier()
        .map_err(|er| x509_err("algorithme de signature", er))?;

    // Série : 160 bits aléatoires, positifs, sans zéro de tête (20 octets exactement).
    let mut serial = [0u8; 20];
    OsRng.fill_bytes(&mut serial);
    serial[0] = (serial[0] & 0x7F) | 0x40;
    let serial = SerialNumber::new(&serial).map_err(e("numéro de série"))?;

    let mut validity = Validity::from_now(std::time::Duration::from_secs(
        u64::from(spec.days) * 86_400,
    ))
    .map_err(e("validité"))?;
    // RFC 5280 : UTCTime jusqu'en 2049 (comme openssl), GeneralizedTime au-delà.
    validity.not_before = rfc5280_time(validity.not_before).map_err(e("validité"))?;
    validity.not_after = rfc5280_time(validity.not_after).map_err(e("validité"))?;
    let name = subject_name(spec.common_name)?;

    let ext = |oid, critical, value: Vec<u8>| -> Result<Extension, SbError> {
        Ok(Extension {
            extn_id: oid,
            critical,
            extn_value: OctetString::new(value).map_err(e("extension"))?,
        })
    };
    let ku = if spec.code_signing {
        KeyUsages::DigitalSignature.into()
    } else {
        KeyUsages::DigitalSignature | KeyUsages::KeyCertSign
    };
    let ski =
        SubjectKeyIdentifier::try_from(spki.owned_to_ref()).map_err(e("identifiant de clé"))?;
    let mut extensions = vec![
        ext(
            const_oid_bc(),
            true,
            BasicConstraints {
                ca: !spec.code_signing,
                path_len_constraint: None,
            }
            .to_der()
            .map_err(e("basicConstraints"))?,
        )?,
        ext(
            const_oid_ku(),
            true,
            KeyUsage(ku).to_der().map_err(e("keyUsage"))?,
        )?,
        ext(
            const_oid_ski(),
            false,
            ski.to_der().map_err(e("subjectKeyIdentifier"))?,
        )?,
    ];
    if spec.code_signing {
        extensions.push(ext(
            const_oid_eku(),
            false,
            ExtendedKeyUsage(vec![CODE_SIGNING_OID])
                .to_der()
                .map_err(e("extendedKeyUsage"))?,
        )?);
    }
    let tbs = TbsCertificate {
        version: Version::V3,
        serial_number: serial,
        signature: alg.clone(),
        issuer: name.clone(),
        validity,
        subject: name,
        subject_public_key_info: spki,
        issuer_unique_id: None,
        subject_unique_id: None,
        extensions: Some(extensions),
    };
    let tbs_der = tbs.to_der().map_err(e("TBSCertificate"))?;
    let sig = signing_key
        .try_sign(&tbs_der)
        .map_err(|er| x509_err("signature du certificat", er))?;
    let cert = Certificate {
        tbs_certificate: tbs,
        signature_algorithm: alg,
        signature: BitString::from_bytes(&sig.to_bytes()).map_err(e("signature"))?,
    };
    cert.to_der().map_err(e("certificat"))
}

/// Les dates jusqu'en 2049 s'écrivent en `UTCTime` (RFC 5280, 4.1.2.5).
fn rfc5280_time(t: x509_cert::time::Time) -> x509_cert::der::Result<x509_cert::time::Time> {
    use x509_cert::der::asn1::UtcTime;
    use x509_cert::time::Time;
    if let Time::GeneralTime(g) = t {
        let d = g.to_date_time();
        if d.year() <= UtcTime::MAX_YEAR {
            return Ok(Time::UtcTime(UtcTime::from_date_time(d)?));
        }
    }
    Ok(t)
}

fn const_oid_bc() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("2.5.29.19")
}
fn const_oid_ku() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("2.5.29.15")
}
fn const_oid_ski() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("2.5.29.14")
}
fn const_oid_eku() -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap("2.5.29.37")
}
const CODE_SIGNING_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.3");

/// Encode un certificat DER en PEM (`-----BEGIN CERTIFICATE-----`, lignes de 64 colonnes).
pub fn der_to_pem(der: &[u8]) -> Result<String, SbError> {
    x509_cert::der::pem::encode_string("CERTIFICATE", x509_cert::der::pem::LineEnding::LF, der)
        .map_err(|e| x509_err("encodage PEM", e))
}

/// Écrit `bytes` dans `path` en créant le fichier avec le mode `mode` (jamais plus ouvert que
/// prévu, même pour un instant), en remplaçant un éventuel fichier de même nom.
fn write_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), SbError> {
    let _ = fs::remove_file(path);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| SbError::io(format!("création de {}", path.display()), e))?;
    f.write_all(bytes)
        .and_then(|()| f.flush())
        .map_err(|e| SbError::io(format!("écriture de {}", path.display()), e))
}

/// Génère une clé RSA 2048 et son certificat auto-signé (SHA-256) si absents, en Rust pur
/// (RustCrypto : aucun `openssl`). Renvoie `true` si la clé vient d'être créée.
///
/// Une clé privée existante n'est **jamais** remplacée ni réécrite : si le fichier `.key` est là
/// mais pas le certificat DER, seul le certificat est refabriqué à partir de cette clé (une clé
/// illisible est une erreur, pas un motif de régénération). Seul le cas « certificat sans clé »
/// (génération interrompue) repart de zéro.
pub fn ensure_key(dir: &Path, spec: KeySpec) -> Result<bool, SbError> {
    ensure_dir(dir)?;
    // L'app et `fvctl` peuvent demander les clés en même temps : une seule génération à la fois.
    let lock = fs::File::open(dir)
        .map_err(|e| SbError::io(format!("ouverture de {}", dir.display()), e))?;
    // SAFETY: descripteur valide ; le verrou est rendu à sa fermeture.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(SbError::io(
            format!("verrou de {}", dir.display()),
            std::io::Error::last_os_error(),
        ));
    }
    let (key, der, pem) = (spec.key_path(dir), spec.cert_path(dir), spec.pem_path(dir));
    if key.exists() && der.exists() {
        return Ok(false);
    }
    if key.exists() {
        // Clé présente, certificat absent : on garde la clé et on refait le certificat.
        let text = fs::read_to_string(&key)
            .map_err(|e| SbError::io(format!("lecture de {}", key.display()), e))?;
        let private = RsaPrivateKey::from_pkcs8_pem(&text).map_err(|e| {
            SbError::Format(format!(
                "clé privée {} illisible, laissée telle quelle : {e}",
                key.display()
            ))
        })?;
        let cert = self_signed_cert(spec, &private)?;
        write_cert_files(&der, &pem, &cert)?;
        return Ok(false);
    }
    // La clé privée est créée avec les bons droits avant d'y écrire quoi que ce soit.
    let tmp = dir.join(format!(".{}.tmp", spec.id));
    let res = (|| {
        let private = RsaPrivateKey::new(&mut OsRng, RSA_BITS)
            .map_err(|e| x509_err("génération de la clé RSA", e))?;
        let pkcs8 = private
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| x509_err("encodage de la clé", e))?;
        write_new(&tmp, pkcs8.as_bytes(), 0o600)?;
        let cert = self_signed_cert(spec, &private)?;
        write_cert_files(&der, &pem, &cert)?;
        fs::rename(&tmp, &key).map_err(|e| SbError::io("installation de la clé", e))?;
        set_mode(&key, 0o600)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&der);
        let _ = fs::remove_file(&pem);
    }
    res.map(|()| true)
}

fn write_cert_files(der: &Path, pem: &Path, cert: &[u8]) -> Result<(), SbError> {
    write_new(der, cert, 0o644)?;
    write_new(pem, der_to_pem(cert)?.as_bytes(), 0o644)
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
    use rsa::pkcs8::DecodePublicKey;
    use rsa::signature::Verifier;
    use x509_cert::der::{Decode, DecodePem, Encode};
    use x509_cert::Certificate;

    /// Un seul jeu de clés par exécution des tests : la génération RSA est coûteuse en débogage.
    fn shared_keys() -> &'static Path {
        use std::sync::OnceLock;
        static DIR: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
        &DIR.get_or_init(|| {
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("keys");
            ensure_all(&dir).unwrap();
            (t, dir)
        })
        .1
    }

    fn parse(spec: KeySpec) -> Certificate {
        Certificate::from_der(&fs::read(spec.cert_path(shared_keys())).unwrap()).unwrap()
    }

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
        // Aucun fichier temporaire ne reste.
        let mut names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "driver-signing.crt.pem",
                "driver-signing.der",
                "driver-signing.key",
                "kek.crt.pem",
                "kek.der",
                "kek.key",
                "pk.crt.pem",
                "pk.der",
                "pk.key",
            ]
        );
    }

    #[test]
    fn droits_trop_larges_signales() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("keys");
        ensure_all(&dir).unwrap();
        set_mode(&PK.key_path(&dir), 0o644).unwrap();
        assert_eq!(audit_permissions(&dir).len(), 1);
    }

    /// Mêmes extensions que l'ancien `openssl req -x509` : voir `docs/phase-19a.md`.
    #[test]
    fn extensions_identiques_a_l_ancien_openssl() {
        for spec in ALL {
            let c = parse(spec);
            let tbs = &c.tbs_certificate;
            assert_eq!(tbs.version, x509_cert::Version::V3);
            assert_eq!(
                tbs.signature.oid.to_string(),
                "1.2.840.113549.1.1.11",
                "sha256WithRSAEncryption"
            );
            assert_eq!(tbs.signature, c.signature_algorithm);
            // Série : 20 octets positifs.
            let serial = tbs.serial_number.as_bytes();
            assert_eq!(serial.len(), 20, "{serial:02x?}");
            assert_eq!(serial[0] & 0x80, 0);
            // Sujet = émetteur : CN puis O, en UTF8String.
            assert_eq!(tbs.subject, tbs.issuer);
            let rdns: Vec<(String, String)> = tbs
                .subject
                .0
                .iter()
                .map(|r| {
                    let a = r.0.iter().next().unwrap();
                    assert_eq!(
                        x509_cert::der::Tagged::tag(&a.value),
                        x509_cert::der::Tag::Utf8String
                    );
                    (
                        a.oid.to_string(),
                        String::from_utf8(a.value.value().to_vec()).unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                rdns,
                [
                    ("2.5.4.3".to_string(), spec.common_name.to_string()),
                    ("2.5.4.10".to_string(), "Ferrovisor".to_string())
                ]
            );
            // Validité : 3650 jours, en UTCTime (RFC 5280, avant 2050).
            assert!(matches!(
                tbs.validity.not_before,
                x509_cert::time::Time::UtcTime(_)
            ));
            assert!(matches!(
                tbs.validity.not_after,
                x509_cert::time::Time::UtcTime(_)
            ));
            let nb = tbs.validity.not_before.to_unix_duration();
            let na = tbs.validity.not_after.to_unix_duration();
            assert_eq!((na - nb).as_secs(), u64::from(spec.days) * 86_400);
            // Extensions : basicConstraints, keyUsage, subjectKeyIdentifier [, extendedKeyUsage].
            let exts = tbs.extensions.as_ref().unwrap();
            let got: Vec<(String, bool)> = exts
                .iter()
                .map(|e| (e.extn_id.to_string(), e.critical))
                .collect();
            let mut want = vec![
                ("2.5.29.19".to_string(), true),
                ("2.5.29.15".to_string(), true),
                ("2.5.29.14".to_string(), false),
            ];
            if spec.code_signing {
                want.push(("2.5.29.37".to_string(), false));
            }
            assert_eq!(got, want, "{}", spec.id);
            let value = |i: usize| exts[i].extn_value.as_bytes();
            // CA:TRUE = 30 03 01 01 FF ; CA:FALSE = 30 00 (octets exacts d'openssl).
            if spec.code_signing {
                assert_eq!(value(0), [0x30, 0x00]);
                // digitalSignature seul : 03 02 07 80.
                assert_eq!(value(1), [0x03, 0x02, 0x07, 0x80]);
                // codeSigning : SEQUENCE { 1.3.6.1.5.5.7.3.3 }.
                assert_eq!(
                    value(3),
                    [0x30, 0x0A, 0x06, 0x08, 0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03]
                );
            } else {
                assert_eq!(value(0), [0x30, 0x03, 0x01, 0x01, 0xFF]);
                // digitalSignature + keyCertSign : 03 02 02 84.
                assert_eq!(value(1), [0x03, 0x02, 0x02, 0x84]);
            }
        }
    }

    #[test]
    fn identifiant_de_cle_signature_et_cle_privee() {
        for spec in ALL {
            let dir = shared_keys();
            let der = fs::read(spec.cert_path(dir)).unwrap();
            let c = Certificate::from_der(&der).unwrap();
            let tbs = &c.tbs_certificate;
            let pubkey = tbs.subject_public_key_info.subject_public_key.raw_bytes();
            // SKI = SHA-1 de la clé publique (méthode 1 de la RFC 5280, `hash` d'openssl).
            let ski = tbs.extensions.as_ref().unwrap()[2].extn_value.as_bytes();
            let mut want = vec![0x04, 20];
            want.extend(sha1_of(pubkey));
            assert_eq!(ski, want);
            // L'auto-signature est valide.
            let vk = rsa::pkcs1v15::VerifyingKey::<Sha256>::from_public_key_der(
                &tbs.subject_public_key_info.to_der().unwrap(),
            )
            .unwrap();
            let sig = rsa::pkcs1v15::Signature::try_from(c.signature.raw_bytes()).unwrap();
            vk.verify(&tbs.to_der().unwrap(), &sig).unwrap();
            // La clé privée du disque (PKCS#8 PEM) correspond au certificat.
            let text = fs::read_to_string(spec.key_path(dir)).unwrap();
            assert!(text.starts_with("-----BEGIN PRIVATE KEY-----\n"), "PKCS#8");
            let key = RsaPrivateKey::from_pkcs8_pem(&text).unwrap();
            assert_eq!(rsa::traits::PublicKeyParts::size(&key) * 8, RSA_BITS);
            let from_key =
                rsa::pkcs8::EncodePublicKey::to_public_key_der(&key.to_public_key()).unwrap();
            assert_eq!(
                from_key.as_bytes(),
                tbs.subject_public_key_info.to_der().unwrap()
            );
            // PEM = DER.
            let pem = fs::read_to_string(spec.pem_path(dir)).unwrap();
            assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
            assert_eq!(Certificate::from_pem(&pem).unwrap().to_der().unwrap(), der);
            assert!(pem.lines().all(|l| l.len() <= 64));
        }
        // Deux clés distinctes : séries et clés publiques différentes.
        let (a, b) = (parse(PK), parse(KEK));
        assert_ne!(
            a.tbs_certificate.serial_number,
            b.tbs_certificate.serial_number
        );
        assert_ne!(
            a.tbs_certificate.subject_public_key_info,
            b.tbs_certificate.subject_public_key_info
        );
    }

    /// SHA-1 minimal (RFC 3174) pour contrôler l'identifiant de clé sans dépendance de plus.
    fn sha1_of(data: &[u8]) -> [u8; 20] {
        let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
        let mut msg = data.to_vec();
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend(((data.len() as u64) * 8).to_be_bytes());
        for chunk in msg.chunks(64) {
            let mut w = [0u32; 80];
            for (i, b) in chunk.chunks(4).enumerate() {
                w[i] = u32::from_be_bytes(b.try_into().unwrap());
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = h;
            for (i, wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | (!b & d), 0x5A827999),
                    20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                    _ => (b ^ c ^ d, 0xCA62C1D6u32),
                };
                let t = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(*wi);
                (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
            }
            for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
                *x = x.wrapping_add(y);
            }
        }
        let mut out = [0u8; 20];
        for (i, v) in h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }

    #[test]
    fn sha1_de_controle() {
        let hex: String = sha1_of(b"abc").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    /// Une clé existante n'est JAMAIS remplacée ni réécrite : ni quand tout est là, ni quand il
    /// manque le certificat, ni quand la clé est illisible.
    #[test]
    fn une_cle_existante_n_est_jamais_regeneree() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("keys");
        ensure_dir(&dir).unwrap();
        // Clé de test : copie d'une clé déjà générée (pas de nouvelle génération RSA).
        let src = shared_keys();
        fs::copy(PK.key_path(src), PK.key_path(&dir)).unwrap();
        set_mode(&PK.key_path(&dir), 0o600).unwrap();
        let key_before = fs::read(PK.key_path(&dir)).unwrap();
        let mtime = fs::metadata(PK.key_path(&dir)).unwrap().modified().unwrap();

        // Clé sans certificat : seul le certificat est refait, avec la même clé publique.
        assert!(!ensure_key(&dir, PK).unwrap());
        assert_eq!(fs::read(PK.key_path(&dir)).unwrap(), key_before);
        assert_eq!(
            fs::metadata(PK.key_path(&dir)).unwrap().modified().unwrap(),
            mtime
        );
        let c = Certificate::from_der(&fs::read(PK.cert_path(&dir)).unwrap()).unwrap();
        assert_eq!(
            c.tbs_certificate.subject_public_key_info,
            parse(PK).tbs_certificate.subject_public_key_info
        );
        assert!(PK.pem_path(&dir).is_file());

        // Tout est là : rien ne bouge.
        let cert_before = fs::read(PK.cert_path(&dir)).unwrap();
        assert!(!ensure_key(&dir, PK).unwrap());
        assert_eq!(fs::read(PK.cert_path(&dir)).unwrap(), cert_before);
        assert_eq!(fs::read(PK.key_path(&dir)).unwrap(), key_before);

        // Clé illisible sans certificat : erreur, clé laissée intacte.
        fs::remove_file(PK.cert_path(&dir)).unwrap();
        fs::write(PK.key_path(&dir), b"pas une cle").unwrap();
        let e = ensure_key(&dir, PK).unwrap_err();
        assert!(e.to_string().contains("illisible"), "{e}");
        assert_eq!(fs::read(PK.key_path(&dir)).unwrap(), b"pas une cle");
        assert!(!PK.cert_path(&dir).exists());
    }

    #[test]
    fn certificat_orphelin_regenere_a_zero() {
        // Génération interrompue : certificat sans clé. Rien à protéger, on repart de zéro.
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("keys");
        ensure_dir(&dir).unwrap();
        fs::write(KEK.cert_path(&dir), b"orphelin").unwrap();
        assert!(ensure_key(&dir, KEK).unwrap());
        assert!(KEK.key_path(&dir).is_file());
        assert!(Certificate::from_der(&fs::read(KEK.cert_path(&dir)).unwrap()).is_ok());
    }
}
