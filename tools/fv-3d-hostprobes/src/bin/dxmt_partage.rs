//! Test hôte sans VM : une surface D3D11 partagée garde ce qu'un second périphérique y dessine.
//! Le premier périphérique crée la surface ; le second l'ouvre et la remplit ; le premier la relit.
//! Si la mise à zéro de la création est encore en attente à ce moment-là, elle efface le dessin
//! (textes manquants dans l'Explorateur de Windows, 1.0.0-alpha.2).
//! Usage : `dxmt_partage /chemin/libdxmt-native.dylib`.

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("dxmt_partage ne fonctionne que sous macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use fv_3d_hostprobes::Bibliotheque;

    type Objet = *mut c_void;
    type D3d11CreateDevice = unsafe extern "C" fn(
        Objet,
        i32,
        Objet,
        u32,
        *const i32,
        u32,
        u32,
        *mut Objet,
        *mut i32,
        *mut Objet,
    ) -> i32;

    /// `D3D11_TEXTURE2D_DESC`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Desc {
        largeur: u32,
        hauteur: u32,
        niveaux: u32,
        tranches: u32,
        format: u32,
        echantillons: u32,
        qualite: u32,
        usage: u32,
        liaisons: u32,
        acces_cpu: u32,
        divers: u32,
    }

    /// `D3D11_MAPPED_SUBRESOURCE`.
    #[repr(C)]
    struct Mappe {
        donnees: *const u8,
        pas_ligne: u32,
        pas_tranche: u32,
    }

    // IID_IDXGIResource {035f3ab4-482e-4e50-b41f-8a7f8bd8960b}
    static IID_RESSOURCE: [u8; 16] = [
        0xb4, 0x3a, 0x5f, 0x03, 0x2e, 0x48, 0x50, 0x4e, 0xb4, 0x1f, 0x8a, 0x7f, 0x8b, 0xd8, 0x96,
        0x0b,
    ];
    // IID_ID3D11Texture2D {6f15aaf2-d208-4e89-9ab4-489535d34f9c}
    static IID_TEXTURE: [u8; 16] = [
        0xf2, 0xaa, 0x15, 0x6f, 0x08, 0xd2, 0x89, 0x4e, 0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f,
        0x9c,
    ];
    /// Rouge, vert, bleu, alpha en R8G8B8A8_UNORM.
    const VERT: [u8; 4] = [0, 255, 0, 255];
    const COTE: u32 = 256;

    /// Appelle l'entrée `$n` de la table virtuelle de `$o`.
    macro_rules! com {
        ($o:expr, $n:expr, ($($t:ty),*) -> $r:ty, $($a:expr),*) => {{
            let o: Objet = $o;
            let table = *(o as *const *const *const c_void);
            let f: unsafe extern "C" fn(Objet, $($t),*) -> $r = std::mem::transmute(*table.add($n));
            f(o, $($a),*)
        }};
    }

    fn verifie(hr: i32, quoi: &str) -> Result<(), String> {
        if hr < 0 {
            return Err(format!("{quoi} : hr=0x{:08x}", hr as u32));
        }
        Ok(())
    }

    /// # Safety
    /// `create` doit être le `D3D11CreateDevice` de DXMT.
    unsafe fn peripherique(create: D3d11CreateDevice) -> Result<(Objet, Objet), String> {
        let niveaux = [0xb100i32, 0xb000];
        let (mut dev, mut ctx, mut obtenu) = (null_mut(), null_mut(), 0i32);
        // SAFETY : sorties valides, signature garantie par l'appelant.
        let hr = unsafe {
            create(
                null_mut(),
                1, /* HARDWARE */
                null_mut(),
                0,
                niveaux.as_ptr(),
                2,
                7,
                &mut dev,
                &mut obtenu,
                &mut ctx,
            )
        };
        verifie(hr, "D3D11CreateDevice")?;
        Ok((dev, ctx))
    }

    /// Copie `texture` dans une texture de lecture et rend son pixel central.
    ///
    /// # Safety
    /// Objets COM valides, `texture` conforme à `desc`.
    unsafe fn relit(dev: Objet, ctx: Objet, texture: Objet, desc: Desc) -> Result<[u8; 4], String> {
        let lecture = Desc {
            usage: 3, /* STAGING */
            liaisons: 0,
            acces_cpu: 0x20000, /* READ */
            divers: 0,
            ..desc
        };
        // SAFETY : numéros d'entrées de ID3D11Device et ID3D11DeviceContext (d3d11.h).
        unsafe {
            let mut copie = null_mut();
            let hr = com!(dev, 5, (*const Desc, *const c_void, *mut Objet) -> i32, &lecture, null(), &mut copie);
            verifie(hr, "CreateTexture2D (lecture)")?;
            com!(ctx, 47, (Objet, Objet) -> (), copie, texture);
            let mut m = Mappe {
                donnees: null(),
                pas_ligne: 0,
                pas_tranche: 0,
            };
            let hr =
                com!(ctx, 14, (Objet, u32, i32, u32, *mut Mappe) -> i32, copie, 0, 1, 0, &mut m);
            verifie(hr, "Map")?;
            let milieu = (COTE / 2 * m.pas_ligne + COTE / 2 * 4) as usize;
            let mut pixel = [0u8; 4];
            std::ptr::copy_nonoverlapping(m.donnees.add(milieu), pixel.as_mut_ptr(), 4);
            com!(ctx, 15, (Objet, u32) -> (), copie, 0);
            com!(copie, 2, () -> u32,);
            Ok(pixel)
        }
    }

    /// Un tour complet ; rend le pixel vu par le second périphérique, puis par le premier.
    ///
    /// # Safety
    /// Périphériques et contextes D3D11 valides.
    unsafe fn tour(a: (Objet, Objet), b: (Objet, Objet)) -> Result<([u8; 4], [u8; 4]), String> {
        let desc = Desc {
            largeur: COTE,
            hauteur: COTE,
            niveaux: 1,
            tranches: 1,
            format: 28, /* R8G8B8A8_UNORM */
            echantillons: 1,
            qualite: 0,
            usage: 0,
            liaisons: 0x28, /* SHADER_RESOURCE | RENDER_TARGET */
            acces_cpu: 0,
            divers: 2, /* SHARED */
        };
        // SAFETY : numéros d'entrées de d3d11.h et dxgi.h ; chaque sortie est vérifiée avant usage.
        unsafe {
            let (mut origine, mut res, mut poignee) = (null_mut(), null_mut(), null_mut());
            let hr = com!(a.0, 5, (*const Desc, *const c_void, *mut Objet) -> i32, &desc, null(), &mut origine);
            verifie(hr, "CreateTexture2D (partagée)")?;
            let hr =
                com!(origine, 0, (*const u8, *mut Objet) -> i32, IID_RESSOURCE.as_ptr(), &mut res);
            verifie(hr, "QueryInterface (IDXGIResource)")?;
            let hr = com!(res, 8, (*mut Objet) -> i32, &mut poignee);
            verifie(hr, "GetSharedHandle")?;
            let (mut ouverte, mut vue) = (null_mut(), null_mut());
            let hr = com!(b.0, 28, (Objet, *const u8, *mut Objet) -> i32, poignee, IID_TEXTURE.as_ptr(), &mut ouverte);
            verifie(hr, "OpenSharedResource")?;
            let hr =
                com!(b.0, 9, (Objet, *const c_void, *mut Objet) -> i32, ouverte, null(), &mut vue);
            verifie(hr, "CreateRenderTargetView")?;
            let couleur = [0f32, 1.0, 0.0, 1.0];
            com!(b.1, 50, (Objet, *const f32) -> (), vue, couleur.as_ptr());
            // La relecture attend la fin du dessin du second périphérique.
            let second = relit(b.0, b.1, ouverte, desc)?;
            let premier = relit(a.0, a.1, origine, desc)?;
            for o in [vue, ouverte, res, origine] {
                com!(o, 2, () -> u32,);
            }
            Ok((second, premier))
        }
    }

    pub fn run() -> i32 {
        match essai() {
            Ok(0) => {
                println!("surface partagée : dessin conservé");
                0
            }
            Ok(n) => {
                println!("surface partagée : dessin EFFACÉ dans {n} tour(s) sur {TOURS}");
                2
            }
            Err(e) => {
                println!("surface partagée : {e}");
                1
            }
        }
    }

    const TOURS: u32 = 20;

    fn essai() -> Result<u32, String> {
        let chemin = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "libdxmt-native.dylib".to_string());
        let h = Bibliotheque::ouvrir(&chemin).map_err(|e| format!("dlopen : {e}"))?;
        let create = h.symbole("D3D11CreateDevice");
        if create.is_null() {
            return Err("D3D11CreateDevice absent".into());
        }
        // SAFETY : signature de D3D11CreateDevice de DXMT ; objets créés ici et valides ensuite.
        unsafe {
            let create: D3d11CreateDevice = std::mem::transmute(create);
            let (a, b) = (peripherique(create)?, peripherique(create)?);
            let mut effaces = 0;
            for _ in 0..TOURS {
                let (second, premier) = tour(a, b)?;
                if second != VERT {
                    return Err(format!("le dessin lui-même est faux : {second:?}"));
                }
                if premier != VERT {
                    effaces += 1;
                }
            }
            for o in [a.1, a.0, b.1, b.0] {
                com!(o, 2, () -> u32,);
            }
            Ok(effaces)
        }
    }
}
