//! Sonde d'affichage Direct3D 11 (étape 29) : présente une couleur unie dans une fenêtre avec chacun des modes de
//! présentation de DXGI, puis relit l'écran. Les programmes d'avant 2015 utilisent les modes « blt » (DISCARD et
//! SEQUENTIAL), les récents les modes « flip ».
//! Code de retour 0 si les quatre modes affichent leur couleur.

#[cfg(windows)]
fn main() {
    std::process::exit(match imp::run() {
        Ok(()) => 0,
        Err(e) => {
            println!("ECHEC : {e}");
            1
        }
    });
}

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d11_window ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type Res<T> = Result<T, String>;
    const COTE: i32 = 400;

    extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY : traitement par défaut des messages de notre fenêtre.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    pub fn run() -> Res<()> {
        // SAFETY : appels Win32 ordinaires, sur un seul fil ; la classe vit aussi longtemps que le programme.
        let instance = unsafe {
            let i = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let classe = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: i.into(),
                lpszClassName: w!("fv_d3d11_window"),
                ..Default::default()
            };
            RegisterClassW(&classe);
            i
        };
        let mut faux = 0;
        let huit = DXGI_FORMAT_R8G8B8A8_UNORM;
        for (nom, effet, tampons, couleur, format) in [
            (
                "blt 10 bits",
                DXGI_SWAP_EFFECT_SEQUENTIAL,
                1,
                [255, 0, 255],
                DXGI_FORMAT_R10G10B10A2_UNORM,
            ),
            (
                "flip 10 bits",
                DXGI_SWAP_EFFECT_FLIP_DISCARD,
                2,
                [0, 255, 255],
                DXGI_FORMAT_R10G10B10A2_UNORM,
            ),
            (
                "blt HDR",
                DXGI_SWAP_EFFECT_DISCARD,
                1,
                [0, 255, 0],
                DXGI_FORMAT_R16G16B16A16_FLOAT,
            ),
            (
                "flip HDR",
                DXGI_SWAP_EFFECT_FLIP_DISCARD,
                2,
                [255, 0, 0],
                DXGI_FORMAT_R16G16B16A16_FLOAT,
            ),
            (
                "blt discard",
                DXGI_SWAP_EFFECT_DISCARD,
                1,
                [255u8, 0, 0],
                huit,
            ),
            (
                "blt sequential",
                DXGI_SWAP_EFFECT_SEQUENTIAL,
                1,
                [0, 255, 0],
                huit,
            ),
            (
                "flip sequential",
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                2,
                [0, 0, 255],
                huit,
            ),
            (
                "flip discard",
                DXGI_SWAP_EFFECT_FLIP_DISCARD,
                2,
                [255, 255, 0],
                huit,
            ),
        ] {
            let lu = essai(instance, effet, tampons, couleur, format)
                .map_err(|e| format!("{nom} : {e}"))?;
            let ok = lu == couleur;
            faux += usize::from(!ok);
            println!(
                "{nom} : attendu {couleur:?}, lu {lu:?} -> {}",
                if ok { "OK" } else { "FAUX" }
            );
        }
        if faux == 0 {
            Ok(())
        } else {
            Err(format!("{faux} modes faux"))
        }
    }

    fn essai(
        instance: HMODULE,
        effet: DXGI_SWAP_EFFECT,
        tampons: u32,
        c: [u8; 3],
        format: DXGI_FORMAT,
    ) -> Res<[u8; 3]> {
        let e = |e: windows::core::Error| e.to_string();
        // SAFETY : descripteurs et sorties valides ; la fenêtre est détruite après la chaîne d'images.
        unsafe {
            let fen = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("fv_d3d11_window"),
                w!("d3d11_window"),
                WS_POPUP | WS_VISIBLE,
                300,
                300,
                COTE,
                COTE,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(e)?;
            let desc = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: COTE as u32,
                    Height: COTE as u32,
                    Format: format,
                    ..Default::default()
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: tampons,
                OutputWindow: fen,
                Windowed: true.into(),
                SwapEffect: effet,
                Flags: 0,
            };
            let (mut dev, mut ctx, mut sc) = (None, None, None);
            D3D11CreateDeviceAndSwapChain(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&desc),
                Some(&mut sc),
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .map_err(e)?;
            let (dev, ctx, sc): (ID3D11Device, ID3D11DeviceContext, IDXGISwapChain) = (
                dev.ok_or("périphérique absent")?,
                ctx.ok_or("contexte absent")?,
                sc.ok_or("chaîne absente")?,
            );
            let fond: ID3D11Texture2D = sc.GetBuffer(0).map_err(e)?;
            let mut rtv = None;
            dev.CreateRenderTargetView(&fond, None, Some(&mut rtv))
                .map_err(e)?;
            let rtv = rtv.ok_or("vue absente")?;
            let f = |x: u8| f32::from(x) / 255.0;
            let mut msg = MSG::default();
            for _ in 0..60 {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                ctx.ClearRenderTargetView(&rtv, &[f(c[0]), f(c[1]), f(c[2]), 1.0]);
                sc.Present(1, DXGI_PRESENT(0)).ok().map_err(e)?;
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            let ecran = GetDC(None);
            let p = GetPixel(ecran, 300 + COTE / 2, 300 + COTE / 2).0;
            ReleaseDC(None, ecran);
            // Le tampon lui-même est-il juste ? (sépare un rendu faux d'une présentation fausse)
            let mut td = D3D11_TEXTURE2D_DESC::default();
            fond.GetDesc(&mut td);
            td.Usage = D3D11_USAGE_STAGING;
            td.BindFlags = 0;
            td.MiscFlags = 0;
            td.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut st = None;
            dev.CreateTexture2D(&td, None, Some(&mut st)).map_err(e)?;
            let st = st.ok_or("texture de relecture absente")?;
            ctx.CopyResource(&st.cast::<ID3D11Resource>().map_err(e)?, &fond);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(e)?;
            println!("  tampon : {:?}", *m.pData.cast::<[u8; 4]>());
            ctx.Unmap(&st, 0);
            drop((rtv, fond, sc, ctx, dev));
            let _ = DestroyWindow(fen);
            Ok([p as u8, (p >> 8) as u8, (p >> 16) as u8])
        }
    }
}
