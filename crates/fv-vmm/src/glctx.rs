//! Contextes OpenGL de l'hôte pour le moteur `vrend` de `virglrenderer` (étape 20c).
//!
//! `virglrenderer` ne sait pas ouvrir seule un affichage GL sous macOS : l'appelant lui fournit les
//! rappels `create_gl_context`, `destroy_gl_context` et `make_current`. On passe directement par
//! **CGL** (l'interface de contextes de `OpenGL.framework`, déprécié mais présent sur tout macOS) :
//! profil **cœur 4.1**, sans fenêtre (les rendus vont dans des objets de tampon d'image), contextes
//! partagés avec le contexte racine. Aucun ANGLE : le rendu GL de l'invité est celui du pilote
//! OpenGL d'Apple, lui-même au-dessus de Metal.
//!
//! `OpenGL.framework` est chargé par `dlopen` (rien n'est lié à `fv-vmm` : sans GL disponible, la 3D
//! GL est simplement refusée avec un message, Venus et la 2D restent intacts).

// Rappels C appelés par la bibliothèque avec ses propres pointeurs (jamais par du code Rust).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_int, c_void, CString};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::OnceLock;

const OPENGL_FRAMEWORK: &str = "/System/Library/Frameworks/OpenGL.framework/OpenGL";

// Attributs de format de pixels CGL (CGLTypes.h).
const K_CGL_PFA_ACCELERATED: c_int = 73;
const K_CGL_PFA_OPENGL_PROFILE: c_int = 99;
const K_CGL_OGLP_VERSION_GL4_CORE: c_int = 0x4100;

/// `virgl_renderer_gl_ctx_param`.
#[repr(C)]
pub struct CtxParam {
    pub version: c_int,
    pub shared: bool,
    pub major_ver: c_int,
    pub minor_ver: c_int,
    pub compat_ctx: c_int,
}

struct Cgl {
    choose_pixel_format: unsafe extern "C" fn(*const c_int, *mut *mut c_void, *mut c_int) -> c_int,
    destroy_pixel_format: unsafe extern "C" fn(*mut c_void) -> c_int,
    create_context: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> c_int,
    destroy_context: unsafe extern "C" fn(*mut c_void) -> c_int,
    set_current_context: unsafe extern "C" fn(*mut c_void) -> c_int,
}

static CGL: OnceLock<Result<Cgl, String>> = OnceLock::new();
/// Contexte racine : les contextes partagés (`shared`) en héritent leurs objets (textures, tampons).
static ROOT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

fn sym<T: Copy>(lib: *mut c_void, name: &str) -> Result<T, String> {
    let c = CString::new(name).unwrap();
    // SAFETY: `lib` provient de dlopen ; `T` est un pointeur de fonction.
    let p = unsafe { libc::dlsym(lib, c.as_ptr()) };
    if p.is_null() {
        return Err(format!("symbole {name} absent d'OpenGL.framework"));
    }
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: signatures de CGL (CGLCurrent.h, CGLContext.h).
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
}

fn load() -> Result<Cgl, String> {
    let path = CString::new(OPENGL_FRAMEWORK).unwrap();
    // SAFETY: bibliothèque système, jamais déchargée.
    let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        return Err("OpenGL.framework indisponible (dlopen)".into());
    }
    Ok(Cgl {
        choose_pixel_format: sym(lib, "CGLChoosePixelFormat")?,
        destroy_pixel_format: sym(lib, "CGLDestroyPixelFormat")?,
        create_context: sym(lib, "CGLCreateContext")?,
        destroy_context: sym(lib, "CGLDestroyContext")?,
        set_current_context: sym(lib, "CGLSetCurrentContext")?,
    })
}

fn cgl() -> Option<&'static Cgl> {
    CGL.get_or_init(load).as_ref().ok()
}

/// Vrai si CGL est utilisable (le moteur GL peut alors être demandé).
pub fn available() -> Result<(), String> {
    CGL.get_or_init(load)
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// Rappel `create_gl_context` : contexte cœur 4.1 (le maximum d'OpenGL sous macOS), partagé avec la
/// racine si `param.shared`. Renvoie nul en cas d'échec (le moteur essaie alors une version plus basse).
pub extern "C" fn create_gl_context(
    _cookie: *mut c_void,
    _scanout: c_int,
    param: *mut CtxParam,
) -> *mut c_void {
    let Some(c) = cgl() else {
        return std::ptr::null_mut();
    };
    let (shared, major, minor) = if param.is_null() {
        (false, 0, 0)
    } else {
        // SAFETY: structure fournie par la bibliothèque pour la durée de l'appel.
        let p = unsafe { &*param };
        (p.shared, p.major_ver, p.minor_ver)
    };
    // Au-delà de 4.1 : refusé, pour que le moteur retombe tout de suite sur la version réelle.
    if major > 4 || (major == 4 && minor > 1) {
        return std::ptr::null_mut();
    }
    let attrs: [c_int; 5] = [
        K_CGL_PFA_OPENGL_PROFILE,
        K_CGL_OGLP_VERSION_GL4_CORE,
        K_CGL_PFA_ACCELERATED,
        0,
        0,
    ];
    let mut pf: *mut c_void = std::ptr::null_mut();
    let mut n: c_int = 0;
    // SAFETY: attributs terminés par zéro ; sorties valides.
    if unsafe { (c.choose_pixel_format)(attrs.as_ptr(), &mut pf, &mut n) } != 0 || pf.is_null() {
        return std::ptr::null_mut();
    }
    let root = ROOT.load(Ordering::Acquire);
    let share = if shared { root } else { std::ptr::null_mut() };
    let mut ctx: *mut c_void = std::ptr::null_mut();
    // SAFETY: format de pixels valide ; `share` nul ou contexte vivant.
    let r = unsafe { (c.create_context)(pf, share, &mut ctx) };
    // SAFETY: format obtenu ci-dessus.
    unsafe { (c.destroy_pixel_format)(pf) };
    if r != 0 || ctx.is_null() {
        return std::ptr::null_mut();
    }
    if !shared {
        ROOT.store(ctx, Ordering::Release);
    }
    ctx
}

/// Rappel `destroy_gl_context`.
pub extern "C" fn destroy_gl_context(_cookie: *mut c_void, ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let Some(c) = cgl() else { return };
    let _ = ROOT.compare_exchange(
        ctx,
        std::ptr::null_mut(),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    // SAFETY: contexte créé par `create_gl_context`, détruit une fois.
    unsafe { (c.destroy_context)(ctx) };
}

/// Rappel `make_current` : 0 en cas de succès, une erreur négative sinon.
pub extern "C" fn make_current(_cookie: *mut c_void, _scanout: c_int, ctx: *mut c_void) -> c_int {
    let Some(c) = cgl() else {
        return -libc::ENODEV;
    };
    // SAFETY: `ctx` nul (aucun contexte) ou contexte vivant.
    if unsafe { (c.set_current_context)(ctx) } == 0 {
        0
    } else {
        -libc::EINVAL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgl_se_charge_et_cree_un_contexte_coeur() {
        // Sans accès graphique (CI sans GPU), le test se contente de ne rien affirmer.
        if available().is_err() {
            return;
        }
        let mut p = CtxParam {
            version: 2,
            shared: false,
            major_ver: 4,
            minor_ver: 1,
            compat_ctx: 0,
        };
        let ctx = create_gl_context(std::ptr::null_mut(), 0, &mut p);
        if ctx.is_null() {
            return;
        }
        assert_eq!(make_current(std::ptr::null_mut(), 0, ctx), 0);
        assert_eq!(
            make_current(std::ptr::null_mut(), 0, std::ptr::null_mut()),
            0
        );
        destroy_gl_context(std::ptr::null_mut(), ctx);
        assert!(ROOT.load(Ordering::Acquire).is_null());
    }

    #[test]
    fn version_au_dela_de_4_1_refusee() {
        let mut p = CtxParam {
            version: 2,
            shared: false,
            major_ver: 4,
            minor_ver: 6,
            compat_ctx: 0,
        };
        assert!(create_gl_context(std::ptr::null_mut(), 0, &mut p).is_null());
        p.major_ver = 5;
        p.minor_ver = 0;
        assert!(create_gl_context(std::ptr::null_mut(), 0, &mut p).is_null());
    }
}
