//! Tests du transport virtio-fs : configuration, files, descripteurs hostiles.

use super::super::virtio::testutil::*;
use super::super::virtio::DESC_F_NEXT;
use super::*;

fn fs_rig(dir: &std::path::Path, tag: &str, readonly: bool) -> Rig {
    let server = FuseServer::new(
        dir,
        FsConfig {
            readonly,
            ..FsConfig::default()
        },
    )
    .unwrap();
    Rig::new(Box::new(VirtioFs::new(tag, server).unwrap()))
}

fn header(len: usize, opcode: u32, unique: u64, nodeid: u64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&(len as u32).to_le_bytes());
    v.extend_from_slice(&opcode.to_le_bytes());
    v.extend_from_slice(&unique.to_le_bytes());
    v.extend_from_slice(&nodeid.to_le_bytes());
    v.extend_from_slice(&[0u8; 16]);
    v
}

fn init_request() -> Vec<u8> {
    let mut v = header(56, 26, 1, 0);
    for x in [7u32, 38, 131072, 0] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

/// Poste `req` (lisible) et une zone de réponse de `out` octets (inscriptible) ; renvoie la réponse.
fn roundtrip(rig: &mut Rig, q: usize, req: &[u8], out: u32, first: u16) -> (Vec<u8>, u32) {
    let rq = q_data(q) + 0x100 * u64::from(first);
    let rs = q_data(q) + 0x8000 + 0x1000 * u64::from(first);
    assert!(rig.mem.write(rq, req));
    rig.post(
        q,
        &[(rq, req.len() as u32, false), (rs, out, true)],
        first * 2,
    );
    rig.kick(q);
    let used = rig.take_used(q);
    assert_eq!(used.len(), 1, "une chaîne rendue");
    let n = used[0].1;
    let mut buf = vec![0u8; n as usize];
    assert!(rig.mem.read(rs, &mut buf));
    (buf, n)
}

#[test]
fn configuration_etiquette_et_files() {
    let td = tempfile::tempdir().unwrap();
    let rig = fs_rig(td.path(), "ferro", false);
    let mut tag = Vec::new();
    for i in 0..TAG_LEN {
        tag.push(rig.dev_read(i as u64, 1) as u8);
    }
    assert_eq!(&tag[..5], b"ferro");
    assert!(tag[5..].iter().all(|b| *b == 0));
    assert_eq!(rig.dev_read(TAG_LEN as u64, 4), 1, "une file de requêtes");
    // Lecture 8 octets, hors limites : zéro, jamais de panique.
    assert_eq!(rig.dev_read(0, 8) & 0xff, u64::from(b'f'));
    assert_eq!(rig.dev_read(40, 4), 0);
    // Deux files : hiprio et requêtes (nombre de files au registre 0x12).
    assert_eq!(rig.read(0x12, 2), 2);
}

#[test]
fn etiquettes_valides_et_invalides() {
    for ok in ["a", "fvshare", "x".repeat(36).as_str(), "mon-dossier_2"] {
        assert!(check_tag(ok).is_ok(), "{ok}");
    }
    for bad in [
        "",
        "x".repeat(37).as_str(),
        "a=b",
        "a,b",
        "a/b",
        "é",
        "a b",
        "a\nb",
    ] {
        assert!(check_tag(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn analyse_de_l_option_share() {
    let s = ShareSpec::parse("fvshare=/Users/x/Dossier").unwrap();
    assert_eq!(
        s,
        ShareSpec {
            tag: "fvshare".into(),
            path: "/Users/x/Dossier".into(),
            readonly: false,
            uid: 1000,
            gid: 1000
        }
    );
    let s = ShareSpec::parse("t=/a/b,ro,uid=1001,gid=1002").unwrap();
    assert!(s.readonly);
    assert_eq!((s.uid, s.gid), (1001, 1002));
    assert_eq!(s.path, PathBuf::from("/a/b"));
    // Virgule dans le chemin : conservée.
    let s = ShareSpec::parse("t=/a,b/c,ro").unwrap();
    assert_eq!(s.path, PathBuf::from("/a,b/c"));
    assert!(s.readonly);
    assert_eq!(ShareSpec::parse(&s.to_arg()).unwrap(), s);
    let long = format!("{}=/x", "x".repeat(40));
    for bad in [
        "",
        "sans-egal",
        "=/x",
        "t=",
        "t=,ro",
        "t=/x,uid=abc",
        long.as_str(),
    ] {
        assert!(ShareSpec::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn init_puis_lookup_par_les_files() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("a.txt"), "salut").unwrap();
    let mut rig = fs_rig(td.path(), "t", false);
    let (r, n) = roundtrip(&mut rig, 1, &init_request(), 80, 0);
    assert_eq!(n, 16 + 64);
    assert_eq!(i32::from_le_bytes(r[4..8].try_into().unwrap()), 0);
    assert_eq!(u64::from_le_bytes(r[8..16].try_into().unwrap()), 1);
    // LOOKUP « a.txt ».
    let mut req = header(40 + 6, 1, 2, 1);
    req.extend_from_slice(b"a.txt\0");
    let (r, n) = roundtrip(&mut rig, 1, &req, 16 + 128, 1);
    assert_eq!(n, 144);
    assert_eq!(i32::from_le_bytes(r[4..8].try_into().unwrap()), 0);
    let size = u64::from_le_bytes(r[16 + 40 + 8..16 + 40 + 16].try_into().unwrap());
    assert_eq!(size, 5);
    assert_ne!(rig.isr() & 1, 0, "interruption levée");
}

#[test]
fn requete_et_reponse_sur_plusieurs_descripteurs() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("nom-assez-long.txt"), "x").unwrap();
    let mut rig = fs_rig(td.path(), "t", false);
    roundtrip(&mut rig, 1, &init_request(), 80, 0);
    // L'en-tête et le nom dans deux tampons, la réponse dans trois.
    let name = b"nom-assez-long.txt\0";
    let req = header(40 + name.len(), 1, 7, 1);
    let (a, b) = (q_data(1) + 0x2000, q_data(1) + 0x3000);
    rig.mem.write(a, &req);
    rig.mem.write(b, name);
    let (r1, r2, r3) = (q_data(1) + 0x4000, q_data(1) + 0x5000, q_data(1) + 0x6000);
    rig.post(
        1,
        &[
            (a, 40, false),
            (b, name.len() as u32, false),
            (r1, 16, true),
            (r2, 50, true),
            (r3, 78, true),
        ],
        20,
    );
    rig.kick(1);
    let used = rig.take_used(1);
    assert_eq!(used, vec![(20, 144)]);
    let mut out = [0u8; 16];
    rig.mem.read(r1, &mut out);
    assert_eq!(i32::from_le_bytes(out[4..8].try_into().unwrap()), 0);
    assert_eq!(u64::from_le_bytes(out[8..16].try_into().unwrap()), 7);
}

#[test]
fn forget_par_la_file_haute_priorite_sans_reponse() {
    let td = tempfile::tempdir().unwrap();
    let mut rig = fs_rig(td.path(), "t", false);
    roundtrip(&mut rig, 1, &init_request(), 80, 0);
    let mut req = header(48, 2, 9, 99);
    req.extend_from_slice(&1u64.to_le_bytes());
    let rq = q_data(0);
    rig.mem.write(rq, &req);
    rig.post(0, &[(rq, req.len() as u32, false)], 0);
    rig.kick(0);
    assert_eq!(
        rig.take_used(0),
        vec![(0, 0)],
        "chaîne rendue, rien d'écrit"
    );
}

#[test]
fn descripteurs_hostiles_sans_panique() {
    let td = tempfile::tempdir().unwrap();
    let mut rig = fs_rig(td.path(), "t", false);
    roundtrip(&mut rig, 1, &init_request(), 80, 0);
    // 1. Adresse hors de la mémoire de l'invité, longueur géante.
    rig.post(
        1,
        &[
            (0xdead_0000_0000, u32::MAX, false),
            (0xdead_0000_0000, u32::MAX, true),
        ],
        10,
    );
    rig.kick(1);
    assert_eq!(rig.take_used(1).len(), 1);
    // 2. Requête vide.
    rig.post(1, &[(q_data(1), 0, false), (q_data(1) + 64, 64, true)], 12);
    rig.kick(1);
    assert_eq!(rig.take_used(1).len(), 1);
    // 3. Seulement des tampons inscriptibles (aucune requête lisible).
    rig.post(1, &[(q_data(1), 128, true)], 14);
    rig.kick(1);
    assert_eq!(rig.take_used(1).len(), 1);
    // 4. En-tête annonçant une longueur énorme, avec peu de données.
    let h = header(0x7fff_ffff, 1, 5, 1);
    rig.mem.write(q_data(1) + 0x400, &h);
    rig.post(
        1,
        &[
            (q_data(1) + 0x400, 40, false),
            (q_data(1) + 0x800, 64, true),
        ],
        16,
    );
    rig.kick(1);
    assert_eq!(rig.take_used(1).len(), 1);
    // 5. Chaîne cyclique : le descripteur suivant renvoie à lui-même.
    let d = q_desc(1) + 16 * 30;
    rig.mem.write(d, &q_data(1).to_le_bytes());
    rig.mem.write_u32(d + 8, 40);
    rig.mem.write_u16(d + 12, DESC_F_NEXT);
    rig.mem.write_u16(d + 14, 30);
    let slot = u64::from(rig.avail_idx[1] % 64);
    rig.mem.write_u16(q_avail(1) + 4 + 2 * slot, 30);
    rig.avail_idx[1] = rig.avail_idx[1].wrapping_add(1);
    rig.mem.write_u16(q_avail(1) + 2, rig.avail_idx[1]);
    rig.kick(1);
    assert_eq!(rig.take_used(1).len(), 1);
    // 6. Réponse inscriptible trop petite pour l'en-tête : rien d'écrit, chaîne rendue.
    let mut req = header(40 + 6, 1, 3, 1);
    req.extend_from_slice(b"x.txt\0");
    let (_, n) = roundtrip(&mut rig, 1, &req, 8, 1);
    assert_eq!(n, 0);
    // 7. File inconnue.
    rig.kick(3);
    // Le périphérique répond toujours après ces abus.
    let mut req = header(40 + 6, 1, 4, 1);
    req.extend_from_slice(b"x.txt\0");
    let (r, _) = roundtrip(&mut rig, 1, &req, 16 + 128, 2);
    assert_eq!(i32::from_le_bytes(r[4..8].try_into().unwrap()), -2);
}

#[test]
fn requete_geante_est_bornee() {
    let td = tempfile::tempdir().unwrap();
    let mut rig = fs_rig(td.path(), "t", false);
    roundtrip(&mut rig, 1, &init_request(), 80, 0);
    // Un tampon lisible déclaré de 3 Gio : la lecture est bornée et ne dépasse pas la mémoire.
    let h = header(40, 3, 6, 1);
    rig.mem.write(q_data(1) + 0x400, &h);
    rig.post(
        1,
        &[
            (q_data(1) + 0x400, 3 << 30, false),
            (q_data(1) + 0x9000, 256, true),
        ],
        18,
    );
    rig.kick(1);
    assert_eq!(rig.take_used(1).len(), 1);
}

#[test]
fn reinitialisation_du_peripherique() {
    let td = tempfile::tempdir().unwrap();
    let mut rig = fs_rig(td.path(), "t", false);
    roundtrip(&mut rig, 1, &init_request(), 80, 0);
    rig.write(0x14, 1, 0);
    assert_eq!(rig.read(0x14, 1), 0);
}

#[test]
fn partage_inexistant_refuse() {
    let spec = ShareSpec::parse("t=/chemin/qui/n/existe/pas").unwrap();
    let mem = Arc::new(GuestMemory::new(0x4000_0000, 1 << 20).unwrap());
    struct Irq;
    impl IrqLine for Irq {
        fn set_level(&self, _: bool) {}
    }
    struct Msi;
    impl MsiSink for Msi {
        fn send(&self, _: u64, _: u32) {}
    }
    assert!(new_virtio_fs(mem, Arc::new(Irq), Arc::new(Msi), &spec).is_err());
}
