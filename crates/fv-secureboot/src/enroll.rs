//! Enrôlement : construit un fichier de variables UEFI avec les clés Ferrovisor et Microsoft.

use serde::Serialize;

use crate::esl::{self, hex};
use crate::guid::{
    global_variable, image_security_database, owner_ferrovisor, owner_microsoft,
    secure_boot_enable, Guid,
};
use crate::keys::FerrovisorCerts;
use crate::ms::{self, MsBundle};
use crate::varstore::{epoch_2010, VarStore, Variable, ATTR_BS, ATTR_NV, ATTR_RT, ATTR_TIME_AUTH};
use crate::SbError;

/// Contenu des variables à enrôler (listes de signatures prêtes à écrire).
#[derive(Debug, Clone)]
pub struct Enrollment {
    pub pk: Vec<u8>,
    pub kek: Vec<u8>,
    pub db: Vec<u8>,
    pub dbx: Vec<u8>,
}

impl Enrollment {
    /// PK = clé Ferrovisor ; KEK = Ferrovisor + Microsoft ; db = Microsoft + certificat de
    /// signature de pilotes Ferrovisor ; dbx = révocations Microsoft.
    pub fn new(fv: &FerrovisorCerts, ms: &MsBundle) -> Self {
        let own = owner_ferrovisor();
        let mso = owner_microsoft();
        let mut kek: Vec<(Guid, &[u8])> = vec![(own, fv.kek.as_slice())];
        kek.extend(ms.kek.iter().map(|c| (mso, c.as_slice())));
        let mut db: Vec<(Guid, &[u8])> = ms.db.iter().map(|c| (mso, c.as_slice())).collect();
        db.push((own, fv.driver.as_slice()));
        Self {
            pk: esl::x509_list(own, &fv.pk),
            kek: esl::x509_lists(&kek),
            db: esl::x509_lists(&db),
            dbx: ms.dbx.clone(),
        }
    }
}

fn auth_var(name: &str, guid: Guid, data: Vec<u8>) -> Variable {
    Variable {
        name: name.into(),
        guid,
        attributes: ATTR_NV | ATTR_BS | ATTR_RT | ATTR_TIME_AUTH,
        timestamp: epoch_2010(),
        data,
    }
}

/// Variables d'amorçage reprises d'un ancien magasin (entrées `Boot####`, ordre, délai) : la
/// VM garde ses entrées de démarrage lors d'un changement de firmware.
fn is_boot_entry(v: &Variable) -> bool {
    v.guid == global_variable()
        && (v.name == "BootOrder"
            || v.name == "Timeout"
            || (v.name.len() == 8
                && v.name.starts_with("Boot")
                && v.name[4..].chars().all(|c| c.is_ascii_hexdigit())))
}

/// Construit les variables d'une VM à partir du modèle vierge du firmware.
///
/// - `enroll = Some(..)` : Secure Boot actif (PK, KEK, db, dbx, `SecureBootEnable`=1) ;
/// - `enroll = None` : modèle vierge = mode « setup », Secure Boot inactif ;
/// - `previous` : ancien magasin dont on reprend les entrées de démarrage.
pub fn build_vars(
    template: &[u8],
    enroll: Option<&Enrollment>,
    previous: Option<&VarStore>,
) -> Result<Vec<u8>, SbError> {
    let mut s = VarStore::parse(template)?;
    if let Some(prev) = previous {
        for v in prev.variables().iter().filter(|v| is_boot_entry(v)) {
            s.set(v.clone())?;
        }
    }
    if let Some(e) = enroll {
        let g = global_variable();
        let db = image_security_database();
        // Ordre d'écriture sans importance : le firmware lit PK pour passer en mode utilisateur.
        s.set(auth_var("dbx", db, e.dbx.clone()))?;
        s.set(auth_var("db", db, e.db.clone()))?;
        s.set(auth_var("KEK", g, e.kek.clone()))?;
        s.set(auth_var("PK", g, e.pk.clone()))?;
        s.set(Variable {
            name: "SecureBootEnable".into(),
            guid: secure_boot_enable(),
            attributes: ATTR_NV | ATTR_BS,
            timestamp: [0; 16],
            data: vec![1],
        })?;
    }
    Ok(s.to_image())
}

/// Un certificat ou une liste, tel que trouvé dans les variables d'une VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SigInfo {
    pub sha256: String,
    pub name: String,
}

/// État Secure Boot lu dans un fichier de variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SbStatus {
    /// PK présente (le firmware est en mode utilisateur).
    pub pk_enrolled: bool,
    /// Secure Boot actif : PK présente et `SecureBootEnable` ≠ 0.
    pub active: bool,
    pub pk: Vec<SigInfo>,
    pub kek: Vec<SigInfo>,
    pub db: Vec<SigInfo>,
    /// Nombre d'entrées de la liste de révocation.
    pub dbx_entries: usize,
}

/// Nom d'un certificat : Microsoft (empreinte connue) ou Ferrovisor (certificats locaux).
pub fn describe(entry: &esl::SigEntry, own: Option<&FerrovisorCerts>) -> SigInfo {
    let sha = entry.sha256_hex();
    let name = if let Some(n) = ms::name_for_sha256(&sha) {
        n.to_string()
    } else if let Some(o) =
        own.filter(|o| entry.data == o.pk || entry.data == o.kek || entry.data == o.driver)
    {
        if entry.data == o.pk {
            "Ferrovisor Platform Key".into()
        } else if entry.data == o.kek {
            "Ferrovisor Key Exchange Key".into()
        } else {
            "Ferrovisor Driver Signing".into()
        }
    } else if entry.owner == owner_ferrovisor() {
        "certificat Ferrovisor (d'une autre installation)".into()
    } else if entry.is_x509() {
        format!("certificat inconnu {}", &sha[..12])
    } else {
        format!("signature {}", hex(&entry.data[..entry.data.len().min(6)]))
    };
    SigInfo { sha256: sha, name }
}

pub fn status(image: &[u8], own: Option<&FerrovisorCerts>) -> Result<SbStatus, SbError> {
    let s = VarStore::parse(image)?;
    let g = global_variable();
    let db = image_security_database();
    let list = |name: &str, guid: Guid, only_x509: bool| -> Result<Vec<SigEntry>, SbError> {
        match s.get(name, guid) {
            Some(v) => esl::parse(&v.data).map(|e| {
                e.into_iter()
                    .filter(|x| !only_x509 || x.is_x509())
                    .collect()
            }),
            None => Ok(vec![]),
        }
    };
    use crate::esl::SigEntry;
    let pk = list("PK", g, false)?;
    let enable = s
        .get("SecureBootEnable", secure_boot_enable())
        .map(|v| v.data.first().copied().unwrap_or(0) != 0)
        .unwrap_or(true);
    Ok(SbStatus {
        pk_enrolled: !pk.is_empty(),
        active: !pk.is_empty() && enable,
        pk: pk.iter().map(|e| describe(e, own)).collect(),
        kek: list("KEK", g, false)?
            .iter()
            .map(|e| describe(e, own))
            .collect(),
        db: list("db", db, false)?
            .iter()
            .map(|e| describe(e, own))
            .collect(),
        dbx_entries: list("dbx", db, false)?.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::varstore::tests::fake_image;

    fn bundle() -> (FerrovisorCerts, MsBundle) {
        (
            FerrovisorCerts {
                pk: vec![1; 300],
                kek: vec![2; 310],
                driver: vec![3; 320],
            },
            MsBundle {
                kek: vec![vec![4; 400], vec![5; 410]],
                db: vec![vec![6; 500], vec![7; 510], vec![8; 520]],
                dbx: esl::x509_list(owner_microsoft(), &[9; 40]),
            },
        )
    }

    #[test]
    fn composition_des_variables() {
        let (fv, ms) = bundle();
        let e = Enrollment::new(&fv, &ms);
        assert_eq!(esl::parse(&e.pk).unwrap().len(), 1);
        let kek = esl::parse(&e.kek).unwrap();
        assert_eq!(kek.len(), 3);
        assert_eq!(kek[0].data, fv.kek); // Ferrovisor d'abord
        let db = esl::parse(&e.db).unwrap();
        assert_eq!(db.len(), 4);
        assert_eq!(db.last().unwrap().data, fv.driver);
    }

    #[test]
    fn enrolement_puis_relecture() {
        let (fv, ms) = bundle();
        let e = Enrollment::new(&fv, &ms);
        let tpl = fake_image(true);
        let blank = status(&tpl, Some(&fv)).unwrap();
        assert!(!blank.active && !blank.pk_enrolled);

        let img = build_vars(&tpl, Some(&e), None).unwrap();
        let st = status(&img, Some(&fv)).unwrap();
        assert!(st.active && st.pk_enrolled);
        assert_eq!(st.pk[0].name, "Ferrovisor Platform Key");
        assert_eq!(st.kek.len(), 3);
        assert_eq!(st.db.len(), 4);
        assert_eq!(st.db[3].name, "Ferrovisor Driver Signing");
        assert_eq!(st.dbx_entries, 1);
        assert_eq!(img.len(), tpl.len());
    }

    /// Les certificats fabriqués par `keys` (RustCrypto) sont acceptés tels quels par
    /// l'inscription : listes de signatures X.509, noms retrouvés, état relu.
    #[test]
    fn enrolement_avec_les_certificats_generes_en_rust() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("keys");
        crate::keys::ensure_all(&dir).unwrap();
        let fv = FerrovisorCerts::load(&dir).unwrap();
        let (_, ms) = bundle();
        let e = Enrollment::new(&fv, &ms);
        for l in [&e.pk, &e.kek, &e.db] {
            assert!(esl::parse(l).unwrap().iter().all(|x| x.is_x509()));
        }
        let img = build_vars(&fake_image(true), Some(&e), None).unwrap();
        let st = status(&img, Some(&fv)).unwrap();
        assert!(st.active && st.pk_enrolled);
        assert_eq!(st.pk[0].name, "Ferrovisor Platform Key");
        assert_eq!(st.kek[0].name, "Ferrovisor Key Exchange Key");
        assert_eq!(st.db.last().unwrap().name, "Ferrovisor Driver Signing");
        // Les entrées contiennent exactement les DER écrits sur disque.
        assert_eq!(
            esl::parse(&e.pk).unwrap()[0].data,
            std::fs::read(crate::keys::PK.cert_path(&dir)).unwrap()
        );
    }

    #[test]
    fn secure_boot_coupe_sans_perdre_le_demarrage() {
        let (fv, ms) = bundle();
        let e = Enrollment::new(&fv, &ms);
        let tpl = fake_image(true);
        let mut with_boot = VarStore::parse(&tpl).unwrap();
        for (n, d) in [
            ("Boot0001", vec![1u8, 2]),
            ("BootOrder", vec![1, 0]),
            ("Autre", vec![7]),
        ] {
            with_boot
                .set(Variable {
                    name: n.into(),
                    guid: global_variable(),
                    attributes: ATTR_NV | ATTR_BS | ATTR_RT,
                    timestamp: [0; 16],
                    data: d,
                })
                .unwrap();
        }
        let prev = VarStore::parse(&with_boot.to_image()).unwrap();
        let on = build_vars(&tpl, Some(&e), Some(&prev)).unwrap();
        let s = VarStore::parse(&on).unwrap();
        assert!(s.get("Boot0001", global_variable()).is_some());
        assert!(s.get("BootOrder", global_variable()).is_some());
        assert!(
            s.get("Autre", global_variable()).is_none(),
            "seules les entrées de démarrage sont reprises"
        );
        // retour arrière : modèle vierge + démarrage conservé
        let off = build_vars(&tpl, None, Some(&s)).unwrap();
        let st = status(&off, Some(&fv)).unwrap();
        assert!(!st.active && st.db.is_empty());
        assert!(VarStore::parse(&off)
            .unwrap()
            .get("Boot0001", global_variable())
            .is_some());
    }

    #[test]
    fn secure_boot_enable_a_zero_desactive() {
        let (fv, ms) = bundle();
        let img = build_vars(&fake_image(true), Some(&Enrollment::new(&fv, &ms)), None).unwrap();
        let mut s = VarStore::parse(&img).unwrap();
        s.set(Variable {
            name: "SecureBootEnable".into(),
            guid: secure_boot_enable(),
            attributes: ATTR_NV | ATTR_BS,
            timestamp: [0; 16],
            data: vec![0],
        })
        .unwrap();
        let st = status(&s.to_image(), None).unwrap();
        assert!(st.pk_enrolled && !st.active);
    }
}
