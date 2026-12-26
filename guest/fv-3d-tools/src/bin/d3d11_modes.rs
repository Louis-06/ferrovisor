//! Sonde du plein écran exclusif Direct3D 11 (étape 29) : passe en plein écran, change de résolution comme un jeu,
//! présente des images, puis revient en fenêtre. `d3d11_modes [largeur hauteur]…` ; sans argument, liste les modes
//! puis en essaie quelques-uns. Chaque étape est écrite avant d'être faite : la dernière ligne dit où tout s'est figé.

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
    eprintln!("d3d11_modes ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};
    use windows::core::w;
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_REGISTRY_SETTINGS};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::SHQueryUserNotificationState;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type Res<T> = Result<T, String>;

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
                lpszClassName: w!("fv_d3d11_modes"),
                ..Default::default()
            };
            RegisterClassW(&classe);
            i
        };
        let args: Vec<u32> = std::env::args()
            .skip(1)
            .filter_map(|a| a.parse().ok())
            .collect();
        let mut tailles: Vec<(u32, u32)> = args.chunks_exact(2).map(|c| (c[0], c[1])).collect();
        if tailles.is_empty() {
            tailles = vec![(1280, 720), (1600, 900), (1920, 1080), (1024, 768)];
        }
        let mut faux = 0;
        for (large, haut) in tailles {
            for flip in [false, true] {
                // `flip` ou `discard` : n'essaie que ce mode de présentation.
                if std::env::args().any(|a| a == if flip { "discard" } else { "flip" }) {
                    continue;
                }
                let nom = if flip { "flip" } else { "discard" };
                match essai(instance, large, haut, flip) {
                    Ok(()) => println!("{large}x{haut} {nom} -> OK"),
                    Err(e) => {
                        faux += 1;
                        println!("{large}x{haut} {nom} -> ECHEC : {e}");
                    }
                }
            }
        }
        if faux > 0 {
            return Err(format!("{faux} essais ratés"));
        }
        Ok(())
    }

    fn messages() {
        let mut msg = MSG::default();
        // SAFETY : messages de nos fenêtres, sur leur fil.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }

    fn essai(instance: HMODULE, large: u32, haut: u32, flip: bool) -> Res<()> {
        let e = |e: windows::core::Error| e.to_string();
        let etape = |t: &str| {
            println!("  {large}x{haut} : {t}");
            messages();
        };
        // SAFETY : descripteurs et sorties valides ; la fenêtre est détruite après la chaîne d'images.
        unsafe {
            let fen = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("fv_d3d11_modes"),
                w!("d3d11_modes"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                large as i32,
                haut as i32,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(e)?;
            let desc = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: large,
                    Height: haut,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ..Default::default()
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: if flip { 2 } else { 1 },
                OutputWindow: fen,
                Windowed: true.into(),
                SwapEffect: if flip {
                    DXGI_SWAP_EFFECT_FLIP_DISCARD
                } else {
                    DXGI_SWAP_EFFECT_DISCARD
                },
                Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH.0 as u32,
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
            let sortie = sc.GetContainingOutput().map_err(e)?;
            let mut n = 0;
            sortie
                .GetDisplayModeList(DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_ENUM_MODES(0), &mut n, None)
                .map_err(e)?;
            let mut modes = vec![DXGI_MODE_DESC::default(); n as usize];
            sortie
                .GetDisplayModeList(
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    DXGI_ENUM_MODES(0),
                    &mut n,
                    Some(modes.as_mut_ptr()),
                )
                .map_err(e)?;
            let liste: Vec<String> = modes
                .iter()
                .map(|m| {
                    format!(
                        "{}x{}@{}",
                        m.Width,
                        m.Height,
                        m.RefreshRate.Numerator / m.RefreshRate.Denominator.max(1)
                    )
                })
                .collect();
            etape(&format!("modes {}", liste.join(" ")));
            let voulu = DXGI_MODE_DESC {
                Width: large,
                Height: haut,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ..Default::default()
            };
            etape("changement de taille");
            sc.ResizeTarget(&voulu).map_err(e)?;
            etape("passage en plein écran");
            sc.SetFullscreenState(true, None).map_err(e)?;
            etape("tampons");
            sc.ResizeBuffers(
                0,
                0,
                0,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH,
            )
            .map_err(e)?;
            etape("images");
            let fond: ID3D11Texture2D = sc.GetBuffer(0).map_err(e)?;
            let mut rtv = None;
            dev.CreateRenderTargetView(&fond, None, Some(&mut rtv))
                .map_err(e)?;
            let rtv = rtv.ok_or("vue absente")?;
            let depart = Instant::now();
            let mut images = 0;
            let mut devant = HWND::default();
            while depart.elapsed() < Duration::from_secs(2) {
                messages();
                let f = GetForegroundWindow();
                if f != devant {
                    devant = f;
                    let mut nom = [0u16; 64];
                    let n = GetClassNameW(f, &mut nom).max(0) as usize;
                    let plein = {
                        let mut p = windows::core::BOOL::default();
                        sc.GetFullscreenState(Some(&mut p), None).map_err(e)?;
                        p.as_bool()
                    };
                    println!(
                        "  à {} ms, image {images} : devant {} ({}), exclusif {plein}",
                        depart.elapsed().as_millis(),
                        String::from_utf16_lossy(&nom[..n]),
                        if f == fen { "nous" } else { "autre" },
                    );
                }
                ctx.ClearRenderTargetView(&rtv, &[0.0, 0.5, 1.0, 1.0]);
                if let Err(x) = sc.Present(1, DXGI_PRESENT(0)).ok() {
                    let raison = dev.GetDeviceRemovedReason().err().map(|r| r.code().0);
                    let (l, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                    return Err(format!(
                        "image {images} après {} ms, écran {l}x{h} : {x} ; raison {raison:x?}",
                        depart.elapsed().as_millis()
                    ));
                }
                images += 1;
            }
            let (l, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            // Ce que Windows annonce aux autres programmes, dont l'agent.
            let etat = SHQueryUserNotificationState().map_err(e)?;
            let mut reg = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let _ = EnumDisplaySettingsW(None, ENUM_REGISTRY_SETTINGS, &mut reg);
            println!(
                "  état annoncé {}, taille enregistrée {}x{}",
                etat.0, reg.dmPelsWidth, reg.dmPelsHeight
            );
            etape(&format!(
                "{images} images, écran {l}x{h} ; retour en fenêtre"
            ));
            sc.SetFullscreenState(false, None).map_err(e)?;
            etape("fermeture");
            drop((rtv, fond, sc, ctx, dev));
            let _ = DestroyWindow(fen);
            messages();
            if (l as u32, h as u32) != (large, haut) {
                return Err(format!("l'écran est resté à {l}x{h}"));
            }
            Ok(())
        }
    }
}
