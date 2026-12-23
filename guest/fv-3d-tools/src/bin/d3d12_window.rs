//! Sonde Direct3D 12 à fenêtre (étape 27) : ouvre une fenêtre, présente des images par une chaîne d'échange « flip »,
//! puis relit ce que Windows affiche vraiment à l'écran. Chaque image a quatre quarts de couleurs fixes et, au centre,
//! un carré dont la couleur vient d'un tampon UPLOAD laissé mappé et réécrit à chaque image, comme dans les jeux.
//! Usage : `d3d12_window [images]`. Code de retour 0 si les cinq couleurs lues à l'écran sont exactes.

#[cfg(windows)]
fn main() {
    std::process::exit(match imp::run() {
        Ok(true) => 0,
        Ok(false) => 2,
        Err(e) => {
            println!("ECHEC : {e}");
            1
        }
    });
}

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d12_window ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use std::time::{Duration, Instant};

    use windows::core::{s, w, Interface, PCSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        ID3DBlob, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
    };
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC, CLR_INVALID};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type Res<T> = Result<T, String>;
    const COTE: u32 = 256;
    const TAMPONS: usize = 2;
    /// Rouge, vert, bleu, blanc : haut gauche, haut droite, bas gauche, bas droite.
    const QUARTS: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 1.0, 1.0],
    ];

    const HLSL: &str = "
cbuffer c : register(b0) { float4 couleur; };
float4 vs(uint id : SV_VertexID) : SV_Position {
    return float4((id & 1) ? 0.25 : -0.25, (id & 2) ? 0.25 : -0.25, 0, 1);
}
float4 ps() : SV_Target { return couleur; }
";

    fn etape<T>(nom: &str, r: windows::core::Result<T>) -> Res<T> {
        r.map_err(|e| format!("{nom} = 0x{:08x}", e.code().0 as u32))
    }

    fn octets(b: &ID3DBlob) -> &[u8] {
        // SAFETY: le tampon appartient au blob, vivant pendant l'emprunt.
        unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize()) }
    }

    fn compile(entree: PCSTR, cible: PCSTR) -> Res<ID3DBlob> {
        let mut code = None;
        // SAFETY: source et pointeur de sortie valides pour l'appel.
        let r = unsafe {
            D3DCompile(
                HLSL.as_ptr().cast(),
                HLSL.len(),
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

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: transmission telle quelle du message reçu.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn messages() {
        let mut m = MSG::default();
        // SAFETY: structure locale valide ; fenêtres de ce fil seulement.
        unsafe {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }

    fn barriere(
        l: &ID3D12GraphicsCommandList,
        r: &ID3D12Resource,
        avant: D3D12_RESOURCE_STATES,
        apres: D3D12_RESOURCE_STATES,
    ) {
        let mut b = [D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(r.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: avant,
                    StateAfter: apres,
                }),
            },
        }];
        // SAFETY: liste ouverte ; la référence prise par `clone` est rendue juste après l'appel.
        unsafe {
            l.ResourceBarrier(&b);
            ManuallyDrop::drop(&mut (*b[0].Anonymous.Transition).pResource);
        }
    }

    fn attendre(f: &ID3D12Fence, v: u64) -> Res<()> {
        let t = Instant::now();
        // SAFETY: clôture vivante.
        while unsafe { f.GetCompletedValue() } < v {
            if t.elapsed() > Duration::from_secs(10) {
                return Err(format!("clôture {v} jamais signalée en 10 s"));
            }
            std::thread::yield_now();
        }
        Ok(())
    }

    /// Couleur du carré central à l'image `i` : 16 teintes, toutes différentes des quarts.
    fn centre(i: u64) -> [u8; 3] {
        [((i % 16) * 16) as u8, 128, 64]
    }

    pub fn run() -> Res<bool> {
        let images: u64 = std::env::args()
            .nth(1)
            .and_then(|a| a.parse().ok())
            .unwrap_or(300)
            .max(1);
        // SAFETY: appels Win32 et Direct3D 12 avec des descripteurs locaux valides et des objets COM vivants ; le tampon
        // mappé fait 256 octets par image en vol et n'est réécrit qu'après la clôture de son emplacement.
        unsafe {
            let module = etape("GetModuleHandle", GetModuleHandleW(None))?;
            let classe = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: w!("fv_d3d12_window"),
                ..Default::default()
            };
            RegisterClassW(&classe);
            let fenetre = etape(
                "CreateWindowEx",
                CreateWindowExW(
                    WS_EX_TOPMOST,
                    w!("fv_d3d12_window"),
                    w!("Direct3D 12"),
                    WS_POPUP | WS_VISIBLE,
                    100,
                    100,
                    COTE as i32,
                    COTE as i32,
                    None,
                    None,
                    Some(module.into()),
                    None,
                ),
            )?;
            messages();

            let fabrique: IDXGIFactory4 = etape(
                "CreateDXGIFactory2",
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)),
            )?;
            let ad = etape("EnumAdapters1(0)", fabrique.EnumAdapters1(0))?;
            let mut dev: Option<ID3D12Device> = None;
            etape(
                "D3D12CreateDevice",
                D3D12CreateDevice(&ad, D3D_FEATURE_LEVEL_11_0, &mut dev),
            )?;
            let d = dev.ok_or("périphérique absent")?;
            let q: ID3D12CommandQueue = etape(
                "CreateCommandQueue",
                d.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()),
            )?;
            let sc = etape(
                "CreateSwapChainForHwnd",
                fabrique.CreateSwapChainForHwnd(
                    &q,
                    fenetre,
                    &DXGI_SWAP_CHAIN_DESC1 {
                        Width: COTE,
                        Height: COTE,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: TAMPONS as u32,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        ..Default::default()
                    },
                    None,
                    None,
                ),
            )?;
            let sc: IDXGISwapChain3 = etape("IDXGISwapChain3", sc.cast())?;
            println!("fenêtre et chaîne d'échange créées");

            let tas: ID3D12DescriptorHeap = etape(
                "CreateDescriptorHeap",
                d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: TAMPONS as u32,
                    ..Default::default()
                }),
            )?;
            let pas = d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let base = tas.GetCPUDescriptorHandleForHeapStart();
            let vue = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: base.ptr + i * pas,
            };
            let (mut fonds, mut allocs) = (Vec::new(), Vec::new());
            for i in 0..TAMPONS {
                let r: ID3D12Resource = etape("GetBuffer", sc.GetBuffer(i as u32))?;
                d.CreateRenderTargetView(&r, None, vue(i));
                fonds.push(r);
                let a: ID3D12CommandAllocator = etape(
                    "CreateCommandAllocator",
                    d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT),
                )?;
                allocs.push(a);
            }

            let param = [D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR::default(),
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
            let blob = blob.ok_or("signature racine vide")?;
            let rs: ID3D12RootSignature = etape(
                "CreateRootSignature",
                d.CreateRootSignature(0, octets(&blob)),
            )?;
            let (vs, ps) = (
                compile(s!("vs"), s!("vs_5_0"))?,
                compile(s!("ps"), s!("ps_5_0"))?,
            );
            let code = |b: &ID3DBlob| D3D12_SHADER_BYTECODE {
                pShaderBytecode: b.GetBufferPointer(),
                BytecodeLength: b.GetBufferSize(),
            };
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(rs.clone())),
                VS: code(&vs),
                PS: code(&ps),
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
            desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
            let pso: Res<ID3D12PipelineState> = etape(
                "CreateGraphicsPipelineState",
                d.CreateGraphicsPipelineState(&desc),
            );
            ManuallyDrop::drop(&mut desc.pRootSignature);
            let pso = pso?;

            let mut cb: Option<ID3D12Resource> = None;
            etape(
                "CreateCommittedResource(UPLOAD)",
                d.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_UPLOAD,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256 * TAMPONS as u64,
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
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut cb,
                ),
            )?;
            let cb = cb.ok_or("tampon absent")?;
            let mut mappe: *mut c_void = std::ptr::null_mut();
            etape("Map", cb.Map(0, None, Some(&mut mappe)))?;

            let liste: ID3D12GraphicsCommandList = etape(
                "CreateCommandList",
                d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocs[0], None),
            )?;
            etape("Close", liste.Close())?;
            let cloture: ID3D12Fence =
                etape("CreateFence", d.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
            let mut valeurs = [0u64; TAMPONS];
            let debut = Instant::now();
            let m = (COTE / 2) as i32;
            let t = COTE as i32;
            for i in 0..images {
                messages();
                let k = sc.GetCurrentBackBufferIndex() as usize;
                attendre(&cloture, valeurs[k])?;
                let c = centre(i);
                let couleur = [
                    f32::from(c[0]) / 255.0,
                    f32::from(c[1]) / 255.0,
                    f32::from(c[2]) / 255.0,
                    1.0,
                ];
                std::ptr::copy_nonoverlapping(
                    couleur.as_ptr(),
                    mappe.cast::<u8>().add(256 * k).cast::<f32>(),
                    4,
                );
                etape("Reset(allocateur)", allocs[k].Reset())?;
                etape("Reset(liste)", liste.Reset(&allocs[k], &pso))?;
                barriere(
                    &liste,
                    &fonds[k],
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                let v = vue(k);
                liste.OMSetRenderTargets(1, Some(&v), false, None);
                for (n, q) in QUARTS.iter().enumerate() {
                    let (x, y) = ((n as i32 & 1) * m, (n as i32 >> 1) * m);
                    let r = RECT {
                        left: x,
                        top: y,
                        right: x + m,
                        bottom: y + m,
                    };
                    liste.ClearRenderTargetView(v, q, Some(&[r]));
                }
                liste.SetGraphicsRootSignature(&rs);
                liste.SetGraphicsRootConstantBufferView(
                    0,
                    cb.GetGPUVirtualAddress() + 256 * k as u64,
                );
                liste.RSSetViewports(&[D3D12_VIEWPORT {
                    Width: COTE as f32,
                    Height: COTE as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]);
                liste.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: t,
                    bottom: t,
                }]);
                liste.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                liste.DrawInstanced(4, 1, 0, 0);
                barriere(
                    &liste,
                    &fonds[k],
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_PRESENT,
                );
                etape("Close", liste.Close())?;
                q.ExecuteCommandLists(&[Some(etape("liste", liste.cast())?)]);
                etape("Present", sc.Present(0, DXGI_PRESENT(0)).ok())?;
                valeurs[k] = i + 1;
                etape("Signal", q.Signal(&cloture, i + 1))?;
            }
            attendre(&cloture, images)?;
            println!(
                "{images} images en {:.2} s ({:.0} images/s)",
                debut.elapsed().as_secs_f64(),
                images as f64 / debut.elapsed().as_secs_f64()
            );
            etape("GetDeviceRemovedReason", d.GetDeviceRemovedReason())?;

            // Laisse le bureau composer la dernière image, puis lit l'écran.
            let fin = Instant::now();
            while fin.elapsed() < Duration::from_millis(700) {
                messages();
                std::thread::sleep(Duration::from_millis(10));
            }
            let c = centre(images - 1);
            let points = [
                ("haut gauche", t / 8, t / 8, [255, 0, 0]),
                ("haut droite", t * 7 / 8, t / 8, [0, 255, 0]),
                ("bas gauche", t / 8, t * 7 / 8, [0, 0, 255]),
                ("bas droite", t * 7 / 8, t * 7 / 8, [255, 255, 255]),
                ("centre", m, m, c),
            ];
            let mut origine = POINT::default();
            let _ = ClientToScreen(fenetre, &mut origine);
            let ecran = GetDC(None);
            let mut ok = true;
            for (nom, x, y, voulu) in points {
                let p = GetPixel(ecran, origine.x + x, origine.y + y);
                let lu = [p.0 as u8, (p.0 >> 8) as u8, (p.0 >> 16) as u8];
                let bon =
                    p.0 != CLR_INVALID && lu.iter().zip(voulu).all(|(a, b)| a.abs_diff(b) <= 2);
                println!(
                    "écran, {nom} : {lu:?}, attendu {voulu:?} -> {}",
                    if bon { "OK" } else { "FAUX" }
                );
                ok &= bon;
            }
            ReleaseDC(None, ecran);
            cb.Unmap(0, None);
            Ok(ok)
        }
    }
}
