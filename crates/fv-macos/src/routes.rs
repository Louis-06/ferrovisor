//! Table de routage IPv4 du noyau (`sysctl net.route`), en lecture seule : remplace
//! `route -n get default`. L'analyseur travaille sur le tampon brut de `NET_RT_DUMP` (suite de
//! messages `rt_msghdr` suivis de leurs `sockaddr`), donc se teste sans macOS sur des données forgées.

use std::net::Ipv4Addr;

/// Taille de `struct rt_msghdr` sur macOS.
pub const RT_MSGHDR_LEN: usize = 92;
const RTF_UP: i32 = 0x1;
const RTF_GATEWAY: i32 = 0x2;
/// Route limitée à une interface (VPN, Wi-Fi secondaire) : jamais « la » route par défaut.
const RTF_IFSCOPE: i32 = 0x0100_0000;
const RTA_DST: i32 = 0x1;
const RTA_GATEWAY: i32 = 0x2;
const RTA_NETMASK: i32 = 0x4;
const AF_INET: u8 = 2;

/// Une route IPv4 du noyau.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub dst: Ipv4Addr,
    /// `None` : pas de masque (route d'hôte) ; masque de longueur nulle = `0.0.0.0`.
    pub mask: Option<Ipv4Addr>,
    pub gateway: Option<Ipv4Addr>,
    pub flags: i32,
    /// Index de l'interface (`if_indextoname`).
    pub if_index: u16,
}

impl Route {
    /// Route par défaut « principale » : 0.0.0.0/0 active, non limitée à une interface.
    pub fn is_primary_default(&self) -> bool {
        self.dst == Ipv4Addr::UNSPECIFIED
            && self.mask.is_some_and(|m| m == Ipv4Addr::UNSPECIFIED)
            && self.flags & RTF_UP != 0
            && self.flags & RTF_IFSCOPE == 0
            && self.flags & RTF_GATEWAY != 0
    }
}

fn round4(n: usize) -> usize {
    if n == 0 {
        4
    } else {
        (n + 3) & !3
    }
}

/// Taille occupée par le `sockaddr` en tête de `b` (longueur alignée sur 4, une longueur nulle
/// occupe 4 octets) ; `None` s'il dépasse le message.
fn sa_size(b: &[u8]) -> Option<usize> {
    let size = round4(*b.first()? as usize);
    (size <= b.len()).then_some(size)
}

/// Adresse d'un `sockaddr_in` (destination, passerelle) ; `None` pour une autre famille (lien, IPv6).
fn sa_addr(b: &[u8]) -> Option<Ipv4Addr> {
    if b.first().is_some_and(|&l| l >= 8) && b.get(1) == Some(&AF_INET) {
        let a = b.get(4..8)?;
        Some(Ipv4Addr::new(a[0], a[1], a[2], a[3]))
    } else {
        None
    }
}

/// Masque : octets utiles `b[4..sa_len]` (un masque abrégé ne porte que les octets non nuls ; la
/// famille y est souvent 0), complétés par des zéros ; longueur nulle = `0.0.0.0`.
fn sa_mask(b: &[u8]) -> Ipv4Addr {
    let len = b.first().copied().unwrap_or(0) as usize;
    let mut o = [0u8; 4];
    for (i, v) in b
        .get(4..len.min(b.len()))
        .unwrap_or(&[])
        .iter()
        .take(4)
        .enumerate()
    {
        o[i] = *v;
    }
    Ipv4Addr::from(o)
}

/// Analyse un tampon `NET_RT_DUMP` (famille IPv4) ; ignore tout message incohérent.
pub fn parse_dump(buf: &[u8]) -> Vec<Route> {
    let mut out = Vec::new();
    let mut o = 0usize;
    while o + RT_MSGHDR_LEN <= buf.len() {
        let msglen = u16::from_ne_bytes([buf[o], buf[o + 1]]) as usize;
        if msglen < RT_MSGHDR_LEN || o + msglen > buf.len() {
            break;
        }
        let msg = &buf[o..o + msglen];
        o += msglen;
        let index = u16::from_ne_bytes([msg[4], msg[5]]);
        let flags = i32::from_ne_bytes([msg[8], msg[9], msg[10], msg[11]]);
        let addrs = i32::from_ne_bytes([msg[12], msg[13], msg[14], msg[15]]);
        let mut p = RT_MSGHDR_LEN;
        let (mut dst, mut gw, mut mask) = (None, None, None);
        let mut ok = true;
        for bit in 0..8 {
            if addrs & (1 << bit) == 0 {
                continue;
            }
            let Some(n) = sa_size(&msg[p..]) else {
                ok = false;
                break;
            };
            let sa = &msg[p..p + n];
            match 1 << bit {
                RTA_DST => dst = sa_addr(sa),
                RTA_GATEWAY => gw = sa_addr(sa),
                RTA_NETMASK => mask = Some(sa_mask(sa)),
                _ => {}
            }
            p += n;
        }
        if let (true, Some(dst)) = (ok, dst) {
            out.push(Route {
                dst,
                mask,
                gateway: gw,
                flags,
                if_index: index,
            });
        }
    }
    out
}

/// Index de l'interface de la première route par défaut principale du tampon.
pub fn default_route_index(buf: &[u8]) -> Option<u16> {
    parse_dump(buf)
        .into_iter()
        .find(Route::is_primary_default)
        .map(|r| r.if_index)
}

/// Tampon `NET_RT_DUMP` IPv4 du noyau (lecture seule).
#[cfg(target_os = "macos")]
pub fn dump_ipv4() -> Option<Vec<u8>> {
    let mut mib = [
        libc::CTL_NET,
        libc::PF_ROUTE,
        0,
        libc::AF_INET,
        libc::NET_RT_DUMP,
        0,
    ];
    // La table peut grossir entre les deux appels : on réessaie avec une marge.
    for _ in 0..4 {
        let mut size: libc::size_t = 0;
        // SAFETY: premier appel sans tampon pour connaître la taille.
        let r = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                6,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 || size > (64 << 20) {
            return None;
        }
        size += size / 8 + 4096;
        let mut buf = vec![0u8; size];
        // SAFETY: `buf` fait `size` octets, mis à jour par le noyau.
        let r = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                6,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if r == 0 {
            buf.truncate(size);
            return Some(buf);
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM) {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sa_in(addr: [u8; 4]) -> Vec<u8> {
        vec![
            16, AF_INET, 0, 0, addr[0], addr[1], addr[2], addr[3], 0, 0, 0, 0, 0, 0, 0, 0,
        ]
    }

    /// Message `rt_msghdr` forgé avec destination, passerelle et masque facultatifs.
    fn msg(
        index: u16,
        flags: i32,
        dst: [u8; 4],
        gw: Option<[u8; 4]>,
        mask: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let mut addrs = RTA_DST;
        let mut body = sa_in(dst);
        if let Some(g) = gw {
            addrs |= RTA_GATEWAY;
            body.extend(sa_in(g));
        }
        if let Some(m) = mask {
            addrs |= RTA_NETMASK;
            body.extend(m);
        }
        let mut h = vec![0u8; RT_MSGHDR_LEN];
        let len = (RT_MSGHDR_LEN + body.len()) as u16;
        h[0..2].copy_from_slice(&len.to_ne_bytes());
        h[2] = 5; // version
        h[3] = 1; // RTM_ADD
        h[4..6].copy_from_slice(&index.to_ne_bytes());
        h[8..12].copy_from_slice(&flags.to_ne_bytes());
        h[12..16].copy_from_slice(&addrs.to_ne_bytes());
        h.extend(body);
        h
    }

    #[test]
    fn route_par_defaut_principale() {
        let up_gw = RTF_UP | RTF_GATEWAY;
        let mut dump = Vec::new();
        // Une route d'hôte, une route réseau, une défaut limitée à une interface (VPN), puis la vraie.
        dump.extend(msg(1, RTF_UP, [127, 0, 0, 1], Some([127, 0, 0, 1]), None));
        dump.extend(msg(
            6,
            RTF_UP,
            [169, 254, 0, 0],
            None,
            Some(vec![8, 0, 0, 0, 255, 255, 0, 0]),
        ));
        dump.extend(msg(
            21,
            up_gw | RTF_IFSCOPE,
            [0, 0, 0, 0],
            Some([10, 0, 0, 1]),
            Some(vec![0, 0, 0, 0]),
        ));
        dump.extend(msg(
            6,
            up_gw,
            [0, 0, 0, 0],
            Some([192, 168, 0, 254]),
            Some(vec![0, 0, 0, 0]),
        ));
        let routes = parse_dump(&dump);
        assert_eq!(routes.len(), 4);
        assert_eq!(routes[1].mask, Some(Ipv4Addr::new(255, 255, 0, 0)));
        assert_eq!(routes[3].gateway, Some(Ipv4Addr::new(192, 168, 0, 254)));
        assert_eq!(default_route_index(&dump), Some(6));
        // Masque écrit comme sockaddr_in complet à zéro : même résultat.
        let mut d2 = Vec::new();
        d2.extend(msg(
            9,
            up_gw,
            [0, 0, 0, 0],
            Some([1, 2, 3, 4]),
            Some(sa_in([0, 0, 0, 0])),
        ));
        assert_eq!(default_route_index(&d2), Some(9));
    }

    #[test]
    fn pas_de_route_par_defaut_utilisable() {
        let up_gw = RTF_UP | RTF_GATEWAY;
        // Défaut inactive, défaut sans passerelle, 0.0.0.0/8 : aucune n'est « la » route par défaut.
        let mut d = Vec::new();
        d.extend(msg(
            3,
            RTF_GATEWAY,
            [0, 0, 0, 0],
            Some([1, 1, 1, 1]),
            Some(vec![0, 0, 0, 0]),
        ));
        d.extend(msg(4, RTF_UP, [0, 0, 0, 0], None, Some(vec![0, 0, 0, 0])));
        d.extend(msg(
            5,
            up_gw,
            [0, 0, 0, 0],
            Some([1, 1, 1, 1]),
            Some(vec![8, 0, 0, 0, 255, 0, 0, 0]),
        ));
        assert_eq!(default_route_index(&d), None);
        assert_eq!(default_route_index(&[]), None);
    }

    #[test]
    fn tampons_hostiles_sans_panique() {
        let ok = msg(
            6,
            RTF_UP | RTF_GATEWAY,
            [0, 0, 0, 0],
            Some([1, 2, 3, 4]),
            Some(vec![0, 0, 0, 0]),
        );
        // Toute troncature, toute longueur de message ou de sockaddr mensongère : jamais de panique.
        for cut in 0..ok.len() {
            let _ = parse_dump(&ok[..cut]);
        }
        for pos in 0..ok.len() {
            for v in [0u8, 1, 3, 255] {
                let mut m = ok.clone();
                m[pos] = v;
                let _ = parse_dump(&m);
                let _ = default_route_index(&m);
            }
        }
        let mut huge = ok.clone();
        huge[0..2].copy_from_slice(&u16::MAX.to_ne_bytes());
        assert!(parse_dump(&huge).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn taille_de_rt_msghdr() {
        assert_eq!(std::mem::size_of::<libc::rt_msghdr>(), RT_MSGHDR_LEN);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn la_table_du_noyau_se_lit() {
        let dump = dump_ipv4().expect("sysctl NET_RT_DUMP");
        let routes = parse_dump(&dump);
        // Toute machine a au moins la boucle locale.
        assert!(
            routes.iter().any(|r| r.dst.octets()[0] == 127),
            "{routes:?}"
        );
    }
}
