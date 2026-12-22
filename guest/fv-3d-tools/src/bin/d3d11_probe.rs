//! Sonde Direct3D 11 (phase 7a, portée en Rust à l'étape 19j) : crée un périphérique matériel,
//! affiche l'adaptateur et le niveau de fonctionnalités, efface une texture en rouge, la relit
//! (`CopyResource` + `Map`) et vérifie le pixel. Même sortie et mêmes codes de retour que l'ancienne
//! sonde en C. Usage : `d3d11_probe.exe [warp]`.

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d11_probe ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView,
        ID3D11Resource, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ,
        D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;

    /// Code HRESULT affiché par `%08lx` dans l'ancienne sonde.
    fn hr<T>(r: &windows::core::Result<T>) -> u32 {
        r.as_ref().map_or_else(|e| e.code().0 as u32, |_| 0)
    }

    pub fn run() -> i32 {
        let warp = std::env::args().nth(1).as_deref() == Some("warp");
        let type_pilote = if warp {
            D3D_DRIVER_TYPE_WARP
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        let mut fl = D3D_FEATURE_LEVEL(0);
        // SAFETY : pointeurs de sortie valides pour la durée de l'appel.
        let r = unsafe {
            D3D11CreateDevice(
                None,
                type_pilote,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                Some(&mut fl),
                Some(&mut ctx),
            )
        };
        println!(
            "D3D11CreateDevice({}) = 0x{:08x}, niveau 0x{:x}",
            if warp { "WARP" } else { "matériel" },
            hr(&r),
            fl.0
        );
        let (Ok(()), Some(dev), Some(ctx)) = (r, dev, ctx) else {
            return 1;
        };
        if let Ok(dxd) = dev.cast::<IDXGIDevice>() {
            // SAFETY : objets COM valides ; `d` est une structure de sortie.
            unsafe {
                if let Ok(ad) = dxd.GetAdapter() {
                    if let Ok(d) = ad.GetDesc() {
                        let n = d.Description.iter().position(|&c| c == 0).unwrap_or(128);
                        println!(
                            "Adaptateur : {} | vendeur 0x{:x} | périph 0x{:x} | mémoire dédiée {} Mio",
                            String::from_utf16_lossy(&d.Description[..n]),
                            d.VendorId,
                            d.DeviceId,
                            (d.DedicatedVideoMemory as u64) >> 20
                        );
                    }
                }
            }
        }
        let mut td = D3D11_TEXTURE2D_DESC {
            Width: 256,
            Height: 256,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut rt: Option<ID3D11Texture2D> = None;
        // SAFETY : descripteur et pointeur de sortie valides.
        let r = unsafe { dev.CreateTexture2D(&td, None, Some(&mut rt)) };
        println!("CreateTexture2D(rendu) = 0x{:08x}", hr(&r));
        let (Ok(()), Some(rt)) = (r, rt) else {
            return 1;
        };
        td.Usage = D3D11_USAGE_STAGING;
        td.BindFlags = 0;
        td.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut st: Option<ID3D11Texture2D> = None;
        // SAFETY : idem.
        let r = unsafe { dev.CreateTexture2D(&td, None, Some(&mut st)) };
        println!("CreateTexture2D(staging) = 0x{:08x}", hr(&r));
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        // SAFETY : ressource COM valide.
        let r = unsafe { dev.CreateRenderTargetView(&rt, None, Some(&mut rtv)) };
        println!("CreateRenderTargetView = 0x{:08x}", hr(&r));
        let (Some(st), Some(rtv)) = (st, rtv) else {
            // L'ancienne sonde continuait avec des pointeurs nuls et plantait : échec franc.
            return 1;
        };
        let rouge = [1.0f32, 0.0, 0.0, 1.0];
        let (Ok(src), Ok(dst)) = (rt.cast::<ID3D11Resource>(), st.cast::<ID3D11Resource>()) else {
            return 1;
        };
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY : vues et ressources valides ; `m` reçoit le pointeur de lecture.
        let r = unsafe {
            ctx.ClearRenderTargetView(&rtv, &rouge);
            ctx.CopyResource(&dst, &src);
            ctx.Map(&dst, 0, D3D11_MAP_READ, 0, Some(&mut m))
        };
        println!("Map = 0x{:08x}", hr(&r));
        if r.is_err() || m.pData.is_null() {
            return 1;
        }
        // SAFETY : la texture fait 256x256x4 octets, mappée en lecture.
        let p = unsafe { std::slice::from_raw_parts(m.pData as *const u8, 4) };
        let ok = p[0] == 255 && p[1] == 0 && p[2] == 0;
        println!(
            "pixel (0,0) = {} {} {} {} -> {}",
            p[0],
            p[1],
            p[2],
            p[3],
            if ok { "OK" } else { "ERREUR" }
        );
        0
    }
}
