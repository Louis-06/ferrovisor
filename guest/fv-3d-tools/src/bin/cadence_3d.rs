//! Régularité de l'affichage : retard des minuteries de Windows, puis écart entre deux images synchronisées sur l'écran.
//!
//! `cadence_3d.exe [fichier] [secondes par essai]`. Sépare un réveil tardif de l'invité (minuterie seule) d'une image
//! manquée (`Present(1)`), avec la répartition des écarts.

#[cfg(not(windows))]
fn main() {
    eprintln!("cadence_3d ne fonctionne que sous Windows");
}

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(windows)]
mod imp {
    use fv_3d_tools::stats::cadence;
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dwm::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Performance::*;
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type Res<T> = Result<T, String>;

    /// Position de l'instant présent dans la période de l'écran, en millisecondes après le dernier signal.
    fn phase() -> f64 {
        let mut i = DWM_TIMING_INFO {
            cbSize: size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        let (mut t, mut f) = (0i64, 0i64);
        // SAFETY : structures locales de la bonne taille.
        unsafe {
            if DwmGetCompositionTimingInfo(HWND::default(), &mut i).is_err()
                || QueryPerformanceCounter(&mut t).is_err()
                || QueryPerformanceFrequency(&mut f).is_err()
            {
                return f64::NAN;
            }
        }
        let (vblank, periode) = (i.qpcVBlank as i64, i.qpcRefreshPeriod.max(1) as i64);
        (t - vblank).rem_euclid(periode) as f64 * 1e3 / f as f64
    }

    fn e<T>(nom: &str, r: windows::core::Result<T>) -> Res<T> {
        r.map_err(|x| format!("{nom} : {x}"))
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(h, m, w, l)
    }

    fn ligne(s: &mut String, nom: &str, d: &[f64]) {
        let Some(c) = cadence(d) else { return };
        let _ = writeln!(
            s,
            "{nom} : {} valeurs, médiane {:.2}, p95 {:.2}, p99 {:.2}, pire {:.2} ms, 1 % bas {:.0}/s",
            c.images, c.mediane, c.p95, c.p99, c.pire, c.bas_1
        );
        // Répartition par tranches de 1 ms ; la dernière regroupe le reste.
        let mut t = [0usize; 26];
        for x in d {
            t[(*x as usize).min(25)] += 1;
        }
        let r: Vec<String> = t
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(i, n)| format!("{i}:{n}"))
            .collect();
        let _ = writeln!(s, "   {}", r.join(" "));
    }

    /// Retard d'une minuterie haute résolution demandée pour `periode_ms`.
    fn minuterie(duree: Duration, periode_ms: f64) -> Res<Vec<f64>> {
        // SAFETY : poignée créée, attendue et fermée ici.
        unsafe {
            let h = e(
                "minuterie",
                CreateWaitableTimerExW(
                    None,
                    None,
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                ),
            )?;
            let (debut, mut d) = (Instant::now(), Vec::new());
            while debut.elapsed() < duree {
                let t = Instant::now();
                e(
                    "SetWaitableTimer",
                    SetWaitableTimer(h, &-((periode_ms * 1e4) as i64), 0, None, None, false),
                )?;
                WaitForSingleObject(h, INFINITE);
                d.push((t.elapsed().as_secs_f64() * 1e3 - periode_ms).max(0.0));
            }
            let _ = CloseHandle(h);
            Ok(d)
        }
    }

    /// Écarts entre images, et durée de chaque `Present`. `attente` : images en file au plus, par l'objet d'attente de
    /// DXGI (0 : sans lui).
    fn images(duree: Duration, attente: u32, plein: bool, retard_ms: f64) -> Res<[Vec<f64>; 4]> {
        // SAFETY : fenêtre et objets Direct3D créés et rendus ici, sur ce fil.
        unsafe {
            let inst = e("module", GetModuleHandleW(None))?;
            let classe = w!("fv_cadence_3d");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: inst.into(),
                lpszClassName: classe,
                ..Default::default()
            });
            let (x, y, l, h) = if plein {
                (
                    0,
                    0,
                    GetSystemMetrics(SM_CXSCREEN),
                    GetSystemMetrics(SM_CYSCREEN),
                )
            } else {
                (200, 200, 800, 600)
            };
            let f = e(
                "fenêtre",
                CreateWindowExW(
                    WS_EX_TOPMOST,
                    classe,
                    w!("Cadence 3D"),
                    WS_POPUP | WS_VISIBLE,
                    x,
                    y,
                    l,
                    h,
                    None,
                    None,
                    Some(inst.into()),
                    None,
                ),
            )?;
            let (mut d, mut c) = (None, None);
            e(
                "D3D11CreateDevice",
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d),
                    None,
                    Some(&mut c),
                ),
            )?;
            let (d, c) = (d.ok_or("carte")?, c.ok_or("contexte")?);
            let usine: IDXGIFactory2 = e("usine", CreateDXGIFactory1())?;
            let sc = e(
                "chaîne",
                usine.CreateSwapChainForHwnd(
                    &d,
                    f,
                    &DXGI_SWAP_CHAIN_DESC1 {
                        Width: l as u32,
                        Height: h as u32,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 3,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        Flags: if attente > 0 {
                            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32
                        } else {
                            0
                        },
                        ..Default::default()
                    },
                    None,
                    None,
                ),
            )?;
            let signal = if attente > 0 {
                let sc2: IDXGISwapChain2 = e("IDXGISwapChain2", sc.cast())?;
                e("latence", sc2.SetMaximumFrameLatency(attente))?;
                Some(sc2.GetFrameLatencyWaitableObject())
            } else {
                None
            };
            let (debut, mut avant) = (Instant::now(), Instant::now());
            let (mut ecarts, mut presents, mut i) = (Vec::new(), Vec::new(), 0u32);
            // Phase du signal d'attente : images à l'heure, puis images manquées.
            let mut phases = [Vec::new(), Vec::new()];
            let mut ph_avant = 0.0;
            while debut.elapsed() < duree {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                if let Some(h) = signal {
                    WaitForSingleObject(h, 1000);
                }
                let ph = phase();
                let t = Instant::now();
                while t.elapsed().as_secs_f64() * 1e3 < retard_ms {
                    std::hint::spin_loop();
                }
                let fond: ID3D11Texture2D = e("GetBuffer", sc.GetBuffer(0))?;
                let mut v = None;
                e("RTV", d.CreateRenderTargetView(&fond, None, Some(&mut v)))?;
                let v = v.ok_or("vue")?;
                c.ClearRenderTargetView(&v, &[(i % 60) as f32 / 60.0, 0.3, 0.2, 1.0]);
                let t = Instant::now();
                e("Present", sc.Present(1, DXGI_PRESENT(0)).ok())?;
                if i > 20 {
                    presents.push(t.elapsed().as_secs_f64() * 1e3);
                    ecarts.push(avant.elapsed().as_secs_f64() * 1e3);
                }
                if i > 20 {
                    // L'écart dit si l'image précédente a manqué son tour : la phase à retenir est la sienne.
                    let manquee = usize::from(avant.elapsed().as_secs_f64() * 1e3 > 13.0);
                    phases[manquee].push(ph_avant);
                }
                ph_avant = ph;
                avant = Instant::now();
                i += 1;
            }
            if let Some(h) = signal {
                let _ = CloseHandle(h);
            }
            let _ = DestroyWindow(f);
            let [a, b] = phases;
            Ok([ecarts, presents, a, b])
        }
    }

    pub fn run() -> i32 {
        let mut a = std::env::args().skip(1);
        let fichier = a.next();
        let duree = Duration::from_secs(a.next().and_then(|s| s.parse().ok()).unwrap_or(10));
        let mut s = String::new();
        let r = (|| -> Res<()> {
            ligne(
                &mut s,
                "retard de minuterie",
                &minuterie(duree, 1000.0 / 120.0)?,
            );
            for (nom, attente, plein, retard) in [
                ("fenêtre", 0, false, 0.0),
                ("fenêtre, attente 1", 1, false, 0.0),
                ("fenêtre, attente 1, +1 ms", 1, false, 1.0),
                ("fenêtre, attente 1, +3 ms", 1, false, 3.0),
                ("fenêtre, attente 2", 2, false, 0.0),
                ("plein écran, attente 1", 1, true, 0.0),
            ] {
                let [x, p, a, b] = images(duree, attente, plein, retard)?;
                ligne(&mut s, &format!("{nom}, écart"), &x);
                ligne(&mut s, &format!("{nom}, appel"), &p);
                ligne(&mut s, &format!("{nom}, phase à l'heure"), &a);
                ligne(&mut s, &format!("{nom}, phase manquée"), &b);
            }
            Ok(())
        })();
        if let Err(x) = &r {
            let _ = writeln!(s, "ECHEC {x}");
        }
        s.push_str("fin\n");
        print!("{s}");
        if let Some(f) = fichier {
            let _ = std::fs::write(f, &s);
        }
        i32::from(r.is_err())
    }
}
