//! Test d'intégration avec un faux serveur RFB sur socket Unix temporaire.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fv_display::{button, DisplaySource, GuestLayout, VncSource};

fn rect_header(x: u16, y: u16, w: u16, h: u16, enc: i32) -> Vec<u8> {
    let mut v = Vec::new();
    for n in [x, y, w, h] {
        v.extend_from_slice(&n.to_be_bytes());
    }
    v.extend_from_slice(&enc.to_be_bytes());
    v
}

fn update(rects: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = vec![0, 0];
    v.extend_from_slice(&(rects.len() as u16).to_be_bytes());
    for r in rects {
        v.extend(r);
    }
    v
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "délai dépassé : {what}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn exact(s: &mut impl Read, n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    s.read_exact(&mut b).unwrap();
    b
}

#[test]
fn session_complete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vnc.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let (go_tx, go_rx) = mpsc::channel::<u8>();

    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"RFB 003.008\n").unwrap();
        assert_eq!(exact(&mut s, 12), b"RFB 003.008\n");
        s.write_all(&[1, 1]).unwrap(); // un type : None
        assert_eq!(exact(&mut s, 1), [1]);
        s.write_all(&0u32.to_be_bytes()).unwrap(); // SecurityResult OK
        assert_eq!(exact(&mut s, 1), [1]); // ClientInit
        let mut init = Vec::new();
        init.extend_from_slice(&4u16.to_be_bytes());
        init.extend_from_slice(&4u16.to_be_bytes());
        init.extend_from_slice(&[0u8; 16]);
        init.extend_from_slice(&4u32.to_be_bytes());
        init.extend_from_slice(b"fake");
        s.write_all(&init).unwrap();

        // SetPixelFormat, SetEncodings, première FramebufferUpdateRequest.
        let spf = exact(&mut s, 20);
        assert_eq!(spf[0], 0);
        assert_eq!(&spf[4..8], &[32, 24, 0, 1]);
        assert_eq!(&spf[14..17], &[16, 8, 0]);
        let se = exact(&mut s, 4);
        assert_eq!(se[0], 2);
        let n = u16::from_be_bytes([se[2], se[3]]) as usize;
        let encs: Vec<i32> = exact(&mut s, n * 4)
            .chunks(4)
            .map(|c| i32::from_be_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        for e in [0, 1, -223, -308, -258, -261, -314] {
            assert!(encs.contains(&e), "encodage {e} absent : {encs:?}");
        }
        let req = exact(&mut s, 10);
        assert_eq!(&req[..2], &[3, 0]); // non incrémentale
        assert_eq!(&req[6..10], &[0, 4, 0, 4]);

        // 1. Raw 4x4 : pixel (x,y) = octets [x, y, 7, 0]. + confirmation de l'extension clavier.
        let mut raw = rect_header(0, 0, 4, 4, 0);
        for y in 0..4u8 {
            for x in 0..4u8 {
                raw.extend_from_slice(&[x, y, 7, 0]);
            }
        }
        s.write_all(&update(vec![rect_header(0, 0, 0, 0, -258), raw]))
            .unwrap();
        let req = exact(&mut s, 10);
        assert_eq!(&req[..2], &[3, 1]); // incrémentale ensuite

        // 2. CopyRect : le pixel (0,0) copié en (2,2) sur 2x2.
        let mut cr = rect_header(2, 2, 2, 2, 1);
        cr.extend_from_slice(&[0, 0, 0, 0]);
        s.write_all(&update(vec![cr])).unwrap();
        exact(&mut s, 10);

        go_rx.recv().unwrap();
        // 3. DesktopSize 2x3.
        s.write_all(&update(vec![rect_header(0, 0, 2, 3, -223)]))
            .unwrap();
        let req = exact(&mut s, 10);
        assert_eq!(&req[..2], &[3, 0]); // complète après redimensionnement
        assert_eq!(&req[6..10], &[0, 2, 0, 3]);

        go_rx.recv().unwrap();
        // 4. ExtendedDesktopSize 6x5, un écran.
        let mut ext = rect_header(0, 0, 6, 5, -308);
        ext.extend_from_slice(&[1, 0, 0, 0]);
        ext.extend_from_slice(&[0u8; 16]);
        s.write_all(&update(vec![ext])).unwrap();
        exact(&mut s, 10);

        go_rx.recv().unwrap();
        // Messages client : clé étendue (12 o), pointeur (6 o), molette (4 x 6 o).
        for len in [12, 12, 6, 6, 6, 6] {
            tx.send(exact(&mut s, len)).unwrap();
        }
        // Fin : le client ferme -> lecture à 0 octet.
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
    });

    let src = VncSource::connect(&path).unwrap();
    assert_eq!(src.server_name(), "fake");
    assert_eq!(src.size(), (4, 4));

    wait_until("Raw + extension clavier", || {
        src.snapshot().generation >= 1 && src.ext_keys_active()
    });
    let f = src.snapshot();
    assert_eq!((f.width, f.height, f.stride), (4, 4, 16));
    // BGRX : pixel (3,1) -> [3, 1, 7, 0]
    let o = 16 + 3 * 4;
    assert_eq!(&f.pixels[o..o + 4], &[3, 1, 7, 0]);

    wait_until("CopyRect", || src.snapshot().generation >= 2);
    let f = src.snapshot();
    // (2,2) <- (0,0) ; (3,3) <- (1,1)
    assert_eq!(&f.pixels[2 * 16 + 8..2 * 16 + 12], &[0, 0, 7, 0]);
    assert_eq!(&f.pixels[3 * 16 + 12..3 * 16 + 16], &[1, 1, 7, 0]);
    {
        let mut g = src.framebuffer().lock_owned();
        let d = g.take_dirty();
        assert_eq!((d.x, d.y, d.w, d.h), (0, 0, 4, 4));
    }

    go_tx.send(0).unwrap();
    wait_until("DesktopSize", || src.size() == (2, 3));
    let f = src.snapshot();
    assert_eq!(f.pixels.len(), 2 * 4 * 3);
    assert!(f.pixels.iter().all(|b| *b == 0));
    go_tx.send(0).unwrap();
    wait_until("ExtendedDesktopSize", || src.size() == (6, 5));

    // AZERTY : la touche physique « Q » (kVK 0x0C) part en scancode XT 0x10, relâchement inclus.
    src.send_key(0x0C, true, false).unwrap();
    src.send_key(0x7E, false, false).unwrap();
    src.send_pointer(3, 2, button::LEFT | button::RIGHT)
        .unwrap();
    src.send_scroll(0, 1).unwrap(); // un cran vers le haut : 2 messages
    src.send_pointer(1000, 1000, 0).unwrap(); // borné à l'écran
    go_tx.send(0).unwrap();

    let m: Vec<Vec<u8>> = (0..6)
        .map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    // Extended Key Event : 255, 0, down u16, keysym u32, keycode u32.
    assert_eq!(&m[0][..4], &[255, 0, 0, 1]);
    assert_eq!(&m[0][8..12], &0x10u32.to_be_bytes());
    assert_eq!(&m[1][..4], &[255, 0, 0, 0]);
    assert_eq!(&m[1][8..12], &0xC8u32.to_be_bytes());
    // Pointeur : 5, boutons, x, y.
    assert_eq!(m[2], [5, 5, 0, 3, 0, 2]);
    // Molette : bouton 4 (masque 8) pressé en plus des boutons tenus, puis relâché.
    assert_eq!(m[3], [5, 5 | 8, 0, 3, 0, 2]);
    assert_eq!(m[4], [5, 5, 0, 3, 0, 2]);
    assert_eq!(m[5], [5, 0, 0, 5, 0, 4]);

    src.close();
    assert!(src.is_closed());
    drop(src);
    server.join().unwrap();
}

#[test]
fn fermeture_du_serveur_marque_la_source_fermee() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"RFB 003.008\n").unwrap();
        exact(&mut s, 12);
        s.write_all(&[1, 1]).unwrap();
        exact(&mut s, 1);
        s.write_all(&0u32.to_be_bytes()).unwrap();
        exact(&mut s, 1);
        let mut init = vec![0, 2, 0, 2];
        init.extend_from_slice(&[0u8; 16]);
        init.extend_from_slice(&0u32.to_be_bytes());
        s.write_all(&init).unwrap();
        exact(&mut s, 20 + 4 + 7 * 4 + 10); // SetPixelFormat, SetEncodings, requête
                                            // Le serveur se ferme aussitôt (VM arrêtée).
    });
    let src = VncSource::connect(&path).unwrap();
    server.join().unwrap();
    wait_until("fermeture détectée", || src.is_closed());
}

#[test]
fn refus_de_securite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"RFB 003.008\n").unwrap();
        exact(&mut s, 12);
        s.write_all(&[1, 2]).unwrap(); // VNC auth uniquement
    });
    assert!(VncSource::connect(&path).is_err());
    server.join().unwrap();
}

/// QEMU joint un pseudo-rectangle de taille à chaque mise à jour : une taille inchangée ne doit
/// ni effacer l'image ni redemander une image complète en boucle.
#[test]
fn taille_inchangee_n_efface_pas_l_image() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"RFB 003.008\n").unwrap();
        exact(&mut s, 12);
        s.write_all(&[1, 1]).unwrap();
        exact(&mut s, 1);
        s.write_all(&0u32.to_be_bytes()).unwrap();
        exact(&mut s, 1);
        let mut init = vec![0, 1, 0, 1];
        init.extend_from_slice(&[0u8; 16]);
        init.extend_from_slice(&0u32.to_be_bytes());
        s.write_all(&init).unwrap();
        exact(&mut s, 20 + 4 + 7 * 4 + 10);
        let mut raw = rect_header(0, 0, 1, 1, 0);
        raw.extend_from_slice(&[9, 9, 9, 0]);
        let mut ext = rect_header(0, 0, 1, 1, -308);
        ext.extend_from_slice(&[1, 0, 0, 0]);
        ext.extend_from_slice(&[0u8; 16]);
        s.write_all(&update(vec![raw, ext.clone()])).unwrap();
        // La requête suivante doit être incrémentale.
        let req = exact(&mut s, 10);
        assert_eq!(&req[..2], &[3, 1]);
        // Curseur de l'invité (« Cursor With Alpha ») : point actif (1, 0), 2 × 1.
        let mut cur = rect_header(1, 0, 2, 1, -314);
        cur.extend_from_slice(&[0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        s.write_all(&update(vec![cur, ext])).unwrap();
        let req = exact(&mut s, 10);
        assert_eq!(&req[..2], &[3, 1]);
    });
    let src = VncSource::connect(&path).unwrap();
    server.join().unwrap();
    wait_until("image reçue", || src.snapshot().generation >= 1);
    assert_eq!(src.snapshot().pixels, [9, 9, 9, 0]);
    assert_eq!(src.cursor_changes(), 1);
    let c = src.cursor().unwrap();
    assert_eq!((c.width, c.height, c.hot_x, c.hot_y), (2, 1, 1, 0));
    assert_eq!(c.pixels, [1, 2, 3, 4, 5, 6, 7, 8]);
}

/// Faux serveur : poignée de main, extension clavier, rapport LED optionnel. Renvoie les
/// événements clavier `(scancode, appui)` reçus jusqu'à la fermeture du client.
fn run_char_test(leds: Option<u8>, chars: &str) -> Vec<(u32, bool)> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"RFB 003.008\n").unwrap();
        exact(&mut s, 12);
        s.write_all(&[1, 1]).unwrap();
        exact(&mut s, 1);
        s.write_all(&0u32.to_be_bytes()).unwrap();
        exact(&mut s, 1);
        let mut init = vec![0, 2, 0, 2];
        init.extend_from_slice(&[0u8; 16]);
        init.extend_from_slice(&0u32.to_be_bytes());
        s.write_all(&init).unwrap();
        exact(&mut s, 20 + 4 + 7 * 4 + 10);
        let mut rects = vec![rect_header(0, 0, 0, 0, -258)];
        if let Some(b) = leds {
            let mut r = rect_header(0, 0, 1, 1, -261);
            r.push(b);
            rects.push(r);
        }
        s.write_all(&update(rects)).unwrap();
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
        let mut events = Vec::new();
        let mut i = 0;
        while i < rest.len() {
            match rest[i] {
                3 => i += 10,
                255 => {
                    let down = rest[i + 3] == 1;
                    let xt = u32::from_be_bytes(rest[i + 8..i + 12].try_into().unwrap());
                    events.push((xt, down));
                    i += 12;
                }
                t => panic!("message client inattendu {t}"),
            }
        }
        events
    });
    let src = VncSource::connect(&path).unwrap();
    wait_until("extension clavier", || src.ext_keys_active());
    if let Some(b) = leds {
        wait_until("LED State", || src.guest_leds() == Some(b));
    }
    for c in chars.chars() {
        assert!(
            src.send_char(GuestLayout::WindowsFrench, c).unwrap(),
            "{c:?}"
        );
    }
    // Les descripteurs doivent être fermés avant d'attendre la fin de lecture du serveur.
    drop(src);
    server.join().unwrap()
}

fn tap(sc: u32) -> Vec<(u32, bool)> {
    vec![(sc, true), (sc, false)]
}

/// É = Alt + 0201 sur le pavé numérique.
fn alt_201() -> Vec<(u32, bool)> {
    let mut v = vec![(0x38, true)];
    for k in [0x52, 0x50, 0x52, 0x4F] {
        v.extend(tap(k));
    }
    v.push((0x38, false));
    v
}

#[test]
fn led_state_inconnu_sans_repli_ne_touche_a_rien() {
    assert_eq!(run_char_test(None, "a"), tap(0x10));
}

#[test]
fn repli_alt_avec_verr_num_eteint_bascule_puis_retablit() {
    let mut want = tap(0x45);
    want.extend(alt_201());
    want.extend(tap(0x45));
    assert_eq!(run_char_test(Some(0), "É"), want);
}

#[test]
fn repli_alt_avec_etat_inconnu_suppose_verr_num_eteint() {
    let mut want = tap(0x45);
    want.extend(alt_201());
    want.extend(tap(0x45));
    assert_eq!(run_char_test(None, "É"), want);
}

#[test]
fn repli_alt_avec_verr_num_actif_ne_bascule_pas() {
    assert_eq!(run_char_test(Some(2), "É"), alt_201());
}

#[test]
fn verr_maj_invite_est_eteint_une_seule_fois() {
    // Caps Lock (bit 2) actif : éteint avant la première frappe, pas de nouvelle bascule
    // ensuite (état local mis à jour), et jamais rétabli.
    let mut want = tap(0x3A);
    want.extend(tap(0x10));
    want.extend([(0x2A, true), (0x10, true), (0x10, false), (0x2A, false)]);
    assert_eq!(run_char_test(Some(4), "aA"), want);
}

#[test]
fn verr_maj_et_verr_num_combines() {
    // Caps actif, Num éteint : Caps éteint d'abord, puis bascule Num autour de l'Alt-code.
    let mut want = tap(0x3A);
    want.extend(tap(0x45));
    want.extend(alt_201());
    want.extend(tap(0x45));
    assert_eq!(run_char_test(Some(4), "É"), want);
}

/// Poignée de main côté serveur ; renvoie le flux après la première requête de mise à jour.
fn accept_and_handshake(listener: &UnixListener, w: u16, h: u16) -> std::os::unix::net::UnixStream {
    let (mut s, _) = listener.accept().unwrap();
    s.write_all(b"RFB 003.008\n").unwrap();
    exact(&mut s, 12);
    s.write_all(&[1, 1]).unwrap();
    exact(&mut s, 1);
    s.write_all(&0u32.to_be_bytes()).unwrap();
    exact(&mut s, 1);
    let mut init = Vec::new();
    init.extend_from_slice(&w.to_be_bytes());
    init.extend_from_slice(&h.to_be_bytes());
    init.extend_from_slice(&[0u8; 16]);
    init.extend_from_slice(&0u32.to_be_bytes());
    s.write_all(&init).unwrap();
    exact(&mut s, 20 + 4 + 7 * 4 + 10);
    s
}

fn ext_rect(reason: u16, status: u16, w: u16, h: u16) -> Vec<u8> {
    let mut r = rect_header(reason, status, w, h, -308);
    r.extend_from_slice(&[1, 0, 0, 0]);
    r.extend_from_slice(&[0u8; 16]);
    r
}

#[test]
fn demande_de_taille_acceptee_puis_nouvelle_taille() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let (go_tx, go_rx) = mpsc::channel::<u8>();
    let server = std::thread::spawn(move || {
        let mut s = accept_and_handshake(&listener, 1280, 800);
        // Annonce d'ExtendedDesktopSize (taille initiale, statut 0, taille inchangée).
        s.write_all(&update(vec![ext_rect(0, 0, 1280, 800)]))
            .unwrap();
        exact(&mut s, 10);
        go_rx.recv().unwrap();
        // Le client demande une taille : 24 octets exacts.
        tx.send(exact(&mut s, 24)).unwrap();
        // QEMU : « transmis à l'invité » (statut 4, taille inchangée), puis la nouvelle taille.
        s.write_all(&update(vec![ext_rect(1, 4, 1280, 800)]))
            .unwrap();
        exact(&mut s, 10);
        go_rx.recv().unwrap();
        s.write_all(&update(vec![ext_rect(1, 0, 1280, 700)]))
            .unwrap();
        let req = exact(&mut s, 10);
        assert_eq!(&req[..2], &[3, 0]); // image complète après redimensionnement
        go_rx.recv().unwrap();
        // Refus (statut 3 : disposition invalide) : journalisé, taille inchangée.
        s.write_all(&update(vec![ext_rect(1, 3, 1280, 700)]))
            .unwrap();
        exact(&mut s, 10);
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
    });
    let src = VncSource::connect(&path).unwrap();
    wait_until("annonce ExtendedDesktopSize", || src.supports_resize());
    assert_eq!(src.size_state(), (1280, 800, 0));
    go_tx.send(0).unwrap();
    src.request_desktop_size(1283, 700).unwrap();
    let m = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        m,
        [
            251, 0, 0x05, 0x00, 0x02, 0xBC, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x05, 0x00, 0x02, 0xBC,
            0, 0, 0, 0
        ]
    );
    // Statut 4 : ni redimensionnement ni refus.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(src.size_state(), (1280, 800, 0));
    assert_eq!(src.resize_refusals(), 0);
    go_tx.send(0).unwrap();
    wait_until("nouvelle taille", || src.size_state() == (1280, 700, 1));
    go_tx.send(0).unwrap();
    wait_until("refus compté", || src.resize_refusals() == 1);
    assert_eq!(src.size_state(), (1280, 700, 1));
    drop(src);
    server.join().unwrap();
}

#[test]
fn demande_de_taille_sans_extended_desktop_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let mut s = accept_and_handshake(&listener, 4, 4);
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
        // Le client n'a rien envoyé d'autre que d'éventuelles requêtes de mise à jour.
        assert!(rest.is_empty(), "octets inattendus : {rest:?}");
    });
    let src = VncSource::connect(&path).unwrap();
    assert!(!src.supports_resize());
    assert!(src.request_desktop_size(1024, 768).is_err());
    drop(src);
    server.join().unwrap();
}
