//! Écriture (et relecture, pour les tests) du format pcapng : SHB, IDB (une par interface), EPB.
//! Little-endian, horodatage en nanosecondes (`if_tsresol` = 9), lisible par Wireshark et tcpdump.

use std::io::Write;

const SHB: u32 = 0x0A0D_0D0A;
const IDB: u32 = 0x0000_0001;
const EPB: u32 = 0x0000_0006;
const BYTE_ORDER_MAGIC: u32 = 0x1A2B_3C4D;
pub const LINKTYPE_ETHERNET: u16 = 1;

const OPT_END: u16 = 0;
const OPT_COMMENT: u16 = 1;
const SHB_USERAPPL: u16 = 4;
const IF_NAME: u16 = 2;
const IF_DESCRIPTION: u16 = 3;
const IF_TSRESOL: u16 = 9;
const EPB_FLAGS: u16 = 2;

fn pad4(n: usize) -> usize {
    (4 - n % 4) % 4
}

fn opt(out: &mut Vec<u8>, code: u16, val: &[u8]) {
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(&(val.len() as u16).to_le_bytes());
    out.extend_from_slice(val);
    out.extend(std::iter::repeat(0).take(pad4(val.len())));
}

fn end_opts(out: &mut Vec<u8>) {
    out.extend_from_slice(&OPT_END.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
}

fn block(ty: u32, body: &[u8]) -> Vec<u8> {
    let total = 12 + body.len() + pad4(body.len());
    let mut b = Vec::with_capacity(total);
    b.extend_from_slice(&ty.to_le_bytes());
    b.extend_from_slice(&(total as u32).to_le_bytes());
    b.extend_from_slice(body);
    b.extend(std::iter::repeat(0).take(pad4(body.len())));
    b.extend_from_slice(&(total as u32).to_le_bytes());
    b
}

/// Section Header Block.
pub fn section_header(app: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&BYTE_ORDER_MAGIC.to_le_bytes());
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&(-1i64).to_le_bytes());
    opt(&mut body, SHB_USERAPPL, app.as_bytes());
    end_opts(&mut body);
    block(SHB, &body)
}

/// Interface Description Block (Ethernet, horodatage en nanosecondes).
pub fn interface_block(name: &str, descr: &str, snaplen: u32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&LINKTYPE_ETHERNET.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&snaplen.to_le_bytes());
    opt(&mut body, IF_NAME, name.as_bytes());
    if !descr.is_empty() {
        opt(&mut body, IF_DESCRIPTION, descr.as_bytes());
    }
    opt(&mut body, IF_TSRESOL, &[9]);
    end_opts(&mut body);
    block(IDB, &body)
}

/// Direction du paquet pour `epb_flags` : 1 entrant, 2 sortant, 0 inconnue.
pub fn packet_block(
    iface: u32,
    ts_ns: u64,
    data: &[u8],
    orig_len: u32,
    direction: u32,
    comment: Option<&str>,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(32 + data.len() + 32);
    body.extend_from_slice(&iface.to_le_bytes());
    body.extend_from_slice(&((ts_ns >> 32) as u32).to_le_bytes());
    body.extend_from_slice(&(ts_ns as u32).to_le_bytes());
    body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    body.extend_from_slice(&orig_len.to_le_bytes());
    body.extend_from_slice(data);
    body.extend(std::iter::repeat(0).take(pad4(data.len())));
    opt(&mut body, EPB_FLAGS, &(direction & 3).to_le_bytes());
    if let Some(c) = comment {
        opt(&mut body, OPT_COMMENT, c.as_bytes());
    }
    end_opts(&mut body);
    block(EPB, &body)
}

/// Écrit un bloc entier (aide pour les `Write`).
pub fn write_all<W: Write>(w: &mut W, b: &[u8]) -> std::io::Result<()> {
    w.write_all(b)
}

// -- Relecture (tests et vérifications) ------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadPacket {
    pub iface: u32,
    pub ts_ns: u64,
    pub data: Vec<u8>,
    pub orig_len: u32,
    pub flags: u32,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadFile {
    pub app: Option<String>,
    /// (nom, description, snaplen, résolution)
    pub ifaces: Vec<(String, String, u32, u8)>,
    pub packets: Vec<ReadPacket>,
}

fn rd_u32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn rd_u16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn options(mut b: &[u8]) -> Result<Vec<(u16, Vec<u8>)>, String> {
    let mut v = vec![];
    loop {
        let (Some(code), Some(len)) = (rd_u16(b, 0), rd_u16(b, 2)) else {
            return Err("options tronquées".into());
        };
        if code == OPT_END {
            return Ok(v);
        }
        let len = usize::from(len);
        let val = b.get(4..4 + len).ok_or("option plus longue que le bloc")?;
        v.push((code, val.to_vec()));
        b = b
            .get(4 + len + pad4(len)..)
            .ok_or("remplissage d'option manquant")?;
    }
}

/// Relit un fichier pcapng produit par ce module (vérifie la structure : longueurs en tête et en
/// queue de bloc, alignement, ordre SHB/IDB/EPB, interface connue).
pub fn read(mut b: &[u8]) -> Result<ReadFile, String> {
    let mut f = ReadFile::default();
    let mut first = true;
    while !b.is_empty() {
        let ty = rd_u32(b, 0).ok_or("bloc tronqué")?;
        let total = rd_u32(b, 4).ok_or("bloc tronqué")? as usize;
        if total < 12 || total % 4 != 0 || total > b.len() {
            return Err(format!("longueur de bloc invalide ({total})"));
        }
        if rd_u32(b, total - 4) != Some(total as u32) {
            return Err("longueur de fin de bloc différente".into());
        }
        let body = &b[8..total - 4];
        if first && ty != SHB {
            return Err("le fichier ne commence pas par un SHB".into());
        }
        first = false;
        match ty {
            SHB => {
                if rd_u32(body, 0) != Some(BYTE_ORDER_MAGIC) {
                    return Err("magic d'ordre des octets invalide".into());
                }
                for (c, v) in options(body.get(16..).ok_or("SHB court")?)? {
                    if c == SHB_USERAPPL {
                        f.app = Some(String::from_utf8_lossy(&v).into_owned());
                    }
                }
            }
            IDB => {
                if rd_u16(body, 0) != Some(LINKTYPE_ETHERNET) {
                    return Err("type de lien inattendu".into());
                }
                let snap = rd_u32(body, 4).ok_or("IDB court")?;
                let (mut name, mut descr, mut res) = (String::new(), String::new(), 6u8);
                for (c, v) in options(body.get(8..).ok_or("IDB court")?)? {
                    match c {
                        IF_NAME => name = String::from_utf8_lossy(&v).into_owned(),
                        IF_DESCRIPTION => descr = String::from_utf8_lossy(&v).into_owned(),
                        IF_TSRESOL => res = v.first().copied().unwrap_or(6),
                        _ => {}
                    }
                }
                f.ifaces.push((name, descr, snap, res));
            }
            EPB => {
                let iface = rd_u32(body, 0).ok_or("EPB court")?;
                if iface as usize >= f.ifaces.len() {
                    return Err(format!("paquet d'une interface inconnue ({iface})"));
                }
                let ts = u64::from(rd_u32(body, 4).ok_or("EPB court")?) << 32
                    | u64::from(rd_u32(body, 8).ok_or("EPB court")?);
                let cap = rd_u32(body, 12).ok_or("EPB court")? as usize;
                let orig = rd_u32(body, 16).ok_or("EPB court")?;
                let data = body
                    .get(20..20 + cap)
                    .ok_or("données plus longues que le bloc")?
                    .to_vec();
                if cap > orig as usize {
                    return Err("longueur capturée supérieure à la longueur d'origine".into());
                }
                let (mut flags, mut comment) = (0, None);
                for (c, v) in options(
                    body.get(20 + cap + pad4(cap)..)
                        .ok_or("options manquantes")?,
                )? {
                    if c == EPB_FLAGS {
                        flags = u32::from_le_bytes(
                            v.get(..4).ok_or("epb_flags court")?.try_into().unwrap(),
                        );
                    } else if c == OPT_COMMENT {
                        comment = Some(String::from_utf8_lossy(&v).into_owned());
                    }
                }
                f.packets.push(ReadPacket {
                    iface,
                    ts_ns: ts,
                    data,
                    orig_len: orig,
                    flags,
                    comment,
                });
            }
            _ => {}
        }
        b = &b[total..];
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour() {
        let mut f = section_header("Ferrovisor test");
        f.extend(interface_block("vm/carte1", "réseau partage", 96));
        f.extend(interface_block("passerelle", "", 96));
        f.extend(packet_block(
            0,
            1_700_000_000_123_456_789,
            &[1, 2, 3, 4, 5],
            5,
            2,
            None,
        ));
        f.extend(packet_block(
            1,
            5,
            &[9; 8],
            1500,
            1,
            Some("BLOQUÉ par le pare-feu"),
        ));
        let r = read(&f).unwrap();
        assert_eq!(r.app.as_deref(), Some("Ferrovisor test"));
        assert_eq!(
            r.ifaces[0],
            ("vm/carte1".into(), "réseau partage".into(), 96, 9)
        );
        assert_eq!(r.ifaces[1].1, "");
        assert_eq!(r.packets.len(), 2);
        assert_eq!(r.packets[0].ts_ns, 1_700_000_000_123_456_789);
        assert_eq!(
            (
                r.packets[0].data.as_slice(),
                r.packets[0].flags,
                r.packets[0].comment.is_none()
            ),
            (&[1u8, 2, 3, 4, 5][..], 2, true)
        );
        assert_eq!((r.packets[1].orig_len, r.packets[1].flags), (1500, 1));
        assert_eq!(
            r.packets[1].comment.as_deref(),
            Some("BLOQUÉ par le pare-feu")
        );
        // Tous les blocs sont alignés sur 4 octets.
        assert_eq!(f.len() % 4, 0);
    }

    #[test]
    fn structure_invalide_refusee() {
        let mut f = section_header("x");
        f.extend(interface_block("a", "", 10));
        f.extend(packet_block(0, 0, &[1, 2, 3], 3, 0, None));
        assert!(read(&f[..f.len() - 1]).is_err(), "bloc tronqué");
        let mut g = f.clone();
        let n = g.len();
        g[n - 4] ^= 1;
        assert!(read(&g).is_err(), "longueur de fin différente");
        assert!(read(&f[24..]).is_err(), "sans SHB");
        let h = [section_header("x"), packet_block(3, 0, &[1], 1, 0, None)].concat();
        assert!(read(&h).unwrap_err().contains("interface inconnue"));
    }
}
