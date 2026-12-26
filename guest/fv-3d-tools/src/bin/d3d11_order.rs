//! Sonde d'ordre d'affichage Direct3D 11 (étape 29) : chaque image est d'abord rouge, passe par de longues copies
//! de la carte graphique, puis finit en vert. Pendant ce temps, un autre fil relit l'écran sans arrêt. Du rouge à
//! l'écran veut dire que le bureau a lu une image avant la fin de son rendu.
//! Code de retour 0 si aucun rouge n'est vu dans les quatre modes de présentation.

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
    eprintln!("d3d11_order ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{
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
                lpszClassName: w!("fv_d3d11_order"),
                ..Default::default()
            };
            RegisterClassW(&classe);
            i
        };
        let mut faux = 0;
        for (nom, effet, tampons) in [
            ("blt discard", DXGI_SWAP_EFFECT_DISCARD, 1),
            ("blt sequential", DXGI_SWAP_EFFECT_SEQUENTIAL, 1),
            ("flip sequential", DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, 3),
            ("flip discard", DXGI_SWAP_EFFECT_FLIP_DISCARD, 3),
        ] {
            let (images, lectures, rouges) =
                essai(instance, effet, tampons).map_err(|e| format!("{nom} : {e}"))?;
            let ok = rouges == 0 && lectures > 20;
            faux += usize::from(!ok);
            println!(
                "{nom} : {images} images, {lectures} lectures, {rouges} avant la fin du rendu -> {}",
                if ok { "OK" } else { "FAUX" }
            );
        }
        if faux == 0 {
            Ok(())
        } else {
            Err(format!("{faux} modes faux"))
        }
    }

    fn essai(instance: HMODULE, effet: DXGI_SWAP_EFFECT, tampons: u32) -> Res<(u32, u32, u32)> {
        let e = |e: windows::core::Error| e.to_string();
        // « plein » : fenêtre sans bord de la taille de l'écran, que Windows affiche sans composition.
        let (x, y, large, haut) = if std::env::args().any(|a| a == "plein") {
            // SAFETY : lecture de la taille de l'écran.
            unsafe {
                (
                    0,
                    0,
                    GetSystemMetrics(SM_CXSCREEN),
                    GetSystemMetrics(SM_CYSCREEN),
                )
            }
        } else {
            (300, 300, COTE, COTE)
        };
        // SAFETY : descripteurs et sorties valides ; la fenêtre est détruite après la chaîne d'images.
        unsafe {
            let fen = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("fv_d3d11_order"),
                w!("d3d11_order"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                large,
                haut,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(e)?;
            let desc = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: large as u32,
                    Height: haut as u32,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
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
            // Deux grandes textures recopiées l'une dans l'autre : du travail pour la carte graphique seulement.
            let td = D3D11_TEXTURE2D_DESC {
                Width: 4096,
                Height: 4096,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let mut grandes: Vec<ID3D11Resource> = Vec::new();
            for _ in 0..2 {
                let mut t = None;
                dev.CreateTexture2D(&td, None, Some(&mut t)).map_err(e)?;
                grandes.push(t.ok_or("texture absente")?.cast().map_err(e)?);
            }
            let fond: ID3D11Resource = fond.cast().map_err(e)?;
            let fini = Arc::new(AtomicBool::new(false));
            let drapeau = fini.clone();
            let depart = Instant::now();
            let lecteur = std::thread::spawn(move || {
                let (mut lectures, mut rouges) = (0u32, 0u32);
                std::thread::sleep(Duration::from_millis(700));
                while !drapeau.load(Ordering::Relaxed) {
                    let ecran = GetDC(None);
                    let p = GetPixel(ecran, x + large / 2, y + haut / 2).0;
                    ReleaseDC(None, ecran);
                    lectures += 1;
                    rouges += u32::from(p & 0xff > 0x80);
                }
                (lectures, rouges)
            });
            let mut msg = MSG::default();
            let mut images = 0;
            while depart.elapsed() < Duration::from_secs(5) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                ctx.ClearRenderTargetView(&rtv, &[1.0, 0.0, 0.0, 1.0]);
                // Lire l'image oblige la carte graphique à écrire vraiment le rouge en mémoire.
                ctx.CopySubresourceRegion(&grandes[0], 0, 0, 0, 0, &fond, 0, None);
                for i in 0..12 {
                    ctx.CopyResource(&grandes[(i + 1) % 2], &grandes[i % 2]);
                }
                ctx.ClearRenderTargetView(&rtv, &[0.0, 1.0, 0.0, 1.0]);
                sc.Present(0, DXGI_PRESENT(0)).ok().map_err(e)?;
                images += 1;
            }
            fini.store(true, Ordering::Relaxed);
            let (lectures, rouges) = lecteur.join().map_err(|_| "lecture interrompue")?;
            drop((rtv, fond, sc, ctx, dev));
            let _ = DestroyWindow(fen);
            Ok((images, lectures, rouges))
        }
    }
}
