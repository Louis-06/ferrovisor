//! Banc de mesure 3D (étape 31) : des charges simples, chacune centrée sur un seul coût du chemin 3D, en Direct3D 11
//! puis 12. Un jeu mêle tout ; ces mesures disent quel maillon le freine.
//! Usage, dans la session de l'utilisateur : `bench_3d [fichier de sortie] [secondes par mesure]`.
//! Chaque résultat tient sur une ligne : `mesure <nom> <valeur> <unité> <+|->` (+ : plus grand est mieux).

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("bench_3d ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::io::Write;
    use std::mem::ManuallyDrop;
    use std::time::{Duration, Instant};

    use fv_3d_tools::stats::cadence;
    use windows::core::{s, w, Interface, BOOL, PCSTR};
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type Res<T> = Result<T, String>;
    const L: u32 = 1600;
    const H: u32 = 900;
    const TIRAGES: usize = 2000;
    const SHADERS: usize = 40;

    /// Triangles tournés vers l'avant (sens horaire) : Direct3D 11 élimine d'office les autres.
    const HLSL: &str = "
cbuffer c : register(b0) { float4 v; };
struct P { float4 p : SV_Position; float2 t : T; };
P petit(uint id : SV_VertexID) {
    P o; o.t = float2(id & 1, id >> 1);
    o.p = float4(v.xy + (o.t - 0.5) * float2(0.02, -0.02), 0, 1); return o;
}
P plein(uint id : SV_VertexID) {
    P o; o.t = float2(id & 1, id >> 1) * 2; o.p = float4(o.t.x * 2 - 1, 1 - o.t.y * 2, 0, 1); return o;
}
float4 uni(P i) : SV_Target { return v.zwzw; }
float4 calcul(P i) : SV_Target {
    float2 z = i.t * 2 - 1; float a = 0;
    [loop] for (int n = 0; n < 24; n++) { z = float2(z.x*z.x - z.y*z.y, 2*z.x*z.y) + v.xy; a += sin(dot(z, z)); }
    return float4(a.xxx * 0.01, 0.1);
}
Texture2D<float4> image : register(t0); SamplerState ech : register(s0);
float4 lit(P i) : SV_Target { return image.Sample(ech, i.t); }
";

    fn etape<T>(nom: &str, r: windows::core::Result<T>) -> Res<T> {
        r.map_err(|e| format!("{nom} = 0x{:08x}", e.code().0 as u32))
    }

    fn octets(b: &ID3DBlob) -> &[u8] {
        // SAFETY : le tampon appartient au blob, vivant pendant l'emprunt.
        unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize()) }
    }

    fn compile(source: &str, entree: PCSTR, cible: PCSTR) -> Res<ID3DBlob> {
        let mut code = None;
        // SAFETY : source et sortie valides pour l'appel.
        let r = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                None,
                None,
                None,
                entree,
                cible,
                0,
                0,
                &mut code,
                None,
            )
        };
        etape("D3DCompile", r)?;
        code.ok_or_else(|| "shader vide".into())
    }

    /// Un pixel shader jamais vu : ses constantes changent à chaque séance, aucun cache ne peut donc l'avoir gardé.
    /// `connu` : toujours le même, pour mesurer le cache à partir de la deuxième séance.
    fn inedit(n: usize, connu: bool) -> Res<ID3DBlob> {
        let graine = if connu {
            7.0
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() % 1_000_003) as f64
        };
        let source = format!(
            "struct P {{ float4 p : SV_Position; float2 t : T; }};
float4 ps(P i) : SV_Target {{
    float3 c = i.t.xyx;
    [loop] for (int k = 0; k < {}; k++) {{ c = sin(c * {:.6} + {:.6}); c = lerp(c, c.yzx, frac(c.z * {}.5)); }}
    if (c.x > 0.5) c = pow(abs(c), 2.2); return float4(c, 1);
}}",
            3 + n % 7,
            1.0 + graine / 1e6,
            n as f64 * 0.37 + graine / 1e5,
            n + 1
        );
        compile(&source, s!("ps"), s!("ps_5_0"))
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY : transmission telle quelle du message reçu.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn messages() {
        let mut m = MSG::default();
        // SAFETY : fenêtres de ce fil seulement.
        unsafe {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
    }

    struct Sortie(Option<std::fs::File>, bool);

    impl Sortie {
        fn ligne(&mut self, t: &str) {
            println!("{t}");
            if let Some(f) = &mut self.0 {
                let _ = writeln!(f, "{t}");
                let _ = f.flush();
            }
        }
        fn mesure(&mut self, nom: &str, v: f64, unite: &str, mieux: char) {
            self.ligne(&format!("mesure {nom} {v:.3} {unite} {mieux}"));
        }
        fn groupe(&mut self, nom: &str, r: Res<()>) {
            if let Err(e) = r {
                self.1 = true;
                self.ligne(&format!("ECHEC {nom} : {e}"));
            }
        }
    }

    fn ms(t: Instant) -> f64 {
        t.elapsed().as_secs_f64() * 1000.0
    }

    struct Onze {
        d: ID3D11Device,
        c: ID3D11DeviceContext,
        cible: ID3D11Texture2D,
        vue: ID3D11RenderTargetView,
        petit: ID3D11VertexShader,
        plein: ID3D11VertexShader,
        uni: ID3D11PixelShader,
        calcul: ID3D11PixelShader,
        lit: ID3D11PixelShader,
        constantes: ID3D11Buffer,
        fin: ID3D11Query,
        additif: ID3D11BlendState,
    }

    // SAFETY (toutes les méthodes) : objets Direct3D 11 vivants, employés sur un seul fil, descripteurs locaux valides.
    impl Onze {
        fn new() -> Res<Self> {
            unsafe {
                let (mut d, mut c) = (None, None);
                etape(
                    "D3D11CreateDevice",
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_FLAG(0),
                        Some(&[D3D_FEATURE_LEVEL_11_0]),
                        D3D11_SDK_VERSION,
                        Some(&mut d),
                        None,
                        Some(&mut c),
                    ),
                )?;
                let (d, c) = (d.ok_or("périphérique absent")?, c.ok_or("contexte absent")?);
                let cible = texture(
                    &d,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    L,
                    H,
                )?;
                let mut vue = None;
                etape(
                    "RTV",
                    d.CreateRenderTargetView(&cible, None, Some(&mut vue)),
                )?;
                let vs = |e| -> Res<ID3D11VertexShader> {
                    let mut o = None;
                    let b = compile(HLSL, e, s!("vs_5_0"))?;
                    etape("VS", d.CreateVertexShader(octets(&b), None, Some(&mut o)))?;
                    o.ok_or_else(|| "VS absent".into())
                };
                let ps = |e| -> Res<ID3D11PixelShader> {
                    let mut o = None;
                    let b = compile(HLSL, e, s!("ps_5_0"))?;
                    etape("PS", d.CreatePixelShader(octets(&b), None, Some(&mut o)))?;
                    o.ok_or_else(|| "PS absent".into())
                };
                let mut constantes = None;
                etape(
                    "CreateBuffer",
                    d.CreateBuffer(
                        &D3D11_BUFFER_DESC {
                            ByteWidth: 16,
                            Usage: D3D11_USAGE_DYNAMIC,
                            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                            ..Default::default()
                        },
                        None,
                        Some(&mut constantes),
                    ),
                )?;
                let mut melange = D3D11_BLEND_DESC::default();
                melange.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: D3D11_BLEND_ONE,
                    DestBlend: D3D11_BLEND_ONE,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ONE,
                    DestBlendAlpha: D3D11_BLEND_ONE,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
                let mut additif = None;
                etape(
                    "CreateBlendState",
                    d.CreateBlendState(&melange, Some(&mut additif)),
                )?;
                let mut fin = None;
                etape(
                    "CreateQuery",
                    d.CreateQuery(
                        &D3D11_QUERY_DESC {
                            Query: D3D11_QUERY_EVENT,
                            MiscFlags: 0,
                        },
                        Some(&mut fin),
                    ),
                )?;
                Ok(Self {
                    petit: vs(s!("petit"))?,
                    plein: vs(s!("plein"))?,
                    uni: ps(s!("uni"))?,
                    calcul: ps(s!("calcul"))?,
                    lit: ps(s!("lit"))?,
                    cible,
                    vue: vue.ok_or("vue absente")?,
                    constantes: constantes.ok_or("tampon absent")?,
                    fin: fin.ok_or("requête absente")?,
                    additif: additif.ok_or("mélange absent")?,
                    d,
                    c,
                })
            }
        }

        fn constantes(&self, v: [f32; 4]) -> Res<()> {
            unsafe {
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                etape(
                    "Map",
                    self.c.Map(
                        &self.constantes,
                        0,
                        D3D11_MAP_WRITE_DISCARD,
                        0,
                        Some(&mut m),
                    ),
                )?;
                m.pData.cast::<[f32; 4]>().write_unaligned(v);
                self.c.Unmap(&self.constantes, 0);
            }
            Ok(())
        }

        fn etat(&self, vs: &ID3D11VertexShader, ps: &ID3D11PixelShader) {
            unsafe {
                self.c
                    .OMSetRenderTargets(Some(&[Some(self.vue.clone())]), None);
                self.c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    Width: L as f32,
                    Height: H as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]));
                self.c
                    .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                self.c.VSSetShader(vs, None);
                self.c.PSSetShader(ps, None);
                let b = [Some(self.constantes.clone())];
                self.c.VSSetConstantBuffers(0, Some(&b));
                self.c.PSSetConstantBuffers(0, Some(&b));
            }
        }

        /// Envoie tout et attend que la carte graphique ait fini.
        fn finir(&self) -> Res<()> {
            unsafe {
                self.c.End(&self.fin);
                self.c.Flush();
                let t = Instant::now();
                let mut fait = BOOL(0);
                loop {
                    let r = self.c.GetData(
                        &self.fin,
                        Some((&raw mut fait).cast()),
                        size_of::<BOOL>() as u32,
                        0,
                    );
                    etape("GetData", r)?;
                    if fait.as_bool() {
                        return Ok(());
                    }
                    if t.elapsed() > Duration::from_secs(10) {
                        return Err("travail jamais fini en 10 s".into());
                    }
                    std::thread::yield_now();
                }
            }
        }

        fn mesures(&self, s: &mut Sortie, duree: Duration) -> Res<()> {
            // Beaucoup de petits objets : coût d'un tirage et de ses constantes.
            self.etat(&self.petit, &self.uni);
            let (n, t) = repete(duree, |i| {
                for k in 0..TIRAGES {
                    let (x, y) = ((k % 50) as f32 / 25.0 - 1.0, (k / 50) as f32 / 20.0 - 1.0);
                    self.constantes([x, y, (i % 7) as f32 / 7.0, 1.0])?;
                    unsafe { self.c.Draw(4, 0) };
                }
                self.finir()
            })?;
            s.mesure(
                "d3d11_tirages",
                (n * TIRAGES) as f64 / t / 1000.0,
                "milliers/s",
                '+',
            );

            // Calcul par pixel : vitesse brute de la carte graphique. Le mélange additif oblige à calculer chaque couche ;
            // sans lui, les GPU d'Apple ne calculent que la dernière.
            self.etat(&self.plein, &self.calcul);
            unsafe { self.c.OMSetBlendState(&self.additif, None, u32::MAX) };
            let (n, t) = repete(duree, |i| {
                self.constantes([0.3 + i as f32 * 1e-4, 0.2, 0.0, 0.0])?;
                for _ in 0..20 {
                    unsafe { self.c.Draw(3, 0) };
                }
                self.finir()
            })?;
            let pixels = (n as f64) * 20.0 * f64::from(L * H);
            unsafe { self.c.OMSetBlendState(None, None, u32::MAX) };
            s.mesure("d3d11_pixels", pixels / t / 1e9, "Gpixels/s", '+');

            // Textures envoyées par le processeur, puis lues par un tirage.
            let tex = texture(
                &self.d,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_SHADER_RESOURCE.0 as u32,
                1024,
                1024,
            )?;
            let mut srv = None;
            unsafe {
                etape(
                    "SRV",
                    self.d.CreateShaderResourceView(&tex, None, Some(&mut srv)),
                )?;
                self.c.PSSetShaderResources(0, Some(&[srv]));
            }
            self.etat(&self.plein, &self.lit);
            let mut donnees = vec![0x7fu8; 1024 * 1024 * 4];
            let (n, t) = repete(duree, |i| {
                donnees[i % 4096] = i as u8;
                for _ in 0..8 {
                    unsafe {
                        self.c
                            .UpdateSubresource(&tex, 0, None, donnees.as_ptr().cast(), 4096, 0);
                        self.c.Draw(3, 0);
                    }
                }
                self.finir()
            })?;
            unsafe { self.c.PSSetShaderResources(0, Some(&[None])) };
            s.mesure("d3d11_textures", (n * 8 * 4) as f64 / t, "Mio/s", '+');

            // Aller-retour minimal : un tirage, puis l'attente de sa fin.
            self.etat(&self.petit, &self.uni);
            self.constantes([0.0; 4])?;
            let mut d = Vec::new();
            repete(duree, |_| {
                let t = Instant::now();
                unsafe { self.c.Draw(4, 0) };
                self.finir()?;
                d.push(ms(t));
                Ok(())
            })?;
            let c = cadence(&d).ok_or("aucun aller-retour")?;
            s.mesure("d3d11_aller_retour_mediane", c.mediane, "ms", '-');
            s.mesure("d3d11_aller_retour_p99", c.p99, "ms", '-');

            // Relecture d'une image entière par le processeur.
            let relu = texture(&self.d, D3D11_USAGE_STAGING, 0, L, H)?;
            let mut d = Vec::new();
            repete(duree, |_| {
                let t = Instant::now();
                unsafe {
                    self.c.Draw(4, 0);
                    self.c.CopyResource(&relu, &self.cible);
                    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                    etape(
                        "Map(relecture)",
                        self.c.Map(&relu, 0, D3D11_MAP_READ, 0, Some(&mut m)),
                    )?;
                    std::hint::black_box(m.pData.cast::<u32>().read_volatile());
                    self.c.Unmap(&relu, 0);
                }
                d.push(ms(t));
                Ok(())
            })?;
            let c = cadence(&d).ok_or("aucune relecture")?;
            s.mesure("d3d11_relecture_mediane", c.mediane, "ms", '-');

            // Premier usage d'un shader : la saccade à l'apparition d'un effet.
            for (nom, connu) in [("shader", false), ("shader_connu", true)] {
                let mut d = Vec::new();
                for n in 0..SHADERS {
                    let b = inedit(n, connu)?;
                    let t = Instant::now();
                    unsafe {
                        let mut ps = None;
                        etape(
                            "PS",
                            self.d.CreatePixelShader(octets(&b), None, Some(&mut ps)),
                        )?;
                        self.etat(&self.plein, &ps.ok_or("PS absent")?);
                        self.c.Draw(3, 0);
                    }
                    self.finir()?;
                    d.push(ms(t));
                }
                let c = cadence(&d).ok_or("aucun shader")?;
                s.mesure(&format!("d3d11_{nom}_mediane"), c.mediane, "ms", '-');
                s.mesure(&format!("d3d11_{nom}_pire"), c.pire, "ms", '-');
            }
            Ok(())
        }

        /// Fenêtre animée : cadence libre, puis synchronisée sur l'écran.
        fn fenetre(&self, s: &mut Sortie, duree: Duration) -> Res<()> {
            unsafe {
                let module = etape("GetModuleHandle", GetModuleHandleW(None))?;
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: module.into(),
                    lpszClassName: w!("fv_bench_3d"),
                    ..Default::default()
                });
                let f = etape(
                    "CreateWindowEx",
                    CreateWindowExW(
                        WS_EX_TOPMOST,
                        w!("fv_bench_3d"),
                        w!("Banc 3D"),
                        WS_POPUP | WS_VISIBLE,
                        60,
                        60,
                        L as i32,
                        H as i32,
                        None,
                        None,
                        Some(module.into()),
                        None,
                    ),
                )?;
                let dx: IDXGIDevice = etape("IDXGIDevice", self.d.cast())?;
                let ad = etape("GetAdapter", dx.GetAdapter())?;
                let fab: IDXGIFactory2 = etape("GetParent", ad.GetParent())?;
                let sc = etape(
                    "CreateSwapChainForHwnd",
                    fab.CreateSwapChainForHwnd(
                        &self.d,
                        f,
                        &DXGI_SWAP_CHAIN_DESC1 {
                            Width: L,
                            Height: H,
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                            BufferCount: 3,
                            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                            ..Default::default()
                        },
                        None,
                        None,
                    ),
                )?;
                let r = (|| {
                    for (nom, synchro) in [("libre", 0), ("synchro", 1)] {
                        let (mut d, mut avant) = (Vec::new(), Instant::now());
                        repete(duree, |i| {
                            messages();
                            let fond: ID3D11Texture2D = etape("GetBuffer", sc.GetBuffer(0))?;
                            let mut v = None;
                            etape(
                                "RTV",
                                self.d.CreateRenderTargetView(&fond, None, Some(&mut v)),
                            )?;
                            self.etat(&self.plein, &self.calcul);
                            self.constantes([0.3 + (i % 100) as f32 * 1e-3, 0.2, 0.0, 0.0])?;
                            self.c.OMSetRenderTargets(Some(&[v]), None);
                            self.c.Draw(3, 0);
                            etape("Present", sc.Present(synchro, DXGI_PRESENT(0)).ok())?;
                            // Les premières images remplissent la file : hors mesure.
                            if i > 10 {
                                d.push(ms(avant));
                            }
                            avant = Instant::now();
                            Ok(())
                        })?;
                        let c = cadence(&d).ok_or("aucune image")?;
                        s.mesure(
                            &format!("fenetre_{nom}_ips"),
                            c.moyenne_ips,
                            "images/s",
                            '+',
                        );
                        s.mesure(&format!("fenetre_{nom}_bas1"), c.bas_1, "images/s", '+');
                        s.mesure(&format!("fenetre_{nom}_p99"), c.p99, "ms", '-');
                    }
                    Ok(())
                })();
                self.c.ClearState();
                drop(sc);
                let _ = DestroyWindow(f);
                r
            }
        }
    }

    fn texture(
        d: &ID3D11Device,
        usage: D3D11_USAGE,
        liens: u32,
        l: u32,
        h: u32,
    ) -> Res<ID3D11Texture2D> {
        let lecture = usage == D3D11_USAGE_STAGING;
        let mut t = None;
        // SAFETY : descripteur et sortie locaux valides.
        unsafe {
            etape(
                "CreateTexture2D",
                d.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: l,
                        Height: h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: usage,
                        BindFlags: liens,
                        CPUAccessFlags: if lecture {
                            D3D11_CPU_ACCESS_READ.0 as u32
                        } else {
                            0
                        },
                        MiscFlags: 0,
                    },
                    None,
                    Some(&mut t),
                ),
            )?;
        }
        t.ok_or_else(|| "texture absente".into())
    }

    /// Répète `f` pendant `duree`, après deux passages de chauffe ; rend le nombre de passages et le temps en secondes.
    fn repete(duree: Duration, mut f: impl FnMut(usize) -> Res<()>) -> Res<(usize, f64)> {
        f(0)?;
        f(1)?;
        let (t, mut n) = (Instant::now(), 0);
        while t.elapsed() < duree {
            f(n + 2)?;
            n += 1;
        }
        Ok((n, t.elapsed().as_secs_f64()))
    }

    struct Douze {
        d: ID3D12Device,
        q: ID3D12CommandQueue,
        rs: ID3D12RootSignature,
        cloture: ID3D12Fence,
        valeur: std::cell::Cell<u64>,
        _tas: ID3D12DescriptorHeap,
        vue: D3D12_CPU_DESCRIPTOR_HANDLE,
        _cible: ID3D12Resource,
        alloc: ID3D12CommandAllocator,
        liste: ID3D12GraphicsCommandList,
    }

    // SAFETY (toutes les méthodes) : objets Direct3D 12 vivants, un seul fil, une liste réemployée après sa clôture.
    impl Douze {
        fn new() -> Res<Self> {
            unsafe {
                let mut d: Option<ID3D12Device> = None;
                etape(
                    "D3D12CreateDevice",
                    D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut d),
                )?;
                let d = d.ok_or("périphérique absent")?;
                let q = etape(
                    "CreateCommandQueue",
                    d.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()),
                )?;
                // Quatre constantes données dans la liste, sans tampon.
                let param = [D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: 4,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                }];
                let mut blob = None;
                etape(
                    "D3D12SerializeRootSignature",
                    D3D12SerializeRootSignature(
                        &D3D12_ROOT_SIGNATURE_DESC {
                            NumParameters: 1,
                            pParameters: param.as_ptr(),
                            ..Default::default()
                        },
                        D3D_ROOT_SIGNATURE_VERSION_1,
                        &mut blob,
                        None,
                    ),
                )?;
                let rs = etape(
                    "CreateRootSignature",
                    d.CreateRootSignature(0, octets(&blob.ok_or("signature vide")?)),
                )?;
                let tas: ID3D12DescriptorHeap = etape(
                    "CreateDescriptorHeap",
                    d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                        NumDescriptors: 1,
                        ..Default::default()
                    }),
                )?;
                let vue = tas.GetCPUDescriptorHandleForHeapStart();
                let mut cible: Option<ID3D12Resource> = None;
                etape(
                    "CreateCommittedResource",
                    d.CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(L),
                            Height: H,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut cible,
                    ),
                )?;
                let cible = cible.ok_or("cible absente")?;
                d.CreateRenderTargetView(&cible, None, vue);
                let alloc: ID3D12CommandAllocator = etape(
                    "CreateCommandAllocator",
                    d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT),
                )?;
                let liste: ID3D12GraphicsCommandList = etape(
                    "CreateCommandList",
                    d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None),
                )?;
                etape("Close", liste.Close())?;
                let cloture = etape("CreateFence", d.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
                Ok(Self {
                    q,
                    rs,
                    cloture,
                    valeur: std::cell::Cell::new(0),
                    _tas: tas,
                    vue,
                    _cible: cible,
                    alloc,
                    liste,
                    d,
                })
            }
        }

        fn pso(&self, vs: &ID3DBlob, ps: &ID3DBlob, additif: bool) -> Res<ID3D12PipelineState> {
            unsafe {
                let code = |b: &ID3DBlob| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: b.GetBufferPointer(),
                    BytecodeLength: b.GetBufferSize(),
                };
                let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(self.rs.clone())),
                    VS: code(vs),
                    PS: code(ps),
                    SampleMask: u32::MAX,
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    NumRenderTargets: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                };
                desc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
                desc.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
                desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
                    D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
                if additif {
                    let r = &mut desc.BlendState.RenderTarget[0];
                    r.BlendEnable = true.into();
                    (r.SrcBlend, r.DestBlend) = (D3D12_BLEND_ONE, D3D12_BLEND_ONE);
                    (r.SrcBlendAlpha, r.DestBlendAlpha) = (D3D12_BLEND_ONE, D3D12_BLEND_ONE);
                    (r.BlendOp, r.BlendOpAlpha) = (D3D12_BLEND_OP_ADD, D3D12_BLEND_OP_ADD);
                }
                desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
                let r = etape(
                    "CreateGraphicsPipelineState",
                    self.d.CreateGraphicsPipelineState(&desc),
                );
                ManuallyDrop::drop(&mut desc.pRootSignature);
                r
            }
        }

        /// Enregistre une liste avec `f`, l'exécute et attend la clôture.
        fn passe(
            &self,
            pso: &ID3D12PipelineState,
            f: impl FnOnce(&ID3D12GraphicsCommandList),
        ) -> Res<()> {
            unsafe {
                etape("Reset(allocateur)", self.alloc.Reset())?;
                etape("Reset(liste)", self.liste.Reset(&self.alloc, pso))?;
                let l = &self.liste;
                l.OMSetRenderTargets(1, Some(&self.vue), false, None);
                l.SetGraphicsRootSignature(&self.rs);
                l.RSSetViewports(&[D3D12_VIEWPORT {
                    Width: L as f32,
                    Height: H as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]);
                l.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: L as i32,
                    bottom: H as i32,
                }]);
                l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                f(l);
                etape("Close", l.Close())?;
                self.q
                    .ExecuteCommandLists(&[Some(etape("liste", l.cast())?)]);
                let v = self.valeur.get() + 1;
                self.valeur.set(v);
                etape("Signal", self.q.Signal(&self.cloture, v))?;
                let t = Instant::now();
                while self.cloture.GetCompletedValue() < v {
                    if t.elapsed() > Duration::from_secs(10) {
                        return Err("clôture jamais signalée en 10 s".into());
                    }
                    std::thread::yield_now();
                }
                etape("GetDeviceRemovedReason", self.d.GetDeviceRemovedReason())
            }
        }

        /// Refuse de mesurer un pipeline qui ne dessine rien : un shader refusé par l'hôte ne rend pas d'erreur, ses
        /// dessins sont abandonnés et la mesure serait bien trop belle.
        fn dessine(&self, nom: &str, pso: &ID3D12PipelineState) -> Res<()> {
            unsafe {
                let (mut tas, mut lu): (Option<ID3D12QueryHeap>, Option<ID3D12Resource>) =
                    (None, None);
                etape(
                    "CreateQueryHeap",
                    self.d.CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC {
                            Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION,
                            Count: 1,
                            NodeMask: 0,
                        },
                        &mut tas,
                    ),
                )?;
                etape(
                    "CreateCommittedResource",
                    self.d.CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_READBACK,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: 256,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut lu,
                    ),
                )?;
                let (tas, lu) = (tas.ok_or("tas absent")?, lu.ok_or("tampon absent")?);
                self.passe(pso, |l| {
                    l.SetGraphicsRoot32BitConstants(0, 4, [0f32; 4].as_ptr().cast::<c_void>(), 0);
                    l.BeginQuery(&tas, D3D12_QUERY_TYPE_OCCLUSION, 0);
                    l.DrawInstanced(4, 1, 0, 0);
                    l.EndQuery(&tas, D3D12_QUERY_TYPE_OCCLUSION, 0);
                    l.ResolveQueryData(&tas, D3D12_QUERY_TYPE_OCCLUSION, 0, 1, &lu, 0);
                })?;
                let mut p = std::ptr::null_mut();
                etape("Map", lu.Map(0, None, Some(&mut p)))?;
                let pixels = p.cast::<u64>().read_unaligned();
                lu.Unmap(0, None);
                if pixels == 0 {
                    return Err(format!("le dessin « {nom} » ne produit aucun pixel"));
                }
                Ok(())
            }
        }

        fn mesures(&self, s: &mut Sortie, duree: Duration) -> Res<()> {
            let vs = |e| compile(HLSL, e, s!("vs_5_0"));
            let ps = |e| compile(HLSL, e, s!("ps_5_0"));
            let (petit, plein) = (vs(s!("petit"))?, vs(s!("plein"))?);
            let simple = self.pso(&petit, &ps(s!("uni"))?, false)?;
            let lourd = self.pso(&plein, &ps(s!("calcul"))?, true)?;
            self.dessine("simple", &simple)?;
            self.dessine("lourd", &lourd)?;
            let donne = |l: &ID3D12GraphicsCommandList, v: [f32; 4]| unsafe {
                l.SetGraphicsRoot32BitConstants(0, 4, v.as_ptr().cast::<c_void>(), 0);
            };
            let (n, t) = repete(duree, |i| {
                self.passe(&simple, |l| {
                    for k in 0..TIRAGES {
                        let (x, y) = ((k % 50) as f32 / 25.0 - 1.0, (k / 50) as f32 / 20.0 - 1.0);
                        donne(l, [x, y, (i % 7) as f32 / 7.0, 1.0]);
                        unsafe { l.DrawInstanced(4, 1, 0, 0) };
                    }
                })
            })?;
            s.mesure(
                "d3d12_tirages",
                (n * TIRAGES) as f64 / t / 1000.0,
                "milliers/s",
                '+',
            );
            let (n, t) = repete(duree, |i| {
                self.passe(&lourd, |l| {
                    donne(l, [0.3 + i as f32 * 1e-4, 0.2, 0.0, 0.0]);
                    for _ in 0..20 {
                        unsafe { l.DrawInstanced(3, 1, 0, 0) };
                    }
                })
            })?;
            let pixels = (n as f64) * 20.0 * f64::from(L * H);
            s.mesure("d3d12_pixels", pixels / t / 1e9, "Gpixels/s", '+');
            let mut d = Vec::new();
            repete(duree, |_| {
                let t = Instant::now();
                self.passe(&simple, |l| {
                    donne(l, [0.0; 4]);
                    unsafe { l.DrawInstanced(4, 1, 0, 0) };
                })?;
                d.push(ms(t));
                Ok(())
            })?;
            let c = cadence(&d).ok_or("aucun aller-retour")?;
            s.mesure("d3d12_aller_retour_mediane", c.mediane, "ms", '-');
            s.mesure("d3d12_aller_retour_p99", c.p99, "ms", '-');
            for (nom, connu) in [("shader", false), ("shader_connu", true)] {
                let mut d = Vec::new();
                for n in 0..SHADERS {
                    let b = inedit(n, connu)?;
                    let t = Instant::now();
                    let p = self.pso(&plein, &b, false)?;
                    self.passe(&p, |l| {
                        donne(l, [0.0; 4]);
                        unsafe { l.DrawInstanced(3, 1, 0, 0) };
                    })?;
                    d.push(ms(t));
                }
                let c = cadence(&d).ok_or("aucun pipeline")?;
                s.mesure(&format!("d3d12_{nom}_mediane"), c.mediane, "ms", '-');
                s.mesure(&format!("d3d12_{nom}_pire"), c.pire, "ms", '-');
            }
            Ok(())
        }
    }

    pub fn run() -> i32 {
        let mut a = std::env::args().skip(1);
        let fichier = a.next().and_then(|p| std::fs::File::create(p).ok());
        let duree = Duration::from_secs_f64(
            a.next()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(3.0)
                .clamp(0.2, 60.0),
        );
        let mut s = Sortie(fichier, false);
        let r = Onze::new().and_then(|o| {
            o.mesures(&mut s, duree)?;
            o.fenetre(&mut s, duree)
        });
        s.groupe("Direct3D 11", r);
        let r = Douze::new().and_then(|d| d.mesures(&mut s, duree));
        s.groupe("Direct3D 12", r);
        s.ligne("fin");
        i32::from(s.1)
    }
}
