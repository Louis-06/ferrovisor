//! Sonde Direct3D 12 (étape 27) : crée un périphérique matériel, dessine un triangle vert dans une texture 64x64
//! (signature racine, pipeline, liste de commandes, barrières, clôture), relit l'image, puis fait calculer 256 entiers
//! par un shader de calcul et les vérifie. Les shaders (modèle 5.0) sont compilés dans Windows par `d3dcompiler_47.dll`.
//! Code de retour 0 si les deux résultats sont exacts. `--trace` affiche aussi les messages de débogage du pilote.

#[cfg(windows)]
fn main() {
    if std::env::args().any(|a| a == "--trace") {
        trace::start();
    }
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
    eprintln!("d3d12_probe ne fonctionne que sous Windows");
    std::process::exit(1);
}

/// Lit les messages `OutputDebugString` de ce processus (protocole DBWIN), comme le ferait un débogueur.
#[cfg(windows)]
mod trace {
    use windows::core::s;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::Memory::{
        CreateFileMappingA, MapViewOfFile, FILE_MAP_READ, PAGE_READWRITE,
    };
    use windows::Win32::System::Threading::{
        CreateEventA, SetEvent, WaitForSingleObject, INFINITE,
    };

    /// Taille fixe de la zone partagée : numéro de processus (4 octets) puis texte terminé par zéro.
    const SIZE: usize = 4096;

    pub fn start() {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: objets nommés du protocole DBWIN ; la vue fait SIZE octets et reste ouverte jusqu'à la fin du
            // processus ; elle n'est lue qu'entre le signal « données prêtes » et « tampon libre ».
            unsafe {
                let Ok(free) = CreateEventA(None, false, false, s!("DBWIN_BUFFER_READY")) else {
                    return;
                };
                let Ok(data) = CreateEventA(None, false, false, s!("DBWIN_DATA_READY")) else {
                    return;
                };
                let Ok(map) = CreateFileMappingA(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    SIZE as u32,
                    s!("DBWIN_BUFFER"),
                ) else {
                    return;
                };
                let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, SIZE);
                if view.Value.is_null() {
                    return;
                }
                let bytes = view.Value as *const u8;
                let _ = ready_tx.send(());
                loop {
                    let _ = SetEvent(free);
                    WaitForSingleObject(data, INFINITE);
                    let mut buf = [0u8; SIZE];
                    std::ptr::copy_nonoverlapping(bytes, buf.as_mut_ptr(), SIZE);
                    let pid = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                    if pid == std::process::id() {
                        let text = &buf[4..];
                        let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
                        println!(
                            "[trace] {}",
                            String::from_utf8_lossy(&text[..end]).trim_end()
                        );
                    }
                }
            }
        });
        let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;

    use windows::core::{s, Interface, PCSTR};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        ID3DBlob, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_12_0,
        D3D_FEATURE_LEVEL_12_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    };
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    type Res<T> = Result<T, String>;
    const N: u32 = 64;
    const VALEURS: usize = 256;

    const HLSL: &str = "
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 p[3] = { float2(0, 0.8), float2(0.8, -0.8), float2(-0.8, -0.8) };
    return float4(p[id], 0, 1);
}
float4 ps() : SV_Target { return float4(0, 1, 0, 1); }
RWStructuredBuffer<uint> sortie : register(u0);
[numthreads(64, 1, 1)]
void cs(uint3 id : SV_DispatchThreadID) { sortie[id.x] = id.x * 3 + 7; }
";

    fn etape<T>(nom: &str, r: windows::core::Result<T>) -> Res<T> {
        match r {
            Ok(v) => {
                println!("{nom} = 0x00000000");
                Ok(v)
            }
            Err(e) => Err(format!("{nom} = 0x{:08x}", e.code().0 as u32)),
        }
    }

    fn octets(b: &ID3DBlob) -> &[u8] {
        // SAFETY : le tampon appartient au blob, vivant pendant l'emprunt.
        unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize()) }
    }

    fn compile(entree: PCSTR, cible: PCSTR) -> Res<ID3DBlob> {
        let (mut code, mut err) = (None, None);
        // SAFETY : source et pointeurs de sortie valides pour l'appel.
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
                Some(&mut err),
            )
        };
        match (r, code) {
            (Ok(()), Some(c)) => Ok(c),
            _ => Err(format!(
                "D3DCompile : {}",
                err.map(|e| String::from_utf8_lossy(octets(&e)).into_owned())
                    .unwrap_or_default()
            )),
        }
    }

    fn bytecode(b: &ID3DBlob) -> D3D12_SHADER_BYTECODE {
        let o = octets(b);
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: o.as_ptr().cast(),
            BytecodeLength: o.len(),
        }
    }

    fn tampon(
        d: &ID3D12Device,
        tas: D3D12_HEAP_TYPE,
        taille: u64,
        drapeaux: D3D12_RESOURCE_FLAGS,
        etat: D3D12_RESOURCE_STATES,
    ) -> windows::core::Result<ID3D12Resource> {
        let hp = D3D12_HEAP_PROPERTIES {
            Type: tas,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: taille,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: drapeaux,
            ..Default::default()
        };
        let mut r = None;
        // SAFETY : descripteurs et sortie valides.
        unsafe { d.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc, etat, None, &mut r)? };
        r.ok_or_else(windows::core::Error::empty)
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
        // SAFETY : liste ouverte ; la référence prise par `clone` est rendue juste après l'appel.
        unsafe {
            l.ResourceBarrier(&b);
            let t = &mut *b[0].Anonymous.Transition;
            ManuallyDrop::drop(&mut t.pResource);
        }
    }

    fn racine(d: &ID3D12Device, p: &[D3D12_ROOT_PARAMETER]) -> Res<ID3D12RootSignature> {
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: p.len() as u32,
            pParameters: if p.is_empty() {
                std::ptr::null()
            } else {
                p.as_ptr()
            },
            ..Default::default()
        };
        let mut blob = None;
        // SAFETY : descripteur valide ; le blob vit jusqu'à la création de la signature.
        unsafe {
            etape(
                "D3D12SerializeRootSignature",
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None),
            )?;
            let blob = blob.ok_or("signature racine vide")?;
            etape(
                "CreateRootSignature",
                d.CreateRootSignature(0, octets(&blob)),
            )
        }
    }

    /// Exécute la liste et attend la fin du GPU (20 s au plus).
    fn executer(
        d: &ID3D12Device,
        q: &ID3D12CommandQueue,
        l: &ID3D12GraphicsCommandList,
    ) -> Res<()> {
        // SAFETY : objets COM valides, liste fermée avant l'envoi.
        unsafe {
            etape("Close", l.Close())?;
            q.ExecuteCommandLists(&[Some(l.cast().map_err(|e| e.to_string())?)]);
            let f: ID3D12Fence = etape("CreateFence", d.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
            etape("Signal", q.Signal(&f, 1))?;
            let t = std::time::Instant::now();
            while f.GetCompletedValue() < 1 {
                if t.elapsed().as_secs() > 20 {
                    return Err("clôture jamais signalée en 20 s".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if f.GetCompletedValue() == u64::MAX {
                return Err("périphérique perdu".into());
            }
        }
        Ok(())
    }

    fn relire<T: Copy>(r: &ID3D12Resource, n: usize) -> Res<Vec<T>> {
        let mut p: *mut c_void = std::ptr::null_mut();
        // SAFETY : tampon READBACK d'au moins `n` éléments, mappé le temps de la copie.
        unsafe {
            etape("Map", r.Map(0, None, Some(&mut p)))?;
            let v = std::slice::from_raw_parts(p.cast::<T>(), n).to_vec();
            r.Unmap(0, None);
            Ok(v)
        }
    }

    pub fn run() -> Res<bool> {
        // SAFETY : appels Direct3D 12 avec des descripteurs locaux valides et des objets COM vivants.
        unsafe {
            let fabrique: IDXGIFactory1 = etape("CreateDXGIFactory1", CreateDXGIFactory1())?;
            let ad = etape("EnumAdapters1(0)", fabrique.EnumAdapters1(0))?;
            if let Ok(x) = ad.GetDesc1() {
                let n = x.Description.iter().position(|&c| c == 0).unwrap_or(128);
                println!(
                    "Adaptateur : {}",
                    String::from_utf16_lossy(&x.Description[..n])
                );
            }
            let mut dev: Option<ID3D12Device> = None;
            etape(
                "D3D12CreateDevice(11_0)",
                D3D12CreateDevice(&ad, D3D_FEATURE_LEVEL_11_0, &mut dev),
            )?;
            let d = dev.ok_or("périphérique absent")?;
            let niveaux = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_12_0,
                D3D_FEATURE_LEVEL_12_1,
            ];
            let mut fl = D3D12_FEATURE_DATA_FEATURE_LEVELS {
                NumFeatureLevels: niveaux.len() as u32,
                pFeatureLevelsRequested: niveaux.as_ptr(),
                MaxSupportedFeatureLevel: D3D_FEATURE_LEVEL(0),
            };
            let _ = d.CheckFeatureSupport(
                D3D12_FEATURE_FEATURE_LEVELS,
                (&mut fl as *mut D3D12_FEATURE_DATA_FEATURE_LEVELS).cast(),
                size_of_val(&fl) as u32,
            );
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            let sm_lu = d
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&mut sm as *mut D3D12_FEATURE_DATA_SHADER_MODEL).cast(),
                    size_of_val(&sm) as u32,
                )
                .is_ok();
            println!(
                "niveau 0x{:x}, modèle de shaders {}",
                fl.MaxSupportedFeatureLevel.0,
                if sm_lu {
                    format!(
                        "{}.{}",
                        sm.HighestShaderModel.0 >> 4,
                        sm.HighestShaderModel.0 & 15
                    )
                } else {
                    "inconnu".into()
                }
            );
            let q: ID3D12CommandQueue = etape(
                "CreateCommandQueue",
                d.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()),
            )?;
            let alloc: ID3D12CommandAllocator = etape(
                "CreateCommandAllocator",
                d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT),
            )?;

            // --- Triangle ---
            let rs = racine(&d, &[])?;
            let (vs, ps) = (
                compile(s!("vs"), s!("vs_5_0"))?,
                compile(s!("ps"), s!("ps_5_0"))?,
            );
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(rs.clone())),
                VS: bytecode(&vs),
                PS: bytecode(&ps),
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
            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(N),
                Height: N,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let hp = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let mut tex: Option<ID3D12Resource> = None;
            etape(
                "CreateCommittedResource(rendu)",
                d.CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut tex,
                ),
            )?;
            let tex = tex.ok_or("texture absente")?;
            let tas: ID3D12DescriptorHeap = etape(
                "CreateDescriptorHeap(RTV)",
                d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                }),
            )?;
            let rtv = tas.GetCPUDescriptorHandleForHeapStart();
            d.CreateRenderTargetView(&tex, None, rtv);
            let mut place = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0u64;
            d.GetCopyableFootprints(
                &tex_desc,
                0,
                1,
                0,
                Some(&mut place),
                None,
                None,
                Some(&mut total),
            );
            let retour = etape(
                "CreateCommittedResource(relecture)",
                tampon(
                    &d,
                    D3D12_HEAP_TYPE_READBACK,
                    total,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ),
            )?;
            let l: ID3D12GraphicsCommandList = etape(
                "CreateCommandList",
                d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso),
            )?;
            l.SetGraphicsRootSignature(&rs);
            l.RSSetViewports(&[D3D12_VIEWPORT {
                Width: N as f32,
                Height: N as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            l.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
                right: N as i32,
                bottom: N as i32,
                ..Default::default()
            }]);
            l.OMSetRenderTargets(1, Some(&rtv), false, None);
            l.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0], None);
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            l.DrawInstanced(3, 1, 0, 0);
            barriere(
                &l,
                &tex,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            let mut dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(retour.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: place,
                },
            };
            let mut src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            l.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            ManuallyDrop::drop(&mut dst.pResource);
            ManuallyDrop::drop(&mut src.pResource);
            executer(&d, &q, &l)?;
            let img: Vec<u8> = relire(&retour, total as usize)?;
            let pas = place.Footprint.RowPitch as usize;
            let px = |x: usize, y: usize| -> [u8; 4] {
                let i = y * pas + x * 4;
                [img[i], img[i + 1], img[i + 2], img[i + 3]]
            };
            let (mut verts, mut noirs, mut autres) = (0, 0, 0);
            for y in 0..N as usize {
                for x in 0..N as usize {
                    match px(x, y) {
                        [0, 255, 0, 255] => verts += 1,
                        [0, 0, 0, 255] => noirs += 1,
                        _ => autres += 1,
                    }
                }
            }
            let tri = px(32, 32) == [0, 255, 0, 255]
                && px(0, 0) == [0, 0, 0, 255]
                && autres == 0
                && (1100..1600).contains(&verts);
            println!(
                "triangle : centre {:?}, coin {:?}, verts {verts}, noirs {noirs}, autres {autres} -> {}",
                px(32, 32),
                px(0, 0),
                if tri { "OK" } else { "ECHEC" }
            );

            // --- Calcul ---
            let param = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR::default(),
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            };
            let rs = racine(&d, &[param])?;
            let cs = compile(s!("cs"), s!("cs_5_0"))?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(rs.clone())),
                CS: bytecode(&cs),
                ..Default::default()
            };
            let pso: Res<ID3D12PipelineState> = etape(
                "CreateComputePipelineState",
                d.CreateComputePipelineState(&desc),
            );
            ManuallyDrop::drop(&mut desc.pRootSignature);
            let pso = pso?;
            let taille = (VALEURS * 4) as u64;
            let uav = etape(
                "CreateCommittedResource(UAV)",
                tampon(
                    &d,
                    D3D12_HEAP_TYPE_DEFAULT,
                    taille,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ),
            )?;
            let retour = etape(
                "CreateCommittedResource(relecture 2)",
                tampon(
                    &d,
                    D3D12_HEAP_TYPE_READBACK,
                    taille,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ),
            )?;
            etape("Reset(allocateur)", alloc.Reset())?;
            etape("Reset(liste)", l.Reset(&alloc, &pso))?;
            l.SetComputeRootSignature(&rs);
            l.SetComputeRootUnorderedAccessView(0, uav.GetGPUVirtualAddress());
            l.Dispatch((VALEURS / 64) as u32, 1, 1);
            barriere(
                &l,
                &uav,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            l.CopyBufferRegion(&retour, 0, &uav, 0, taille);
            executer(&d, &q, &l)?;
            let v: Vec<u32> = relire(&retour, VALEURS)?;
            let justes = v
                .iter()
                .enumerate()
                .filter(|(i, x)| **x == *i as u32 * 3 + 7)
                .count();
            println!(
                "calcul : {justes}/{VALEURS} valeurs exactes -> {}",
                if justes == VALEURS { "OK" } else { "ECHEC" }
            );
            Ok(tri && justes == VALEURS)
        }
    }
}
