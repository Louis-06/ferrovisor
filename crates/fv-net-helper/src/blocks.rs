//! Blocs Objective-C et libdispatch en Rust pur (étape 19i, remplace le shim C).
//!
//! vmnet.framework rend ses résultats par des « blocs » (fermetures C d'Apple). Un bloc est une
//! petite structure en mémoire (ABI documentée par Clang, « Block Implementation Specification ») :
//!
//! ```text
//! isa         pointeur vers _NSConcreteStackBlock (le runtime sait alors le copier sur le tas)
//! flags       BLOCK_HAS_COPY_DISPOSE : on fournit des fonctions de copie et de libération
//! reserved    0
//! invoke      fonction appelée avec le bloc en premier argument, puis les arguments du callback
//! descriptor  taille du bloc + fonctions « copie » et « libération »
//! état        ici : un pointeur obtenu par `Arc::into_raw`
//! ```
//!
//! Le bloc construit ici vit sur la pile de Rust le temps de l'appel. vmnet le copie
//! (`Block_copy`) s'il veut le garder : la fonction « copie » ajoute alors une référence à l'`Arc`
//! d'état, la fonction « libération » en retire une quand le runtime détruit la copie. L'état reste
//! donc valide aussi longtemps qu'une copie du bloc existe, même si vmnet répond après notre délai.
//!
//! Aucun fil n'est créé ici : libdispatch exécute les blocs sur ses propres fils.

use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::marker::PhantomData;
use std::sync::Arc;

// libSystem : runtime des blocs et libdispatch (aucune bibliothèque tierce).
extern "C" {
    static _NSConcreteStackBlock: [*const c_void; 32];
    pub fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    pub fn dispatch_semaphore_create(value: isize) -> *mut c_void;
    pub fn dispatch_semaphore_wait(sem: *mut c_void, timeout: u64) -> isize;
    pub fn dispatch_semaphore_signal(sem: *mut c_void) -> isize;
    pub fn dispatch_time(when: u64, delta: i64) -> u64;
    pub fn dispatch_release(obj: *mut c_void);
    pub fn dispatch_async(queue: *mut c_void, block: *mut c_void);
}

/// `DISPATCH_TIME_NOW`.
pub const DISPATCH_TIME_NOW: u64 = 0;
const NSEC_PER_SEC: i64 = 1_000_000_000;
/// `BLOCK_HAS_COPY_DISPOSE` (`1 << 25`).
const BLOCK_HAS_COPY_DISPOSE: c_int = 1 << 25;

#[repr(C)]
struct Descriptor {
    reserved: c_ulong,
    size: c_ulong,
    copy: unsafe extern "C" fn(dst: *mut c_void, src: *const c_void),
    dispose: unsafe extern "C" fn(block: *const c_void),
}

#[repr(C)]
struct Layout<T> {
    isa: *const c_void,
    flags: c_int,
    reserved: c_int,
    invoke: *const c_void,
    descriptor: *const Descriptor,
    state: *const T,
}

unsafe extern "C" fn copy_helper<T>(dst: *mut c_void, _src: *const c_void) {
    // `Block_copy` a déjà recopié tout le bloc (donc le pointeur d'état) : la copie prend sa
    // propre référence.
    let state = (*(dst as *const Layout<T>)).state;
    Arc::increment_strong_count(state);
}

unsafe extern "C" fn dispose_helper<T>(block: *const c_void) {
    let state = (*(block as *const Layout<T>)).state;
    drop(Arc::from_raw(state));
}

/// Un bloc Objective-C qui porte un `Arc<T>`. À créer avec [`Block::new`], à passer à l'API C par
/// [`Block::as_ptr`] (valable seulement tant que `Block` existe : l'API doit le copier si elle le
/// garde, comme le font vmnet et libdispatch).
pub struct Block<T> {
    layout: Layout<T>,
    _state: PhantomData<Arc<T>>,
}

impl<T: Send + Sync + 'static> Block<T> {
    const DESCRIPTOR: Descriptor = Descriptor {
        reserved: 0,
        size: std::mem::size_of::<Layout<T>>() as c_ulong,
        copy: copy_helper::<T>,
        dispose: dispose_helper::<T>,
    };

    /// `invoke` : fonction `extern "C"` dont le premier argument est le pointeur du bloc
    /// (récupérer l'état avec [`state_of`]) et dont les suivants sont ceux du callback attendu.
    pub fn new(state: Arc<T>, invoke: *const c_void) -> Self {
        Block {
            layout: Layout {
                isa: std::ptr::addr_of!(_NSConcreteStackBlock) as *const c_void,
                flags: BLOCK_HAS_COPY_DISPOSE,
                reserved: 0,
                invoke,
                descriptor: &Self::DESCRIPTOR,
                state: Arc::into_raw(state),
            },
            _state: PhantomData,
        }
    }

    pub fn as_ptr(&self) -> *mut c_void {
        &self.layout as *const Layout<T> as *mut c_void
    }
}

impl<T> Drop for Block<T> {
    fn drop(&mut self) {
        // Le bloc sur la pile n'est jamais « libéré » par le runtime : on rend ici sa référence.
        // SAFETY: `state` vient de `Arc::into_raw` dans `new` ; seules les copies ont leur propre
        // référence (copy_helper).
        unsafe { drop(Arc::from_raw(self.layout.state)) };
    }
}

/// L'état porté par le bloc, depuis le premier argument de la fonction `invoke`.
///
/// # Safety
/// `block` est le pointeur reçu par `invoke` : un bloc créé par [`Block::new`] avec ce même `T`
/// (ou une copie du runtime), vivant pendant l'appel.
pub unsafe fn state_of<'a, T>(block: *const c_void) -> &'a T {
    &*(*(block as *const Layout<T>)).state
}

/// Délai en secondes pour `dispatch_semaphore_wait`.
pub fn deadline(secs: u64) -> u64 {
    // SAFETY: appel libdispatch sans pointeur.
    unsafe {
        dispatch_time(
            DISPATCH_TIME_NOW,
            i64::try_from(secs).unwrap_or(i64::MAX / NSEC_PER_SEC) * NSEC_PER_SEC,
        )
    }
}

/// Sémaphore libdispatch libéré à la destruction.
pub struct Semaphore(*mut c_void);

// SAFETY: les sémaphores libdispatch sont faits pour être signalés et attendus par des fils
// différents.
unsafe impl Send for Semaphore {}
unsafe impl Sync for Semaphore {}

impl Semaphore {
    pub fn new() -> Semaphore {
        // SAFETY: création simple ; un résultat nul ne se produit qu'en cas de mémoire épuisée.
        Semaphore(unsafe { dispatch_semaphore_create(0) })
    }

    pub fn signal(&self) {
        // SAFETY: `self.0` valide jusqu'au Drop.
        unsafe { dispatch_semaphore_signal(self.0) };
    }

    /// `true` si signalé avant `secs` secondes.
    pub fn wait(&self, secs: u64) -> bool {
        // SAFETY: idem.
        unsafe { dispatch_semaphore_wait(self.0, deadline(secs)) == 0 }
    }
}

impl Default for Semaphore {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Semaphore {
    fn drop(&mut self) {
        // SAFETY: référence créée par `new`, rendue une seule fois.
        unsafe { dispatch_release(self.0) };
    }
}

/// File libdispatch série, libérée à la destruction (vmnet garde sa propre référence).
pub struct Queue(*mut c_void);

// SAFETY: une file libdispatch accepte des blocs de tous les fils.
unsafe impl Send for Queue {}
unsafe impl Sync for Queue {}

impl Queue {
    pub fn serial(label: &std::ffi::CStr) -> Queue {
        // SAFETY: `label` est une chaîne C valide ; attr nul = file série.
        Queue(unsafe { dispatch_queue_create(label.as_ptr(), std::ptr::null()) })
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: référence créée par `serial`.
        unsafe { dispatch_release(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    extern "C" {
        fn _Block_copy(block: *const c_void) -> *mut c_void;
        fn _Block_release(block: *const c_void);
    }

    struct Probe {
        calls: AtomicU32,
        last: AtomicU32,
        done: Semaphore,
    }

    unsafe extern "C" fn invoke_u32(block: *const c_void, v: u32) {
        let p: &Probe = state_of(block);
        p.last.store(v, Ordering::SeqCst);
        p.calls.fetch_add(1, Ordering::SeqCst);
        p.done.signal();
    }

    unsafe extern "C" fn invoke_void(block: *const c_void) {
        let p: &Probe = state_of(block);
        p.calls.fetch_add(1, Ordering::SeqCst);
        p.done.signal();
    }

    fn probe() -> Arc<Probe> {
        Arc::new(Probe {
            calls: AtomicU32::new(0),
            last: AtomicU32::new(0),
            done: Semaphore::new(),
        })
    }

    #[test]
    fn copie_et_liberation_comptent_les_references() {
        let p = probe();
        let b = Block::new(p.clone(), invoke_u32 as *const c_void);
        assert_eq!(Arc::strong_count(&p), 2);
        // SAFETY: bloc valide ; copie sur le tas par le runtime d'Apple, libérée ensuite.
        let heap = unsafe { _Block_copy(b.as_ptr()) };
        assert_eq!(Arc::strong_count(&p), 3);
        drop(b);
        assert_eq!(Arc::strong_count(&p), 2);
        // Un appel de la copie, comme le ferait vmnet : le premier argument est le bloc.
        // SAFETY: la copie a l'ABI d'un bloc `void (^)(uint32_t)` ; `invoke` est de ce type.
        unsafe {
            let layout = heap as *const Layout<Probe>;
            let f: unsafe extern "C" fn(*const c_void, u32) = std::mem::transmute((*layout).invoke);
            f(heap, 77);
        }
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        assert_eq!(p.last.load(Ordering::SeqCst), 77);
        // SAFETY: on rend notre copie.
        unsafe { _Block_release(heap) };
        assert_eq!(Arc::strong_count(&p), 1);
    }

    #[test]
    fn bloc_execute_par_libdispatch_sur_un_autre_fil() {
        let p = probe();
        let q = Queue::serial(c"io.github.ferrovisor.test.blocs");
        let b = Block::new(p.clone(), invoke_void as *const c_void);
        // SAFETY: file et bloc valides ; dispatch_async copie le bloc.
        unsafe { dispatch_async(q.as_ptr(), b.as_ptr()) };
        drop(b);
        assert!(p.done.wait(10), "le bloc n'a pas été exécuté");
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        // libdispatch libère sa copie après l'exécution : l'état n'est plus retenu que par `p`.
        for _ in 0..200 {
            if Arc::strong_count(&p) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(Arc::strong_count(&p), 1);
    }

    #[test]
    fn bloc_non_copie_rend_sa_reference() {
        let p = probe();
        drop(Block::new(p.clone(), invoke_void as *const c_void));
        assert_eq!(Arc::strong_count(&p), 1);
    }

    #[test]
    fn semaphore_delai_depasse() {
        let s = Semaphore::new();
        assert!(!s.wait(0));
        s.signal();
        assert!(s.wait(1));
    }
}
