//! Sonde Direct3D 12 (étape 27) : crée un périphérique matériel, dessine un triangle vert dans une texture 64x64
//! (signature racine, pipeline, liste de commandes, barrières, clôture), relit l'image, puis fait calculer 256 entiers
//! par un shader de calcul et les vérifie. Les shaders (modèle 5.0) sont compilés dans Windows par `d3dcompiler_47.dll`.
//! `--complet` essaie aussi les autres étages et opérations (textures, profondeur, géométrie, tessellation, atomiques…).
//! Avec `--dxil`, ils sont d'abord convertis au modèle 6.0. Code de retour 0 si les deux résultats sont exacts. `--trace` affiche aussi les messages de débogage du pilote.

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
        D3D_FEATURE_LEVEL_12_1, D3D_PRIMITIVE_TOPOLOGY,
        D3D_PRIMITIVE_TOPOLOGY_3_CONTROL_POINT_PATCHLIST, D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
        D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
    };
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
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

cbuffer C : register(b0) { float4 echelle; uint4 entiers; }
Texture2D<float4> image : register(t0);
SamplerState proche : register(s0);
struct Entree {
    float2 p : POSITION; float4 c : COLOR; float2 uv : TEXCOORD0;
    float4 placement : INSTANCE0; float4 teinte : TEINTE; uint iid : SV_InstanceID;
};
struct Sommet {
    float4 pos : SV_Position; float4 c : COLOR; float2 uv : TEXCOORD0; nointerpolation uint iid : NUMERO;
};
Sommet vs2(Entree e) {
    Sommet s;
    s.pos = float4((e.p * e.placement.x + e.placement.yz) * echelle.x, e.placement.w, 1);
    s.c = e.c * e.teinte; s.uv = e.uv; s.iid = e.iid;
    return s;
}
float4 ps2(Sommet s) : SV_Target {
    float4 t = image.Sample(proche, s.uv);
    if (s.iid == 1 && t.r + t.g < 0.01) discard;
    return t * s.c * echelle.y;
}

struct Point { float4 pos : SV_Position; float4 c : COLOR; };
Point vs3(uint id : SV_VertexID) {
    Point p;
    p.pos = float4(id & 1 ? 0.5 : -0.5, id & 2 ? 0.5 : -0.5, 0, 1);
    p.c = float4(0, 1, 0, 1);
    return p;
}
[maxvertexcount(4)]
void gs3(point Point e[1], inout TriangleStream<Point> f) {
    for (uint i = 0; i < 4; i++) {
        Point p = e[0];
        p.pos.xy += float2(i & 1 ? 0.125 : -0.125, i & 2 ? 0.125 : -0.125);
        f.Append(p);
    }
}
float4 ps3(Point p) : SV_Target { return p.c; }

struct Bord { float cote[3] : SV_TessFactor; float centre : SV_InsideTessFactor; };
Bord bords(InputPatch<Point, 3> e) { Bord b; b.cote[0] = b.cote[1] = b.cote[2] = 3; b.centre = 4; return b; }
Point vs4(uint id : SV_VertexID) {
    Point p;
    p.pos = float4(id == 2 ? 1 : -1, id == 1 ? 1 : -1, 0, 1);
    p.c = float4(0, 1, 0, 1);
    return p;
}
[domain(\"tri\")] [partitioning(\"integer\")] [outputtopology(\"triangle_cw\")]
[outputcontrolpoints(3)] [patchconstantfunc(\"bords\")]
Point hs4(InputPatch<Point, 3> e, uint i : SV_OutputControlPointID) { return e[i]; }
[domain(\"tri\")]
Point ds4(Bord b, float3 w : SV_DomainLocation, const OutputPatch<Point, 3> e) {
    Point p;
    p.pos = e[0].pos * w.x + e[1].pos * w.y + e[2].pos * w.z;
    p.c = e[0].c * w.x + e[1].c * w.y + e[2].c * w.z;
    return p;
}

Texture2D<float> profondeurs : register(t1);
SamplerComparisonState ombre : register(s1);
RWTexture2D<float4> peinture : register(u0);
RWByteAddressBuffer mesures : register(u1);
[numthreads(4, 4, 1)]
void cs3(uint3 id : SV_DispatchThreadID) {
    float2 uv = (id.xy + 0.5) / 4;
    uint l, h, n;
    image.GetDimensions(0, l, h, n);
    float4 t = image.Load(int3(id.xy, 0));
    float4 e = image.SampleLevel(proche, uv, 0, int2(1, 0));
    float4 g = image.GatherGreen(proche, float2(0.5, 0.5));
    float o = profondeurs.SampleCmpLevelZero(ombre, uv, 0.5);
    uint i = id.y * 4 + id.x;
    mesures.Store4(i * 32, uint4(t.r * 255 + 0.5, e.r * 255 + 0.5, o > 0.5, l * 100 + h * 10 + n));
    mesures.Store4(i * 32 + 16, uint4(g * 255 + 0.5));
    peinture[id.xy] = float4(id.x / 3.0, id.y / 3.0, t.b, 1);
}

StructuredBuffer<float4> reels : register(t0);
RWStructuredBuffer<uint4> resultats : register(u0);
RWByteAddressBuffer atomes : register(u1);
groupshared uint partage[64];
[numthreads(64, 1, 1)]
void cs2(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    partage[gi] = id.x * id.x + entiers.x;
    GroupMemoryBarrierWithGroupSync();
    uint voisin = partage[(gi + 1) & 63];
    uint ancien;
    atomes.InterlockedAdd(0, id.x, ancien);
    atomes.InterlockedMax(4, id.x ^ 85, ancien);
    float4 v = reels[id.x & 15];
    float f = sqrt(v.x) * echelle.x + sin(v.y) + exp2(v.z) + frac(v.w * 1.5) + pow(abs(v.x) + 1, 0.5);
    uint b = countbits(id.x) | firstbithigh(id.x | 1) << 8 | reversebits(id.x) >> 24 << 16;
    int m = (int)id.x - 100;
    for (uint i = 0; i < (id.x & 7); i++) m = m * 3 - (int)i;
    switch (id.x % 5) { case 0: m += 11; break; case 3: m = -m; break; default: m ^= 6; break; }
    resultats[id.x] = uint4(voisin, b ^ f32tof16(v.x), asuint(f), (uint)(m / 7) + id.x % 9);
}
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

    fn compile(entree: PCSTR, cible: PCSTR) -> Res<Vec<u8>> {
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
            (Ok(()), Some(c)) => {
                let dxbc = octets(&c).to_vec();
                let mut verif = dxbc.clone();
                fv_3d_tools::dxil::sign(&mut verif);
                if verif != dxbc {
                    return Err("empreinte du conteneur mal calculée".into());
                }
                if std::env::args().any(|a| a == "--dxil") {
                    let v = fv_3d_tools::dxil::from_dxbc(&dxbc)?;
                    println!("DXIL : {} octets", v.len());
                    if std::env::args().any(|a| a == "--dump") {
                        let hex: String = v.iter().map(|b| format!("{b:02x}")).collect();
                        println!("DUMP {hex}");
                    }
                    return Ok(v);
                }
                Ok(dxbc)
            }
            _ => Err(format!(
                "D3DCompile : {}",
                err.map(|e| String::from_utf8_lossy(octets(&e)).into_owned())
                    .unwrap_or_default()
            )),
        }
    }

    fn bytecode(o: &[u8]) -> D3D12_SHADER_BYTECODE {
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
        let proche = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let ombre = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_COMPARISON_MIN_MAG_MIP_POINT,
            ComparisonFunc: D3D12_COMPARISON_FUNC_LESS,
            ShaderRegister: 1,
            ..proche
        };
        let echantillons = [proche, ombre];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumStaticSamplers: 2,
            pStaticSamplers: echantillons.as_ptr(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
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
            let complet = !std::env::args().any(|a| a == "--complet") || complet(&d, &q)?;
            Ok(tri && justes == VALEURS && complet)
        }
    }

    fn vue(kind: D3D12_ROOT_PARAMETER_TYPE, registre: u32) -> D3D12_ROOT_PARAMETER {
        D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: registre,
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }
    }

    /// Tampon « upload » rempli avec `v`.
    fn charge<T: Copy>(d: &ID3D12Device, v: &[T]) -> Res<ID3D12Resource> {
        let taille = std::mem::size_of_val(v);
        let r = tampon(
            d,
            D3D12_HEAP_TYPE_UPLOAD,
            taille.next_multiple_of(256) as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )
        .map_err(|e| format!("tampon : {e}"))?;
        let mut p: *mut c_void = std::ptr::null_mut();
        // SAFETY : tampon d'au moins `taille` octets, mappé le temps de la copie.
        unsafe {
            r.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::copy_nonoverlapping(v.as_ptr().cast::<u8>(), p.cast(), taille);
            r.Unmap(0, None);
        }
        Ok(r)
    }

    fn texture(
        d: &ID3D12Device,
        cote: u32,
        format: DXGI_FORMAT,
        drapeaux: D3D12_RESOURCE_FLAGS,
        etat: D3D12_RESOURCE_STATES,
    ) -> Res<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(cote),
            Height: cote,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: drapeaux,
            ..Default::default()
        };
        let hp = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut r = None;
        // SAFETY : descripteurs et sortie valides.
        unsafe {
            d.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc, etat, None, &mut r)
                .map_err(|e| format!("texture : {e}"))?;
        }
        r.ok_or_else(|| "texture absente".into())
    }

    fn tas(
        d: &ID3D12Device,
        genre: D3D12_DESCRIPTOR_HEAP_TYPE,
        drapeaux: D3D12_DESCRIPTOR_HEAP_FLAGS,
    ) -> Res<ID3D12DescriptorHeap> {
        // SAFETY : descripteur valide.
        unsafe {
            d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: genre,
                NumDescriptors: 3,
                Flags: drapeaux,
                ..Default::default()
            })
            .map_err(|e| format!("tas : {e}"))
        }
    }

    /// Copie `tex` (RGBA, `cote` pixels) vers ou depuis un tampon aux lignes de 256 octets.
    fn copie(
        l: &ID3D12GraphicsCommandList,
        tex: &ID3D12Resource,
        tampon: &ID3D12Resource,
        cote: u32,
        format: DXGI_FORMAT,
        lire: bool,
    ) {
        let mut t = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let mut b = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(tampon.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: cote,
                        Height: cote,
                        Depth: 1,
                        RowPitch: 256,
                    },
                },
            },
        };
        // SAFETY : liste ouverte, ressources vivantes ; les références prises sont rendues après l'appel.
        unsafe {
            if lire {
                l.CopyTextureRegion(&b, 0, 0, 0, &t, None);
            } else {
                l.CopyTextureRegion(&t, 0, 0, 0, &b, None);
            }
            ManuallyDrop::drop(&mut t.pResource);
            ManuallyDrop::drop(&mut b.pResource);
        }
    }

    fn juge(nom: &str, ok: bool, detail: String) -> bool {
        println!("{nom} : {detail} -> {}", if ok { "OK" } else { "ECHEC" });
        ok
    }

    /// Essais des autres étages et opérations : chaque résultat est recalculé ici et comparé.
    fn complet(d: &ID3D12Device, q: &ID3D12CommandQueue) -> Res<bool> {
        let mut bon = true;
        for (nom, essai) in [
            (
                "sommets",
                sommets as fn(&ID3D12Device, &ID3D12CommandQueue) -> Res<bool>,
            ),
            ("géométrie", |d, q| etages(d, q, false)),
            ("tessellation", |d, q| etages(d, q, true)),
            ("calcul complet", calcul),
            ("textures", textures),
        ] {
            match essai(d, q) {
                Ok(ok) => bon &= ok,
                Err(e) => bon = juge(nom, false, e),
            }
        }
        Ok(bon)
    }

    /// Tout ce qui sert à un rendu 64x64, relu en RGBA (lignes de 256 octets).
    struct Rendu<'a> {
        racine: &'a ID3D12RootSignature,
        desc: D3D12_GRAPHICS_PIPELINE_STATE_DESC,
        topologie: D3D_PRIMITIVE_TOPOLOGY,
    }

    fn rendre(
        d: &ID3D12Device,
        q: &ID3D12CommandQueue,
        mut r: Rendu,
        avant: impl FnOnce(&ID3D12GraphicsCommandList),
        dessin: impl FnOnce(&ID3D12GraphicsCommandList),
    ) -> Res<Vec<u8>> {
        r.desc.pRootSignature = ManuallyDrop::new(Some(r.racine.clone()));
        r.desc.SampleMask = u32::MAX;
        r.desc.NumRenderTargets = 1;
        r.desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        r.desc.DSVFormat = DXGI_FORMAT_D32_FLOAT;
        r.desc.SampleDesc.Count = 1;
        r.desc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
        r.desc.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
        r.desc.RasterizerState.DepthClipEnable = true.into();
        r.desc.BlendState.RenderTarget[0].RenderTargetWriteMask =
            D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        r.desc.DepthStencilState.DepthEnable = true.into();
        r.desc.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
        r.desc.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_LESS;
        let e = |e: windows::core::Error| e.to_string();
        // SAFETY : descripteurs locaux valides, objets COM vivants jusqu'à la fin de l'exécution par le GPU.
        unsafe {
            let pso: windows::core::Result<ID3D12PipelineState> =
                d.CreateGraphicsPipelineState(&r.desc);
            ManuallyDrop::drop(&mut r.desc.pRootSignature);
            let pso = pso.map_err(|e| format!("pipeline : {e}"))?;
            let cible = texture(
                d,
                N,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )?;
            let fond = texture(
                d,
                N,
                DXGI_FORMAT_D32_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
            )?;
            let (tr, td) = (
                tas(
                    d,
                    D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                )?,
                tas(
                    d,
                    D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                    D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                )?,
            );
            let (rtv, dsv) = (
                tr.GetCPUDescriptorHandleForHeapStart(),
                td.GetCPUDescriptorHandleForHeapStart(),
            );
            d.CreateRenderTargetView(&cible, None, rtv);
            d.CreateDepthStencilView(&fond, None, dsv);
            let taille = 256 * N as usize;
            let retour = tampon(
                d,
                D3D12_HEAP_TYPE_READBACK,
                taille as u64,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )
            .map_err(e)?;
            let alloc: ID3D12CommandAllocator = d
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(e)?;
            let l: ID3D12GraphicsCommandList = d
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso)
                .map_err(e)?;
            avant(&l);
            l.SetGraphicsRootSignature(r.racine);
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
            l.OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
            l.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0], None);
            l.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
            l.IASetPrimitiveTopology(r.topologie);
            dessin(&l);
            barriere(
                &l,
                &cible,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            copie(&l, &cible, &retour, N, DXGI_FORMAT_R8G8B8A8_UNORM, true);
            executer(d, q, &l)?;
            relire(&retour, taille)
        }
    }

    /// Tampons de sommets et d'instances, constantes, texture, profondeur et `discard`.
    fn sommets(d: &ID3D12Device, q: &ID3D12CommandQueue) -> Res<bool> {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct S([f32; 2], [u8; 4], [f32; 2]);
        let c = [255, 128, 255, 255];
        let vb = charge(
            d,
            &[
                S([-1.0, 1.0], c, [0.0, 0.0]),
                S([1.0, 1.0], c, [1.0, 0.0]),
                S([-1.0, -1.0], c, [0.0, 1.0]),
                S([1.0, -1.0], c, [1.0, 1.0]),
            ],
        )?;
        // Instance 0 : petite, devant ; instance 1 : plein écran, derrière.
        let ib = charge(
            d,
            &[
                [[0.5f32, 0.0, 0.0, 0.25], [1.0, 0.5, 1.0, 1.0]],
                [[1.0, 0.0, 0.0, 0.5], [1.0, 1.0, 1.0, 1.0]],
            ],
        )?;
        let cb = charge(d, &[1.0f32, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0])?;
        let texel = |x: usize, y: usize| [(x * 60) as u8, (y * 60) as u8, 200, 255];
        let mut pixels = vec![[0u8; 4]; 64 * 4];
        for y in 0..4 {
            for x in 0..4 {
                pixels[y * 64 + x] = texel(x, y);
            }
        }
        let envoi = charge(d, &pixels)?;
        let tex = texture(
            d,
            4,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let vues = tas(
            d,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        )?;
        let plage = [D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            ..Default::default()
        }];
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: plage.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let rs = racine(d, &[vue(D3D12_ROOT_PARAMETER_TYPE_CBV, 0), table])?;
        let (vs, ps) = (
            compile(s!("vs2"), s!("vs_5_0"))?,
            compile(s!("ps2"), s!("ps_5_0"))?,
        );
        let el = |nom: PCSTR, format, slot: u32, decalage| D3D12_INPUT_ELEMENT_DESC {
            SemanticName: nom,
            SemanticIndex: 0,
            Format: format,
            InputSlot: slot,
            AlignedByteOffset: decalage,
            InputSlotClass: if slot == 0 {
                D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA
            } else {
                D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA
            },
            InstanceDataStepRate: slot,
        };
        let entrees = [
            el(s!("POSITION"), DXGI_FORMAT_R32G32_FLOAT, 0, 0),
            el(s!("COLOR"), DXGI_FORMAT_R8G8B8A8_UNORM, 0, 8),
            el(s!("TEXCOORD"), DXGI_FORMAT_R32G32_FLOAT, 0, 12),
            el(s!("INSTANCE"), DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 0),
            el(s!("TEINTE"), DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 16),
        ];
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            VS: bytecode(&vs),
            PS: bytecode(&ps),
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: entrees.as_ptr(),
                NumElements: entrees.len() as u32,
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ..Default::default()
        };
        // SAFETY : objets COM vivants jusqu'à la fin de `rendre`, qui attend le GPU.
        let img = unsafe {
            d.CreateShaderResourceView(&tex, None, vues.GetCPUDescriptorHandleForHeapStart());
            rendre(
                d,
                q,
                Rendu {
                    racine: &rs,
                    desc,
                    topologie: D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
                },
                |l| {
                    copie(l, &tex, &envoi, 4, DXGI_FORMAT_R8G8B8A8_UNORM, false);
                    barriere(
                        l,
                        &tex,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    );
                },
                |l| {
                    l.SetDescriptorHeaps(&[Some(vues.clone())]);
                    l.SetGraphicsRootConstantBufferView(0, cb.GetGPUVirtualAddress());
                    l.SetGraphicsRootDescriptorTable(1, vues.GetGPUDescriptorHandleForHeapStart());
                    let v = |r: &ID3D12Resource, pas: u32, n: u32| D3D12_VERTEX_BUFFER_VIEW {
                        BufferLocation: r.GetGPUVirtualAddress(),
                        SizeInBytes: pas * n,
                        StrideInBytes: pas,
                    };
                    l.IASetVertexBuffers(0, Some(&[v(&vb, 20, 4), v(&ib, 32, 2)]));
                    l.DrawInstanced(4, 2, 0, 0);
                },
            )?
        };
        let mut faux = 0;
        for y in 0..64usize {
            for x in 0..64usize {
                let devant = (16..48).contains(&x) && (16..48).contains(&y);
                let (t, vert) = if devant {
                    (texel((x - 16) / 8, (y - 16) / 8), 0.5)
                } else {
                    (texel(x / 16, y / 16), 1.0)
                };
                let mut attendu = [
                    f32::from(t[0]) * 0.5,
                    f32::from(t[1]) * 0.5 * vert * 128.0 / 255.0,
                    100.0,
                    127.5,
                ];
                if !devant && t[0] == 0 && t[1] == 0 {
                    attendu = [0.0, 0.0, 0.0, 255.0];
                }
                let i = y * 256 + x * 4;
                if (0..4).any(|c| (f32::from(img[i + c]) - attendu[c]).abs() > 1.01) {
                    if faux == 0 {
                        println!(
                            "premier écart en {x},{y} : {:?} au lieu de {attendu:?}",
                            &img[i..i + 4]
                        );
                    }
                    faux += 1;
                }
            }
        }
        Ok(juge(
            "sommets",
            faux == 0,
            format!("{faux} pixels faux sur 4096"),
        ))
    }

    /// Shader de géométrie (quatre carrés de 8 pixels) ou tessellation (un demi-écran).
    fn etages(d: &ID3D12Device, q: &ID3D12CommandQueue, tess: bool) -> Res<bool> {
        let rs = racine(d, &[])?;
        let ps = compile(s!("ps3"), s!("ps_5_0"))?;
        let vs = compile(if tess { s!("vs4") } else { s!("vs3") }, s!("vs_5_0"))?;
        let gs = compile(s!("gs3"), s!("gs_5_0"))?;
        let hs = compile(s!("hs4"), s!("hs_5_0"))?;
        let ds = compile(s!("ds4"), s!("ds_5_0"))?;
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            VS: bytecode(&vs),
            PS: bytecode(&ps),
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
            ..Default::default()
        };
        if tess {
            desc.HS = bytecode(&hs);
            desc.DS = bytecode(&ds);
            desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_PATCH;
        } else {
            desc.GS = bytecode(&gs);
        }
        let (topologie, n) = if tess {
            (D3D_PRIMITIVE_TOPOLOGY_3_CONTROL_POINT_PATCHLIST, 3)
        } else {
            (D3D_PRIMITIVE_TOPOLOGY_POINTLIST, 4)
        };
        let r = Rendu {
            racine: &rs,
            desc,
            topologie,
        };
        // SAFETY : liste ouverte par `rendre`.
        let img = rendre(d, q, r, |_| (), |l| unsafe { l.DrawInstanced(n, 1, 0, 0) })?;
        let (mut verts, mut autres) = (0, 0);
        for y in 0..64 {
            for x in 0..64 {
                match img[y * 256 + x * 4..][..4] {
                    [0, 254..=255, 0, 254..=255] => verts += 1,
                    [0, 0, 0, 255] => (),
                    _ => autres += 1,
                }
            }
        }
        let attendu = if tess { 1980..=2112 } else { 256..=256 };
        Ok(juge(
            if tess { "tessellation" } else { "géométrie" },
            autres == 0 && attendu.contains(&verts),
            format!("{verts} pixels verts, {autres} autres"),
        ))
    }

    /// Mémoire de groupe, barrières, atomiques, fonctions mathématiques, bits, boucles et choix.
    fn calcul(d: &ID3D12Device, q: &ID3D12CommandQueue) -> Res<bool> {
        let reels: Vec<[f32; 4]> = (0..16)
            .map(|i| i as f32)
            .map(|i| [i * 1.25, i * 0.4 - 3.0, i * 0.25 - 2.0, i * 0.37])
            .collect();
        let (srv, cb) = (
            charge(d, &reels)?,
            charge(d, &[2.0f32.to_bits(), 0, 0, 0, 1000, 0, 0, 0])?,
        );
        let rs = racine(
            d,
            &[
                vue(D3D12_ROOT_PARAMETER_TYPE_CBV, 0),
                vue(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
                vue(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
                vue(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            ],
        )?;
        let cs = compile(s!("cs2"), s!("cs_5_0"))?;
        let e = |e: windows::core::Error| e.to_string();
        const T: u64 = 256 * 16;
        // SAFETY : descripteurs locaux valides, objets COM vivants jusqu'à la fin de l'exécution par le GPU.
        let v: Vec<u32> = unsafe {
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(rs.clone())),
                CS: bytecode(&cs),
                ..Default::default()
            };
            let pso: windows::core::Result<ID3D12PipelineState> =
                d.CreateComputePipelineState(&desc);
            ManuallyDrop::drop(&mut desc.pRootSignature);
            let pso = pso.map_err(|e| format!("pipeline : {e}"))?;
            let neuf = |t| {
                tampon(
                    d,
                    D3D12_HEAP_TYPE_DEFAULT,
                    t,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )
                .map_err(e)
            };
            let (res, ato) = (neuf(T)?, neuf(256)?);
            let retour = tampon(
                d,
                D3D12_HEAP_TYPE_READBACK,
                T + 256,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )
            .map_err(e)?;
            let alloc: ID3D12CommandAllocator = d
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(e)?;
            let l: ID3D12GraphicsCommandList = d
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso)
                .map_err(e)?;
            l.SetComputeRootSignature(&rs);
            l.SetComputeRootConstantBufferView(0, cb.GetGPUVirtualAddress());
            l.SetComputeRootShaderResourceView(1, srv.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(2, res.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(3, ato.GetGPUVirtualAddress());
            l.Dispatch(4, 1, 1);
            for r in [&res, &ato] {
                barriere(
                    &l,
                    r,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
            }
            l.CopyBufferRegion(&retour, 0, &res, 0, T);
            l.CopyBufferRegion(&retour, T, &ato, 0, 256);
            executer(d, q, &l)?;
            relire(&retour, (T as usize + 256) / 4)?
        };
        let mut faux = [0; 4];
        for i in 0..256u32 {
            let r = &v[i as usize * 4..][..4];
            let autre = (i & !63) | ((i + 1) & 63);
            let [x, y, z, w] = reels[i as usize & 15];
            let f = x.sqrt() * 2.0 + y.sin() + z.exp2() + (w * 1.5).fract() + (x + 1.0).sqrt();
            let bits =
                i.count_ones() | (31 - (i | 1).leading_zeros()) << 8 | i.reverse_bits() >> 24 << 16;
            let mut m = i as i32 - 100;
            for k in 0..(i & 7) as i32 {
                m = m * 3 - k;
            }
            match i % 5 {
                0 => m += 11,
                3 => m = -m,
                _ => m ^= 6,
            }
            faux[0] += u32::from(r[0] != autre * autre + 1000);
            faux[1] += u32::from(r[1] != bits ^ demi(x));
            faux[2] += u32::from((f32::from_bits(r[2]) - f).abs() > 0.002);
            faux[3] += u32::from(r[3] != ((m / 7) as u32).wrapping_add(i % 9));
        }
        let (somme, max) = (v[T as usize / 4], v[T as usize / 4 + 1]);
        Ok(juge(
            "calcul complet",
            faux == [0; 4] && somme == 255 * 128 && max == 255,
            format!("erreurs {faux:?} sur 256 (groupe, bits, réels, boucles), atomiques {somme} et {max}"),
        ))
    }

    /// Lectures de textures (`Load`, `SampleLevel` décalé, `Gather`, comparaison, dimensions) et texture inscriptible.
    fn textures(d: &ID3D12Device, q: &ID3D12CommandQueue) -> Res<bool> {
        let e = |e: windows::core::Error| e.to_string();
        let mut pixels = vec![[0u8; 4]; 64 * 4];
        let mut fonds = vec![0f32; 64 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                pixels[y * 64 + x] = [(x * 60) as u8, (y * 60) as u8, 204, 255];
                fonds[y * 64 + x] = if (x + y) % 2 == 0 { 0.75 } else { 0.25 };
            }
        }
        let envois = [charge(d, &pixels)?, charge(d, &fonds)?];
        let neuve = |format, drapeaux, etat| texture(d, 4, format, drapeaux, etat);
        let lues = [
            neuve(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?,
            neuve(
                DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?,
        ];
        let peinte = neuve(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let vues = tas(
            d,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        )?;
        let plages = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 2,
                ..Default::default()
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                OffsetInDescriptorsFromTableStart: 2,
                ..Default::default()
            },
        ];
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 2,
                    pDescriptorRanges: plages.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let rs = racine(d, &[vue(D3D12_ROOT_PARAMETER_TYPE_UAV, 1), table])?;
        let cs = compile(s!("cs3"), s!("cs_5_0"))?;
        const T: u64 = 1024;
        // SAFETY : descripteurs locaux valides, objets COM vivants jusqu'à la fin de l'exécution par le GPU.
        let v: Vec<u8> = unsafe {
            let pas =
                d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let mut h = vues.GetCPUDescriptorHandleForHeapStart();
            for t in &lues {
                d.CreateShaderResourceView(t, None, h);
                h.ptr += pas;
            }
            d.CreateUnorderedAccessView(&peinte, None, None, h);
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(rs.clone())),
                CS: bytecode(&cs),
                ..Default::default()
            };
            let pso: windows::core::Result<ID3D12PipelineState> =
                d.CreateComputePipelineState(&desc);
            ManuallyDrop::drop(&mut desc.pRootSignature);
            let pso = pso.map_err(|e| format!("pipeline : {e}"))?;
            let res = tampon(
                d,
                D3D12_HEAP_TYPE_DEFAULT,
                T,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )
            .map_err(e)?;
            let relu = |t| {
                tampon(
                    d,
                    D3D12_HEAP_TYPE_READBACK,
                    t,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )
                .map_err(e)
            };
            let (r1, r2) = (relu(T)?, relu(T)?);
            let alloc: ID3D12CommandAllocator = d
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(e)?;
            let l: ID3D12GraphicsCommandList = d
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso)
                .map_err(e)?;
            for ((t, b), f) in lues
                .iter()
                .zip(&envois)
                .zip([DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT])
            {
                copie(&l, t, b, 4, f, false);
                barriere(
                    &l,
                    t,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                );
            }
            l.SetDescriptorHeaps(&[Some(vues.clone())]);
            l.SetComputeRootSignature(&rs);
            l.SetComputeRootUnorderedAccessView(0, res.GetGPUVirtualAddress());
            l.SetComputeRootDescriptorTable(1, vues.GetGPUDescriptorHandleForHeapStart());
            l.Dispatch(1, 1, 1);
            for r in [&res, &peinte] {
                barriere(
                    &l,
                    r,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
            }
            l.CopyBufferRegion(&r1, 0, &res, 0, T);
            copie(&l, &peinte, &r2, 4, DXGI_FORMAT_R8G8B8A8_UNORM, true);
            executer(d, q, &l)?;
            let mut v = relire::<u8>(&r1, T as usize)?;
            v.extend(relire::<u8>(&r2, T as usize)?);
            v
        };
        let mot = |i: usize| u32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]]);
        let mut faux = [0; 5];
        for y in 0..4usize {
            for x in 0..4usize {
                let i = (y * 4 + x) * 32;
                faux[0] += u32::from(mot(i) != x as u32 * 60);
                faux[1] += u32::from(mot(i + 4) != (x as u32 + 1).min(3) * 60);
                faux[2] +=
                    u32::from(mot(i + 8) != u32::from((x + y) % 2 == 0) || mot(i + 12) != 441);
                // Ordre de Gather : bas gauche, bas droite, haut droite, haut gauche.
                let g = [0, 1, 2, 3].map(|k| mot(i + 16 + k * 4));
                faux[3] += u32::from(g != [120, 120, 60, 60]);
                let p = &v[T as usize + y * 256 + x * 4..][..4];
                faux[4] += u32::from(p != [(x * 85) as u8, (y * 85) as u8, 204, 255]);
            }
        }
        Ok(juge(
            "textures",
            faux == [0; 5],
            format!(
                "erreurs {faux:?} sur 16 (Load, SampleLevel, ombre et taille, Gather, écriture)"
            ),
        ))
    }

    /// Nombre à virgule flottante sur 16 bits (valeurs normales et zéro seulement).
    fn demi(x: f32) -> u32 {
        if x == 0.0 {
            return 0;
        }
        let b = x.to_bits();
        ((b >> 23) - 112) << 10 | (b >> 13) & 0x3ff
    }
}
