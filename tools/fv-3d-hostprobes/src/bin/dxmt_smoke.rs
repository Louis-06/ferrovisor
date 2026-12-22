//! Test hôte sans VM (ancien `scripts/lib/dxmt-smoke.c`) : charge `libdxmt-native.dylib` comme le
//! fait virglrenderer (dlopen), vérifie l'ABI embarqueur, crée un périphérique D3D11 (Metal réel),
//! puis un contexte immédiat, et sonde D3D12.
//! Usage : `dxmt_smoke /chemin/libdxmt-native.dylib`.

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("dxmt_smoke ne fonctionne que sous macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use fv_3d_hostprobes::Bibliotheque;

    type D3d11CreateDevice = unsafe extern "C" fn(
        adapter: *mut c_void,
        driver_type: i32,
        software: *mut c_void,
        flags: u32,
        levels: *const i32,
        n_levels: u32,
        sdk: u32,
        device: *mut *mut c_void,
        level_out: *mut i32,
        context: *mut *mut c_void,
    ) -> i32;
    type D3d12CreateDevice = unsafe extern "C" fn(
        adapter: *mut c_void,
        min_level: i32,
        riid: *const c_void,
        device: *mut *mut c_void,
    ) -> i32;
    type Abi = unsafe extern "C" fn() -> u32;
    type Release = unsafe extern "C" fn(*mut c_void) -> u32;

    /// `IUnknown::Release` : entrée 2 de la table virtuelle.
    ///
    /// # Safety
    /// `obj` doit être un objet COM valide.
    unsafe fn release(obj: *mut c_void) -> u32 {
        // SAFETY : un objet COM commence par le pointeur de sa vtable.
        unsafe {
            let vtbl = *(obj as *const *const *const c_void);
            let f: Release = std::mem::transmute(*vtbl.add(2));
            f(obj)
        }
    }

    pub fn run() -> i32 {
        let chemin = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "libdxmt-native.dylib".to_string());
        let h = match Bibliotheque::ouvrir(&chemin) {
            Ok(h) => h,
            Err(e) => {
                println!("dlopen KO : {e}");
                return 1;
            }
        };
        println!("dlopen OK : {chemin}");
        let abi = h.symbole("dxmt_native_abi_version");
        let version = if abi.is_null() {
            0
        } else {
            // SAFETY : symbole `uint32_t dxmt_native_abi_version(void)`.
            unsafe { std::mem::transmute::<*mut c_void, Abi>(abi)() }
        };
        println!(
            "dxmt_native_abi_version : {} {}",
            if abi.is_null() { "ABSENT" } else { "OK" },
            version
        );
        for s in [
            "D3D11CreateDevice",
            "D3D11On12CreateDevice",
            "CreateDXGIFactory1",
            "D3D10CoreCreateDevice",
            "D3D12CreateDevice",
            "D3D12SerializeRootSignature",
            "dxmt_event_create",
            "dxmt_event_dup_fd",
        ] {
            println!(
                "  symbole {s:<30} {}",
                if h.symbole(s).is_null() {
                    "absent"
                } else {
                    "présent"
                }
            );
        }
        let mut rc = 0;
        let create = h.symbole("D3D11CreateDevice");
        if create.is_null() {
            rc = 3;
        } else {
            // SAFETY : signature de D3D11CreateDevice de DXMT (ABI C) ; sorties valides.
            unsafe {
                let create: D3d11CreateDevice = std::mem::transmute(create);
                let niveaux = [0xb100i32, 0xb000]; // 11_1, 11_0
                let (mut dev, mut ctx, mut got) = (null_mut(), null_mut(), 0i32);
                let hr = create(
                    null_mut(),
                    1, /* HARDWARE */
                    null_mut(),
                    0,
                    niveaux.as_ptr(),
                    2,
                    7,
                    &mut dev,
                    &mut got,
                    &mut ctx,
                );
                println!(
                    "D3D11CreateDevice : hr=0x{:08x} niveau=0x{got:x} device={dev:p} ctx={ctx:p}",
                    hr as u32
                );
                if hr < 0 || dev.is_null() {
                    rc = 2;
                }
                if !ctx.is_null() {
                    release(ctx);
                }
                if !dev.is_null() {
                    release(dev);
                }
            }
        }
        let c12 = h.symbole("D3D12CreateDevice");
        if !c12.is_null() {
            // IID_ID3D12Device {189819f1-1db6-4b57-be54-1821339b85f7}
            static IID: [u8; 16] = [
                0xf1, 0x19, 0x98, 0x18, 0xb6, 0x1d, 0x57, 0x4b, 0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b,
                0x85, 0xf7,
            ];
            // SAFETY : signature de D3D12CreateDevice de DXMT (ABI C).
            unsafe {
                let c12: D3d12CreateDevice = std::mem::transmute(c12);
                let mut dev = null_mut();
                let hr = c12(null_mut(), 0xb000, IID.as_ptr().cast(), &mut dev);
                println!("D3D12CreateDevice : hr=0x{:08x} device={dev:p}", hr as u32);
                if !dev.is_null() {
                    release(dev);
                }
            }
        }
        rc
    }
}
