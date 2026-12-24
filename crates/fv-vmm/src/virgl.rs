//! Liaison dynamique avec `libvirglrenderer` (jalon 10h : virtio-gpu 3D).
//!
//! La bibliothèque n'est **jamais liée** à `fv-vmm` : elle est chargée à l'exécution par `dlopen`
//! depuis le préfixe 3D de Ferrovisor (`Resources/3d` de l'app, `FV_3D_PREFIX`, `~/.ferrovisor/3d`), construit par `scripts/build-3d-stack.sh` ou extrait d'une pile existante par
//! `scripts/package-3d-stack.sh` (install names en `@rpath` : le préfixe peut être déplacé). Sans elle, `fv-vmm` se construit et tourne en 2D ; seule
//! l'option `--gpu virgl` échoue, avec un message explicite.
//!
//! Modèle d'usage (comme `hw/display/virtio-gpu-virgl.c` de QEMU) : une seule initialisation par processus, tous les
//! appels depuis un même fil. Sous Windows, sans moteur OpenGL (`VIRGL_RENDERER_NO_VIRGL`) : Venus et Neptune seulement, qui
//! passent par le serveur de rendu `virgl_render_server`. Sous Linux, avec OpenGL, dans un processus à part
//! ([`crate::glproc`]). Les clôtures retirées arrivent par les rappels `write_context_fence` (depuis un fil quelconque de la
//! bibliothèque) et sont renvoyées au fil de travail par un canal.

use std::ffi::{c_char, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

// Drapeaux de `virgl_renderer_init` (virglrenderer.h).
pub const FLAG_THREAD_SYNC: c_int = 1 << 1;
pub const FLAG_VENUS: c_int = 1 << 6;
pub const FLAG_NO_VIRGL: c_int = 1 << 7;
pub const FLAG_ASYNC_FENCE_CB: c_int = 1 << 8;
pub const FLAG_RENDER_SERVER: c_int = 1 << 9;
pub const FLAG_NEPTUNE: c_int = 1 << 15;

/// Identifiants de capsets (virtio-gpu).
pub const CAPSET_VIRGL: u32 = 1;
pub const CAPSET_VIRGL2: u32 = 2;
pub const CAPSET_VENUS: u32 = 4;
pub const CAPSET_NEPTUNE: u32 = 7;

/// `virgl_renderer_callbacks` (version 4).
#[repr(C)]
pub struct Callbacks {
    pub version: c_int,
    pub write_fence: Option<extern "C" fn(*mut c_void, u32)>,
    pub create_gl_context:
        Option<extern "C" fn(*mut c_void, c_int, *mut crate::glctx::CtxParam) -> *mut c_void>,
    pub destroy_gl_context: Option<extern "C" fn(*mut c_void, *mut c_void)>,
    pub make_current: Option<extern "C" fn(*mut c_void, c_int, *mut c_void) -> c_int>,
    pub get_drm_fd: Option<extern "C" fn()>,
    pub write_context_fence: Option<extern "C" fn(*mut c_void, u32, u32, u64)>,
    pub get_server_fd: Option<extern "C" fn()>,
    pub get_egl_display: Option<extern "C" fn()>,
}

/// `virgl_renderer_resource_create_args` (ressource `vrend`, OpenGL).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CreateArgs {
    pub handle: u32,
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_size: u32,
    pub last_level: u32,
    pub nr_samples: u32,
    pub flags: u32,
}

/// `struct virgl_box` : boîte de transfert (x, y, z, largeur, hauteur, profondeur).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VBox {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub w: u32,
    pub h: u32,
    pub d: u32,
}

/// `virgl_renderer_resource_create_blob_args`.
#[repr(C)]
pub struct CreateBlobArgs {
    pub res_handle: u32,
    pub ctx_id: u32,
    pub blob_mem: u32,
    pub blob_flags: u32,
    pub blob_id: u64,
    pub size: u64,
    pub iovecs: *const libc::iovec,
    pub num_iovs: u32,
}

/// `virgl_renderer_resource_info`.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct ResourceInfo {
    pub handle: u32,
    pub virgl_format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub flags: u32,
    pub tex_id: u32,
    pub stride: u32,
    pub drm_fourcc: c_int,
    pub fd: c_int,
}

/// Événement de clôture retiré par la bibliothèque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FenceEvent {
    pub ctx_id: u32,
    pub ring_idx: u32,
    pub fence_id: u64,
}

/// Fonctions résolues de la bibliothèque (pointeurs valides tant que le processus vit : la
/// bibliothèque n'est jamais déchargée).
#[derive(Clone, Copy)]
pub struct Virgl {
    init: unsafe extern "C" fn(*mut c_void, c_int, *mut Callbacks) -> c_int,
    reset: unsafe extern "C" fn(),
    get_cap_set: unsafe extern "C" fn(u32, *mut u32, *mut u32),
    fill_caps: unsafe extern "C" fn(u32, u32, *mut c_void),
    context_create_with_flags: unsafe extern "C" fn(u32, u32, u32, *const c_char) -> c_int,
    context_destroy: unsafe extern "C" fn(u32),
    submit_cmd: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    resource_create_blob: unsafe extern "C" fn(*const CreateBlobArgs) -> c_int,
    resource_unref: unsafe extern "C" fn(u32),
    resource_attach_iov: unsafe extern "C" fn(c_int, *mut libc::iovec, c_int) -> c_int,
    resource_detach_iov: unsafe extern "C" fn(c_int, *mut *mut libc::iovec, *mut c_int),
    resource_map: unsafe extern "C" fn(u32, *mut *mut c_void, *mut u64) -> c_int,
    resource_unmap: unsafe extern "C" fn(u32) -> c_int,
    resource_get_map_info: unsafe extern "C" fn(u32, *mut u32) -> c_int,
    resource_get_info: unsafe extern "C" fn(c_int, *mut ResourceInfo) -> c_int,
    ctx_attach_resource: unsafe extern "C" fn(c_int, c_int),
    ctx_detach_resource: unsafe extern "C" fn(c_int, c_int),
    context_create_fence: unsafe extern "C" fn(u32, u32, u32, u64) -> c_int,
    poll: unsafe extern "C" fn(),
    resource_create: unsafe extern "C" fn(*mut CreateArgs, *mut libc::iovec, u32) -> c_int,
    transfer_read_iov: unsafe extern "C" fn(
        u32,
        u32,
        u32,
        u32,
        u32,
        *mut VBox,
        u64,
        *mut libc::iovec,
        c_int,
    ) -> c_int,
    transfer_write_iov: unsafe extern "C" fn(
        u32,
        u32,
        c_int,
        u32,
        u32,
        *mut VBox,
        u64,
        *mut libc::iovec,
        u32,
    ) -> c_int,
    create_fence: unsafe extern "C" fn(c_int, u32) -> c_int,
}

/// Canal vers le fil de travail : les rappels de la bibliothèque n'y déposent que des
/// événements, jamais d'appel retour dans la bibliothèque.
type FenceSink = Box<dyn Fn(FenceEvent) + Send + Sync>;
static SINK: Mutex<Option<FenceSink>> = Mutex::new(None);

extern "C" fn cb_write_context_fence(
    _cookie: *mut c_void,
    ctx_id: u32,
    ring_idx: u32,
    fence_id: u64,
) {
    emit_fence(FenceEvent {
        ctx_id,
        ring_idx,
        fence_id,
    });
}

extern "C" fn cb_write_fence(_cookie: *mut c_void, fence: u32) {
    // Clôtures « globales » (sans anneau) de `vrend` : contexte 0 et anneau `u32::MAX` dans
    // l'événement (aucun contexte réel n'a l'identifiant 0).
    emit_fence(FenceEvent {
        ctx_id: 0,
        ring_idx: u32::MAX,
        fence_id: u64::from(fence),
    });
}

/// Transmet une clôture retirée au récepteur installé.
pub fn emit_fence(e: FenceEvent) {
    if let Ok(g) = SINK.lock() {
        if let Some(f) = g.as_ref() {
            f(e);
        }
    }
}

/// Installe (ou retire) le récepteur des clôtures retirées.
pub fn set_fence_sink(sink: Option<FenceSink>) {
    if let Ok(mut g) = SINK.lock() {
        *g = sink;
    }
}

struct Loaded {
    api: Virgl,
    prefix: PathBuf,
}

static LOADED: OnceLock<Result<Loaded, String>> = OnceLock::new();
static INIT: Mutex<bool> = Mutex::new(false);
static GL_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CALLBACKS: OnceLock<usize> = OnceLock::new();

/// Préfixes candidats de la pile 3D : `FV_VMM_3D_PREFIX`, `FV_3D_PREFIX`, `Resources/3d` de l'app (relatif à
/// l'exécutable : `../Resources/3d`), `~/.ferrovisor/3d` (en
/// pratique le backend passe toujours `--3d-prefix`). Même ordre que `fv_backend::host3d`.
pub fn candidate_prefixes() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("FV_VMM_3D_PREFIX").filter(|p| !p.is_empty()) {
        v.push(PathBuf::from(p));
    }
    if let Some(p) = std::env::var_os("FV_3D_PREFIX").filter(|p| !p.is_empty()) {
        v.push(PathBuf::from(p));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        v.push(dir.join("../Resources/3d"));
    }
    if let Some(d) = fv_net::dev_dir() {
        v.push(d.join("3d"));
    }
    v
}

/// Premier préfixe qui contient `lib/libvirglrenderer.1.dylib` et le serveur de rendu.
pub fn find_prefix(explicit: Option<&Path>) -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = explicit.map(|p| vec![p.to_path_buf()]).unwrap_or_default();
    c.extend(candidate_prefixes());
    c.into_iter().find(|p| {
        p.join("lib/libvirglrenderer.1.dylib").is_file()
            && p.join("libexec/virgl_render_server").is_file()
    })
}

fn sym<T: Copy>(lib: *mut c_void, name: &str) -> Result<T, String> {
    let c = CString::new(name).unwrap();
    // SAFETY: `lib` provient de dlopen ; le type `T` est un pointeur de fonction de même taille.
    let p = unsafe { libc::dlsym(lib, c.as_ptr()) };
    if p.is_null() {
        return Err(format!("symbole {name} absent de libvirglrenderer"));
    }
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: signature vérifiée par le fichier d'en-tête virglrenderer.h.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
}

fn load(prefix: &Path) -> Result<Loaded, String> {
    let lib_path = prefix.join("lib/libvirglrenderer.1.dylib");
    let c = CString::new(lib_path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: chargement d'une bibliothèque de l'utilisateur ; jamais déchargée.
    let lib = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        // SAFETY: dlerror renvoie une chaîne statique ou nulle.
        let e = unsafe { libc::dlerror() };
        let msg = if e.is_null() {
            "erreur inconnue".to_string()
        } else {
            // SAFETY: chaîne C terminée par un zéro.
            unsafe { std::ffi::CStr::from_ptr(e) }
                .to_string_lossy()
                .into_owned()
        };
        return Err(format!("dlopen {} : {msg}", lib_path.display()));
    }
    let api = Virgl {
        init: sym(lib, "virgl_renderer_init")?,
        reset: sym(lib, "virgl_renderer_reset")?,
        get_cap_set: sym(lib, "virgl_renderer_get_cap_set")?,
        fill_caps: sym(lib, "virgl_renderer_fill_caps")?,
        context_create_with_flags: sym(lib, "virgl_renderer_context_create_with_flags")?,
        context_destroy: sym(lib, "virgl_renderer_context_destroy")?,
        submit_cmd: sym(lib, "virgl_renderer_submit_cmd")?,
        resource_create_blob: sym(lib, "virgl_renderer_resource_create_blob")?,
        resource_unref: sym(lib, "virgl_renderer_resource_unref")?,
        resource_attach_iov: sym(lib, "virgl_renderer_resource_attach_iov")?,
        resource_detach_iov: sym(lib, "virgl_renderer_resource_detach_iov")?,
        resource_map: sym(lib, "virgl_renderer_resource_map")?,
        resource_unmap: sym(lib, "virgl_renderer_resource_unmap")?,
        resource_get_map_info: sym(lib, "virgl_renderer_resource_get_map_info")?,
        resource_get_info: sym(lib, "virgl_renderer_resource_get_info")?,
        ctx_attach_resource: sym(lib, "virgl_renderer_ctx_attach_resource")?,
        ctx_detach_resource: sym(lib, "virgl_renderer_ctx_detach_resource")?,
        context_create_fence: sym(lib, "virgl_renderer_context_create_fence")?,
        poll: sym(lib, "virgl_renderer_poll")?,
        resource_create: sym(lib, "virgl_renderer_resource_create")?,
        transfer_read_iov: sym(lib, "virgl_renderer_transfer_read_iov")?,
        transfer_write_iov: sym(lib, "virgl_renderer_transfer_write_iov")?,
        create_fence: sym(lib, "virgl_renderer_create_fence")?,
    };
    Ok(Loaded {
        api,
        prefix: prefix.to_path_buf(),
    })
}

/// Dossier des caches de l'utilisateur, celui de macOS (`/var/folders/…/C`).
pub(crate) fn user_cache() -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: tampon de la taille annoncée ; le résultat est terminé par un zéro.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    let base = std::ffi::CStr::from_bytes_until_nul(&buf).ok()?;
    if n == 0 || n > buf.len() || base.is_empty() {
        return None;
    }
    Some(base.to_str().ok()?.into())
}

/// Dossier du cache de shaders de la VM rangée dans `vm`, créé au besoin parmi les caches de macOS.
fn shader_cache(vm: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    vm.hash(&mut h);
    let dir = user_cache()?
        .join("dxmt")
        .join(format!("vm-{:016x}", h.finish()));
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Variables d'environnement lues par virglrenderer, le serveur de rendu et Neptune/DXMT : mêmes
/// valeurs que l'ancien lanceur de la pile 3D. À poser avant l'initialisation.
fn set_environment(prefix: &Path) {
    let p = |rel: &str| prefix.join(rel).to_string_lossy().into_owned();
    let dxmt = p("lib/libdxmt-native.dylib");
    let set_default = |k: &str, v: String| {
        if std::env::var_os(k).is_none() {
            std::env::set_var(k, v);
        }
    };
    set_default("NPT_BACKEND", "dxmt".into());
    set_default("NPT_D3D11_LIBRARY_PATH", dxmt.clone());
    set_default("NPT_DXGI_LIBRARY_PATH", dxmt.clone());
    set_default("NPT_D3D12_LIBRARY_PATH", dxmt);
    set_default("RENDER_SERVER_EXEC_PATH", p("libexec/virgl_render_server"));
    set_default("DXMT_LOG_PATH", "none".into());
    // Un cache de shaders par VM : un processus de rendu détourné ne peut pas en glisser un dans une autre VM.
    if let Some(c) = std::env::current_dir().ok().and_then(|d| shader_cache(&d)) {
        set_default("DXMT_SHADER_CACHE_PATH", c.to_string_lossy().into_owned());
    }
    // Venus (Vulkan) : le serveur de rendu charge libMoltenVK.dylib par son nom nu. Facultatif : Direct3D 11
    // (Neptune/DXMT) n'en a pas besoin (17c). Seule la copie du préfixe est utilisée (livrée dans l'app, étape 27a) :
    // jamais celle d'un autre logiciel du Mac. Sans elle, Venus est simplement indisponible.
    let mut fb = std::env::var("DYLD_FALLBACK_LIBRARY_PATH").unwrap_or_default();
    if !fb.is_empty() {
        fb.push(':');
    }
    fb.push_str(&p("lib"));
    std::env::set_var("DYLD_FALLBACK_LIBRARY_PATH", fb);
}

/// Charge la bibliothèque (une fois par processus). `explicit` : préfixe imposé.
pub fn api(explicit: Option<&Path>) -> Result<Virgl, String> {
    LOADED
        .get_or_init(|| {
            let prefix = find_prefix(explicit).ok_or_else(|| {
                "pile 3D introuvable (lib/libvirglrenderer.1.dylib et libexec/virgl_render_server) : \
                 construisez-la avec scripts/build-3d-stack.sh, ou extrayez-la d'une pile existante avec \
                 scripts/package-3d-stack.sh, puis indiquez --3d-prefix / FV_VMM_3D_PREFIX / FV_3D_PREFIX \
                 (ou placez-la dans ~/.ferrovisor/3d)"
                    .to_string()
            })?;
            load(&prefix)
        })
        .as_ref()
        .map(|l| l.api)
        .map_err(Clone::clone)
}

/// Préfixe effectivement chargé.
pub fn loaded_prefix() -> Option<PathBuf> {
    LOADED.get()?.as_ref().ok().map(|l| l.prefix.clone())
}

impl Virgl {
    /// Initialise le moteur (idempotent). `gl` faux : Venus + Neptune via le serveur de rendu, sans
    /// GL (Windows). `gl` vrai (Linux, étape 20c) : moteur `vrend` (OpenGL, capsets virgl) par
    /// CGL, plus Venus ; Neptune (Direct3D 11) n'est pas demandé.
    pub fn init_once(&self, gl: bool) -> Result<(), String> {
        let mut done = INIT.lock().unwrap();
        if *done {
            return if GL_MODE.load(std::sync::atomic::Ordering::Acquire) == gl {
                Ok(())
            } else {
                Err("le moteur 3D est déjà initialisé dans l'autre mode (GL/sans GL)".into())
            };
        }
        if gl {
            crate::glctx::available()?;
        }
        if let Some(p) = loaded_prefix() {
            set_environment(&p);
        }
        // Rappels : version 3 (clôtures par contexte). Allocation volontairement conservée.
        let cbs = CALLBACKS.get_or_init(|| {
            Box::into_raw(Box::new(Callbacks {
                version: 4,
                write_fence: Some(cb_write_fence),
                create_gl_context: gl.then_some(crate::glctx::create_gl_context),
                destroy_gl_context: gl.then_some(crate::glctx::destroy_gl_context),
                make_current: gl.then_some(crate::glctx::make_current),
                get_drm_fd: None,
                write_context_fence: Some(cb_write_context_fence),
                get_server_fd: None,
                get_egl_display: None,
            })) as usize
        });
        let mut flags = if gl {
            FLAG_VENUS | FLAG_RENDER_SERVER
        } else {
            FLAG_NO_VIRGL | FLAG_VENUS | FLAG_NEPTUNE | FLAG_RENDER_SERVER
        };
        // Les clôtures sont retirées par `poll` appelé depuis le fil de travail (pas d'eventfd
        // sous macOS) : `ASYNC_FENCE_CB` seul, comme l'ancienne pile de Ferrovisor.
        flags |= FLAG_ASYNC_FENCE_CB;
        if std::env::var_os("FV_VMM_3D_THREAD_SYNC").is_some() {
            flags |= FLAG_THREAD_SYNC;
        }
        // SAFETY: appelé une fois, les rappels vivent jusqu'à la fin du processus.
        let r = unsafe { (self.init)(1 as *mut c_void, flags, *cbs as *mut Callbacks) };
        if r != 0 {
            return Err(format!("virgl_renderer_init a échoué ({r})"));
        }
        GL_MODE.store(gl, std::sync::atomic::Ordering::Release);
        *done = true;
        Ok(())
    }

    pub fn reset(&self) {
        // SAFETY: moteur initialisé.
        unsafe { (self.reset)() }
    }

    /// `(version max, taille max)` d'un capset ; taille 0 : absent.
    pub fn cap_set(&self, id: u32) -> (u32, u32) {
        let (mut v, mut s) = (0u32, 0u32);
        // SAFETY: pointeurs valides vers deux entiers.
        unsafe { (self.get_cap_set)(id, &mut v, &mut s) };
        (v, s)
    }

    pub fn fill_caps(&self, id: u32, version: u32, buf: &mut [u8]) {
        // SAFETY: `buf` mesure au moins la taille maximale du capset (vérifiée par l'appelant).
        unsafe { (self.fill_caps)(id, version, buf.as_mut_ptr().cast()) }
    }

    pub fn context_create(&self, ctx: u32, flags: u32, name: &str) -> c_int {
        let n = CString::new(name.replace('\0', "")).unwrap();
        // SAFETY: chaîne C valide pendant l'appel.
        unsafe {
            (self.context_create_with_flags)(ctx, flags, n.as_bytes().len() as u32, n.as_ptr())
        }
    }

    pub fn context_destroy(&self, ctx: u32) {
        // SAFETY: simple identifiant.
        unsafe { (self.context_destroy)(ctx) }
    }

    /// Soumet un tampon de commandes (aligné sur 4 octets : `words` est un `u32`).
    pub fn submit(&self, ctx: u32, words: &mut [u32]) -> c_int {
        // SAFETY: tampon valide de `words.len()` mots ; la bibliothèque ne le modifie pas.
        unsafe {
            (self.submit_cmd)(
                words.as_mut_ptr().cast(),
                ctx as c_int,
                words.len() as c_int,
            )
        }
    }

    /// # Safety
    /// Les `iov` doivent rester valides jusqu'à la destruction de la ressource.
    pub unsafe fn create_blob(&self, args: &CreateBlobArgs) -> c_int {
        (self.resource_create_blob)(args)
    }

    pub fn resource_unref(&self, id: u32) {
        // SAFETY: simple identifiant.
        unsafe { (self.resource_unref)(id) }
    }

    /// # Safety
    /// Les `iov` doivent rester valides jusqu'au détachement.
    pub unsafe fn attach_iov(&self, id: u32, iov: *mut libc::iovec, n: c_int) -> c_int {
        (self.resource_attach_iov)(id as c_int, iov, n)
    }

    pub fn detach_iov(&self, id: u32) {
        let mut p: *mut libc::iovec = std::ptr::null_mut();
        let mut n: c_int = 0;
        // SAFETY: pointeurs de sortie valides.
        unsafe { (self.resource_detach_iov)(id as c_int, &mut p, &mut n) }
    }

    /// Pointeur hôte et taille de la ressource (mappage conservé par la bibliothèque).
    pub fn map(&self, id: u32) -> Result<(*mut u8, u64), c_int> {
        let mut p: *mut c_void = std::ptr::null_mut();
        let mut size = 0u64;
        // SAFETY: pointeurs de sortie valides.
        let r = unsafe { (self.resource_map)(id, &mut p, &mut size) };
        if r != 0 || p.is_null() {
            return Err(if r != 0 { r } else { -libc::EINVAL });
        }
        Ok((p.cast(), size))
    }

    pub fn unmap(&self, id: u32) -> c_int {
        // SAFETY: simple identifiant.
        unsafe { (self.resource_unmap)(id) }
    }

    pub fn map_info(&self, id: u32) -> u32 {
        let mut m = 0u32;
        // SAFETY: pointeur de sortie valide.
        unsafe { (self.resource_get_map_info)(id, &mut m) };
        m
    }

    pub fn info(&self, id: u32) -> Option<ResourceInfo> {
        let mut i = ResourceInfo::default();
        // SAFETY: pointeur de sortie valide.
        (unsafe { (self.resource_get_info)(id as c_int, &mut i) } == 0).then_some(i)
    }

    pub fn ctx_attach(&self, ctx: u32, res: u32) {
        // SAFETY: simples identifiants.
        unsafe { (self.ctx_attach_resource)(ctx as c_int, res as c_int) }
    }

    pub fn ctx_detach(&self, ctx: u32, res: u32) {
        // SAFETY: simples identifiants.
        unsafe { (self.ctx_detach_resource)(ctx as c_int, res as c_int) }
    }

    pub fn context_fence(&self, ctx: u32, flags: u32, ring: u32, fence: u64) -> c_int {
        // SAFETY: simples valeurs.
        unsafe { (self.context_create_fence)(ctx, flags, ring, fence) }
    }

    pub fn poll(&self) {
        // SAFETY: moteur initialisé.
        unsafe { (self.poll)() }
    }

    /// Crée une ressource `vrend` (texture, tampon, etc. OpenGL). Sans `iov` : le support de
    /// l'invité est attaché ensuite par `attach_iov`.
    pub fn resource_create(&self, args: &mut CreateArgs) -> c_int {
        // SAFETY: structure valide pendant l'appel ; aucun `iov`.
        unsafe { (self.resource_create)(args, std::ptr::null_mut(), 0) }
    }

    /// Copie le support de l'invité de la ressource vers sa texture hôte.
    #[allow(clippy::too_many_arguments)] // reflète l'API C (id, contexte, niveau, style, boîte, offset, iov)
    pub fn transfer_to_host(
        &self,
        id: u32,
        ctx: u32,
        level: u32,
        stride: u32,
        layer_stride: u32,
        b: &mut VBox,
        offset: u64,
    ) -> c_int {
        // SAFETY: boîte valide ; `iov` nul : le moteur utilise le support attaché.
        unsafe {
            (self.transfer_write_iov)(
                id,
                ctx,
                level as c_int,
                stride,
                layer_stride,
                b,
                offset,
                std::ptr::null_mut(),
                0,
            )
        }
    }

    /// Copie la texture hôte vers le support de l'invité (`iov` nul) ou vers `iov`.
    ///
    /// # Safety
    /// `iov`, s'il est fourni, doit pointer des mémoires valides pendant l'appel.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn transfer_from_host(
        &self,
        id: u32,
        ctx: u32,
        level: u32,
        stride: u32,
        layer_stride: u32,
        b: &mut VBox,
        offset: u64,
        iov: *mut libc::iovec,
        n: c_int,
    ) -> c_int {
        (self.transfer_read_iov)(id, ctx, level, stride, layer_stride, b, offset, iov, n)
    }

    /// Clôture « globale » (commande sans anneau) : retirée par `write_fence` (32 bits).
    pub fn create_fence(&self, fence: u32, ctx: u32) -> c_int {
        // SAFETY: simples valeurs.
        unsafe { (self.create_fence)(fence as c_int, ctx) }
    }
}

/// Reçoit les clôtures retirées dans `tx` (remplace un récepteur précédent).
pub fn forward_fences_to<T: Send + 'static>(
    tx: Sender<T>,
    wrap: impl Fn(FenceEvent) -> T + Send + Sync + 'static,
) {
    let tx = Mutex::new(tx);
    set_fence_sink(Some(Box::new(move |e| {
        if let Ok(t) = tx.lock() {
            let _ = t.send(wrap(e));
        }
    })));
}
