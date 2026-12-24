//! Magasin de variables UEFI d'EDK2 (`QEMU_VARS.fd`) : lecture et écriture hors ligne.
//!
//! Disposition (MdeModulePkg `Variable.h`) : `EFI_FIRMWARE_VOLUME_HEADER` (`_FVH`), puis
//! `VARIABLE_STORE_HEADER` (28 octets), puis les variables alignées sur 4 octets. En-tête d'une
//! variable authentifiée : 60 octets (`StartId` 0x55AA, état `VAR_ADDED` 0x3F, attributs,
//! compteur monotone, horodatage `EFI_TIME`, index de clé, tailles, GUID). Le firmware ne revérifie
//! pas les signatures des variables déjà présentes dans le magasin : la charge utile est donc
//! simplement la liste de signatures, sans l'enveloppe signée (c'est ce que font aussi les outils
//! de virt-firmware).

use crate::guid::Guid;
use crate::SbError;

const FV_SIGNATURE: &[u8; 4] = b"_FVH";
const STORE_HEADER_LEN: usize = 28;
const START_ID: u16 = 0x55AA;
const VAR_ADDED: u8 = 0x3F;
/// Remplacement en cours : encore valable tant que la nouvelle version n'est pas « ajoutée ».
const VAR_IN_TRANSITION: u8 = 0x3E;
const AUTH_HEADER_LEN: usize = 60;
const PLAIN_HEADER_LEN: usize = 32;
const STORE_FORMATTED: u8 = 0x5A;
const STORE_HEALTHY: u8 = 0xFE;

pub const ATTR_NV: u32 = 0x01;
pub const ATTR_BS: u32 = 0x02;
pub const ATTR_RT: u32 = 0x04;
pub const ATTR_TIME_AUTH: u32 = 0x20;

/// `EFI_AUTHENTICATED_VARIABLE_GUID` : magasin au format authentifié (Secure Boot compilé).
fn auth_store_guid() -> Guid {
    Guid::new("aaf32c78-947b-439a-a180-2e144ec37792")
}
/// `EFI_VARIABLE_GUID` : magasin sans variables authentifiées.
fn plain_store_guid() -> Guid {
    Guid::new("ddcf3616-3275-4164-98b6-fe85707ffe7d")
}

/// Une variable lue ou à écrire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub guid: Guid,
    pub attributes: u32,
    /// `EFI_TIME` brut (16 octets) ; seul le format authentifié le conserve.
    pub timestamp: [u8; 16],
    pub data: Vec<u8>,
}

/// Horodatage 2010-01-01 00:00:00 : antérieur à toute mise à jour signée ultérieure
/// (les mises à jour Microsoft portent des dates de 2010 et plus).
pub fn epoch_2010() -> [u8; 16] {
    let mut t = [0u8; 16];
    t[0..2].copy_from_slice(&2010u16.to_le_bytes());
    t[2] = 1;
    t[3] = 1;
    t
}

/// Image de variables : octets d'origine + position du magasin.
#[derive(Debug, Clone)]
pub struct VarStore {
    image: Vec<u8>,
    /// Début du `VARIABLE_STORE_HEADER`.
    store: usize,
    /// Fin (exclue) de la zone de variables.
    end: usize,
    authenticated: bool,
    vars: Vec<Variable>,
}

fn rd32(b: &[u8], o: usize) -> usize {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("4 octets")) as usize
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

impl VarStore {
    /// Analyse une image `QEMU_VARS.fd`.
    pub fn parse(image: &[u8]) -> Result<Self, SbError> {
        let bad = |m: &str| SbError::Format(format!("magasin de variables : {m}"));
        if image.len() < 128 || &image[40..44] != FV_SIGNATURE {
            return Err(bad("en-tête de volume _FVH introuvable"));
        }
        let header_len = u16::from_le_bytes([image[48], image[49]]) as usize;
        let store = header_len;
        if store + STORE_HEADER_LEN > image.len() {
            return Err(bad("en-tête de magasin hors de l'image"));
        }
        let sig = Guid::from_bytes(&image[store..]).ok_or_else(|| bad("signature"))?;
        let authenticated = if sig == auth_store_guid() {
            true
        } else if sig == plain_store_guid() {
            false
        } else {
            return Err(bad("GUID de magasin inconnu"));
        };
        if image[store + 20] != STORE_FORMATTED || image[store + 21] != STORE_HEALTHY {
            return Err(bad("magasin non formaté ou corrompu"));
        }
        let size = rd32(image, store + 16);
        let end = store + size;
        if size < STORE_HEADER_LEN || end > image.len() {
            return Err(bad("taille du magasin incohérente"));
        }
        let mut s = Self {
            image: image.to_vec(),
            store,
            end,
            authenticated,
            vars: Vec::new(),
        };
        s.vars = s.walk()?;
        Ok(s)
    }

    fn header_len(&self) -> usize {
        if self.authenticated {
            AUTH_HEADER_LEN
        } else {
            PLAIN_HEADER_LEN
        }
    }

    /// Parcourt les variables jusqu'à la zone vierge, et renvoie les variables « ajoutées ».
    fn walk(&self) -> Result<Vec<Variable>, SbError> {
        let h = self.header_len();
        let b = &self.image;
        let mut out: Vec<Variable> = Vec::new();
        let mut old: Vec<Variable> = Vec::new();
        let mut p = self.store + STORE_HEADER_LEN;
        while p + h <= self.end && u16::from_le_bytes([b[p], b[p + 1]]) == START_ID {
            let state = b[p + 2];
            let attributes = rd32(b, p + 4) as u32;
            let (timestamp, name_o) = if self.authenticated {
                (b[p + 16..p + 32].try_into().expect("16 octets"), p + 36)
            } else {
                ([0u8; 16], p + 8)
            };
            let name_size = rd32(b, name_o);
            let data_size = rd32(b, name_o + 4);
            let guid = Guid::from_bytes(&b[name_o + 8..]).expect("16 octets");
            let name_start = p + h;
            let data_start = name_start + name_size;
            let next = data_start + data_size;
            if next > self.end {
                return Err(SbError::Format("variable débordant du magasin".into()));
            }
            if matches!(state, VAR_ADDED | VAR_IN_TRANSITION) {
                let name_u16: Vec<u16> = b[name_start..data_start]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|c| *c != 0)
                    .collect();
                let list = if state == VAR_ADDED {
                    &mut out
                } else {
                    &mut old
                };
                list.push(Variable {
                    name: String::from_utf16_lossy(&name_u16),
                    guid,
                    attributes,
                    timestamp,
                    data: b[data_start..next].to_vec(),
                });
            }
            p = align4(next);
        }
        // Mise à jour interrompue par une coupure : l'ancienne version est la seule valable.
        for v in old {
            if !out.iter().any(|o| o.name == v.name && o.guid == v.guid) {
                out.push(v);
            }
        }
        Ok(out)
    }

    pub fn variables(&self) -> &[Variable] {
        &self.vars
    }

    pub fn get(&self, name: &str, guid: Guid) -> Option<&Variable> {
        self.vars.iter().find(|v| v.name == name && v.guid == guid)
    }

    /// Ajoute (ou remplace) une variable. L'ancienne valeur est supprimée du magasin
    /// (réécriture complète : pas de variable « obsolète »).
    pub fn set(&mut self, var: Variable) -> Result<(), SbError> {
        self.vars
            .retain(|v| !(v.name == var.name && v.guid == var.guid));
        self.vars.push(var);
        self.rewrite()
    }

    pub fn remove(&mut self, name: &str, guid: Guid) -> Result<(), SbError> {
        self.vars.retain(|v| !(v.name == name && v.guid == guid));
        self.rewrite()
    }

    /// Réécrit la zone de variables à partir de `self.vars` (zone vierge = 0xFF).
    fn rewrite(&mut self) -> Result<(), SbError> {
        let h = self.header_len();
        let mut p = self.store + STORE_HEADER_LEN;
        self.image[p..self.end].fill(0xFF);
        for v in &self.vars {
            let name: Vec<u8> = v
                .name
                .encode_utf16()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect();
            let total = align4(h + name.len() + v.data.len());
            if p + total > self.end {
                return Err(SbError::Format("magasin de variables plein".into()));
            }
            let b = &mut self.image[p..p + total];
            b.fill(0);
            b[0..2].copy_from_slice(&START_ID.to_le_bytes());
            b[2] = VAR_ADDED;
            b[3] = 0;
            b[4..8].copy_from_slice(&v.attributes.to_le_bytes());
            let name_o = if self.authenticated {
                // MonotonicCount (8) à zéro, puis EFI_TIME, puis PubKeyIndex (4) à zéro.
                b[16..32].copy_from_slice(&v.timestamp);
                36
            } else {
                8
            };
            b[name_o..name_o + 4].copy_from_slice(&(name.len() as u32).to_le_bytes());
            b[name_o + 4..name_o + 8].copy_from_slice(&(v.data.len() as u32).to_le_bytes());
            b[name_o + 8..name_o + 24].copy_from_slice(&v.guid.0);
            b[h..h + name.len()].copy_from_slice(&name);
            b[h + name.len()..h + name.len() + v.data.len()].copy_from_slice(&v.data);
            p += total;
        }
        Ok(())
    }

    pub fn to_image(&self) -> Vec<u8> {
        self.image.clone()
    }
}

/// Modèle de variables synthétique (en-tête de volume minimal + magasin de 16 Kio), pour les
/// tests : le vrai modèle vient de `scripts/build-firmware.sh`.
pub fn synthetic_template(authenticated: bool) -> Vec<u8> {
    let mut img = vec![0xFFu8; 0x10000];
    img[..56].fill(0);
    img[40..44].copy_from_slice(FV_SIGNATURE);
    img[48..50].copy_from_slice(&56u16.to_le_bytes());
    let s = 56;
    let g = if authenticated {
        auth_store_guid()
    } else {
        plain_store_guid()
    };
    img[s..s + 16].copy_from_slice(&g.0);
    img[s + 16..s + 20].copy_from_slice(&0x4000u32.to_le_bytes());
    img[s + 20] = STORE_FORMATTED;
    img[s + 21] = STORE_HEALTHY;
    img[s + 22..s + 28].fill(0);
    img
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::guid::global_variable;

    pub fn fake_image(authenticated: bool) -> Vec<u8> {
        synthetic_template(authenticated)
    }

    fn var(name: &str, data: &[u8]) -> Variable {
        Variable {
            name: name.into(),
            guid: global_variable(),
            attributes: ATTR_NV | ATTR_BS | ATTR_RT | ATTR_TIME_AUTH,
            timestamp: epoch_2010(),
            data: data.to_vec(),
        }
    }

    #[test]
    fn aller_retour_authentifie_et_simple() {
        for auth in [true, false] {
            let mut s = VarStore::parse(&fake_image(auth)).unwrap();
            assert!(s.variables().is_empty());
            s.set(var("PK", &[1, 2, 3])).unwrap();
            s.set(var("KEK", &[9; 17])).unwrap();
            s.set(var("PK", &[4, 5])).unwrap(); // remplacement
            let again = VarStore::parse(&s.to_image()).unwrap();
            assert_eq!(again.variables().len(), 2);
            assert_eq!(again.get("PK", global_variable()).unwrap().data, vec![4, 5]);
            assert_eq!(
                again.get("KEK", global_variable()).unwrap().data,
                vec![9; 17]
            );
            if auth {
                assert_eq!(again.variables()[0].timestamp, epoch_2010());
            }
            let mut again = again;
            again.remove("PK", global_variable()).unwrap();
            assert!(again.get("PK", global_variable()).is_none());
        }
    }

    #[test]
    fn rejette_les_images_invalides() {
        assert!(VarStore::parse(&[0u8; 200]).is_err());
        let mut img = fake_image(true);
        img[56 + 20] = 0;
        assert!(VarStore::parse(&img).is_err());
    }

    #[test]
    fn magasin_plein() {
        let mut s = VarStore::parse(&fake_image(true)).unwrap();
        assert!(s.set(var("Gros", &vec![0u8; 0x5000])).is_err());
    }

    #[test]
    fn mise_a_jour_interrompue_garde_l_ancienne_version() {
        for (states, want) in [([0x3E, 0x3D], "a"), ([0x3E, VAR_ADDED], "b")] {
            let mut s = VarStore::parse(&fake_image(true)).unwrap();
            let first = s.store + STORE_HEADER_LEN;
            s.set(var("X", b"a")).unwrap();
            let len = AUTH_HEADER_LEN + 4 + 1;
            let second = align4(first + len);
            let mut img = s.to_image();
            img.copy_within(first..first + len, second);
            img[second + len - 1] = b'b';
            img[first + 2] = states[0];
            img[second + 2] = states[1];
            let s = VarStore::parse(&img).unwrap();
            assert_eq!(s.variables().len(), 1);
            assert_eq!(s.variables()[0].data, want.as_bytes());
        }
    }
}
