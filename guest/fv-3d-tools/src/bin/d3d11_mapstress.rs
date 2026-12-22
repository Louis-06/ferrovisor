//! Sonde de contrainte (phase 14, portée en Rust à l'étape 19j ; plantage après la vérification du
//! pilote) : mappe une texture « staging » Direct3D 11 et écrit dedans en boucle avec des
//! instructions SIMD sans décodage matériel (`stp s16, s17, [x]`, `ldp q0, q1`, `str q0`...),
//! pendant que l'hôte réinitialise le périphérique PCI (`pnputil /restart-device`). Si le mappage
//! vit dans la fenêtre PCI du GPU (BAR de mémoire partagée), les accès pendant que le décodage
//! mémoire est coupé ne doivent pas arrêter la machine virtuelle.
//! Usage : `d3d11_mapstress.exe [secondes]`.

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d11_mapstress ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::io::Write;

    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_FLAG,
        D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ_WRITE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::SystemInformation::GetTickCount;

    fn hr<T>(r: &windows::core::Result<T>) -> u32 {
        r.as_ref().map_or_else(|e| e.code().0 as u32, |_| 0)
    }

    /// Les accès SIMD de l'ancienne sonde : écriture, lecture et copie de 64 octets sans décodage
    /// matériel de l'instruction (instructions à adresse de base seule).
    #[cfg(target_arch = "aarch64")]
    unsafe fn acces_simd(q: *mut u8) {
        // SAFETY (appelant) : `q` pointe sur au moins 64 octets lisibles et écrivables.
        unsafe {
            std::arch::asm!(
                "stp s16, s17, [{0}]",
                "stp d2, d3, [{0}, #16]",
                "stp q4, q5, [{0}, #32]",
                "ldp q6, q7, [{0}]",
                "str q0, [{0}, #48]",
                "ldr q1, [{0}, #48]",
                in(reg) q,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _,
                out("v6") _, out("v7") _, out("v16") _, out("v17") _,
                options(nostack),
            );
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    unsafe fn acces_simd(q: *mut u8) {
        // SAFETY (appelant) : `q` est valide en écriture.
        unsafe { q.write_volatile(1) };
    }

    pub fn run() -> i32 {
        let secs: i64 = std::env::args()
            .nth(1)
            .map_or(30, |s| s.trim().parse().unwrap_or(0));
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        let mut fl = D3D_FEATURE_LEVEL(0);
        // SAFETY : pointeurs de sortie valides.
        let r = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                Some(&mut fl),
                Some(&mut ctx),
            )
        };
        println!("D3D11CreateDevice = 0x{:08x}", hr(&r));
        let (Ok(()), Some(dev), Some(ctx)) = (r, dev, ctx) else {
            return 1;
        };
        let td = D3D11_TEXTURE2D_DESC {
            Width: 1024,
            Height: 1024,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32,
            MiscFlags: 0,
        };
        let mut st: Option<ID3D11Texture2D> = None;
        // SAFETY : descripteur et sortie valides.
        let r = unsafe { dev.CreateTexture2D(&td, None, Some(&mut st)) };
        println!("CreateTexture2D(staging) = 0x{:08x}", hr(&r));
        let (Ok(()), Some(st)) = (r, st) else {
            return 1;
        };
        let Ok(res) = st.cast::<ID3D11Resource>() else {
            return 1;
        };
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY : ressource valide ; `m` reçoit l'adresse mappée.
        let r = unsafe { ctx.Map(&res, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut m)) };
        println!(
            "Map = 0x{:08x}, pData = {:p}, RowPitch = {}",
            hr(&r),
            m.pData,
            m.RowPitch
        );
        if r.is_err() || m.pData.is_null() {
            return 1;
        }
        let _ = std::io::stdout().flush();
        let p = m.pData as *mut u8;
        // SAFETY : GetTickCount n'a aucune précondition.
        let fin = unsafe { GetTickCount() }.wrapping_add((secs as u32).wrapping_mul(1000));
        let mut n: u64 = 0;
        // Comparaison signée comme `(long)(end - GetTickCount()) > 0` : sûre au tour du compteur.
        while (fin.wrapping_sub(unsafe { GetTickCount() }) as i32) > 0 {
            for i in 0..2000usize {
                // SAFETY : 64 blocs de 64 octets dans une texture de 4 Mio mappée.
                unsafe { acces_simd(p.add((i & 63) * 64)) };
                n += 1;
            }
        }
        // SAFETY : l'octet 0 est dans la texture mappée.
        println!("fin : {} itérations, premier octet {}", n, unsafe { *p });
        0
    }
}
