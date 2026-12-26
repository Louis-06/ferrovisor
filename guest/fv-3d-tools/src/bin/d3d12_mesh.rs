//! Vérifie les shaders de maillage de Direct3D 12 (mesh et amplification) : dessins directs et indirects relus pixel par pixel.
//! Usage : `d3d12_mesh.exe <dossier>`, qui contient `mesh_<entrée>.dxil` (source : `guest/fv-3d-tools/shaders/mesh.hlsl`).

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d12_mesh ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let dossier = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    match imp::tout(std::path::Path::new(&dossier)) {
        Ok(true) => println!("RESULTAT : OK"),
        Ok(false) => {
            println!("RESULTAT : ECHEC");
            std::process::exit(1);
        }
        Err(e) => {
            println!("ECHEC : {e}");
            std::process::exit(2);
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::mem::ManuallyDrop;
    use std::path::Path;

    use windows::core::Interface;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    type Res<T> = Result<T, String>;
    /// Côté de l'image, en pixels, et nombre de cases par côté.
    const COTE: usize = 64;
    const CASES: usize = 4;
    const CASE: usize = COTE / CASES;
    /// Octets d'une rangée dans le tampon relu.
    const RANGEE: usize = 256;
    /// Couleur du fond : aucune case n'a cette valeur.
    const FOND: [u8; 4] = [255, 0, 255, 0];

    fn ou<T>(nom: &str, r: windows::core::Result<T>) -> Res<T> {
        r.map_err(|e| format!("{nom} = 0x{:08x}", e.code().0 as u32))
    }

    fn ressource(
        d: &ID3D12Device,
        tas: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        etat: D3D12_RESOURCE_STATES,
    ) -> Res<ID3D12Resource> {
        let hp = D3D12_HEAP_PROPERTIES {
            Type: tas,
            ..Default::default()
        };
        let mut r = None;
        // SAFETY : descripteurs et sortie valides.
        unsafe {
            ou(
                "CreateCommittedResource",
                d.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, desc, etat, None, &mut r),
            )?
        };
        r.ok_or("ressource vide".into())
    }

    fn tampon(
        d: &ID3D12Device,
        tas: D3D12_HEAP_TYPE,
        taille: u64,
        uav: bool,
    ) -> Res<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: taille,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if uav {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let etat = match tas {
            D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
            _ => D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        };
        ressource(d, tas, &desc, etat)
    }

    fn charge(d: &ID3D12Device, v: &[u8]) -> Res<ID3D12Resource> {
        let r = tampon(
            d,
            D3D12_HEAP_TYPE_UPLOAD,
            v.len().next_multiple_of(256) as u64,
            false,
        )?;
        let mut p = std::ptr::null_mut();
        // SAFETY : tampon d'au moins `v.len()` octets, mappé le temps de la copie.
        unsafe {
            ou("Map", r.Map(0, None, Some(&mut p)))?;
            std::ptr::copy_nonoverlapping(v.as_ptr(), p.cast(), v.len());
            r.Unmap(0, None);
        }
        Ok(r)
    }

    fn mots(v: impl IntoIterator<Item = u32>) -> Vec<u8> {
        v.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    fn barriere(
        l: &ID3D12GraphicsCommandList6,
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

    /// Un sous-objet d'une description de pipeline : aligné comme un pointeur.
    #[repr(C, align(8))]
    struct Sous<T> {
        genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE,
        v: T,
    }

    #[repr(C)]
    struct Flux {
        racine: Sous<ManuallyDrop<Option<ID3D12RootSignature>>>,
        amplification: Sous<D3D12_SHADER_BYTECODE>,
        maillage: Sous<D3D12_SHADER_BYTECODE>,
        pixel: Sous<D3D12_SHADER_BYTECODE>,
        trame: Sous<D3D12_RASTERIZER_DESC>,
        profondeur: Sous<D3D12_DEPTH_STENCIL_DESC>,
        cibles: Sous<D3D12_RT_FORMAT_ARRAY>,
    }

    fn code(v: &[u8]) -> D3D12_SHADER_BYTECODE {
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: if v.is_empty() {
                std::ptr::null()
            } else {
                v.as_ptr().cast()
            },
            BytecodeLength: v.len(),
        }
    }

    fn pipeline(
        d: &ID3D12Device2,
        racine: &ID3D12RootSignature,
        amplification: &[u8],
        maillage: &[u8],
        pixel: &[u8],
    ) -> Res<ID3D12PipelineState> {
        let mut cibles = D3D12_RT_FORMAT_ARRAY {
            NumRenderTargets: 1,
            ..Default::default()
        };
        cibles.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut flux = Flux {
            racine: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                v: ManuallyDrop::new(Some(racine.clone())),
            },
            amplification: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS,
                v: code(amplification),
            },
            maillage: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
                v: code(maillage),
            },
            pixel: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS,
                v: code(pixel),
            },
            trame: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                v: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
            },
            profondeur: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
                v: D3D12_DEPTH_STENCIL_DESC::default(),
            },
            cibles: Sous {
                genre: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                v: cibles,
            },
        };
        let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: std::mem::size_of::<Flux>(),
            pPipelineStateSubobjectStream: (&raw mut flux).cast(),
        };
        // SAFETY : flux et shaders vivants pendant l'appel ; la référence prise par `clone` est rendue ensuite.
        unsafe {
            let r = d.CreatePipelineState(&desc);
            ManuallyDrop::drop(&mut flux.racine.v);
            ou("CreatePipelineState", r)
        }
    }

    /// Couleur attendue d'une case à la position (u, v) ; `None` : le fond.
    type Attendu = fn(couche: usize, n: usize, u: f32, v: f32) -> Option<[f32; 4]>;

    fn avec_amplification(couche: usize, n: usize, u: f32, v: f32) -> Option<[f32; 4]> {
        (couche == 0 && n != 5).then_some([(u + v > 1.0) as u8 as f32, 0.4, n as f32 / 255.0, 1.0])
    }

    fn sans_amplification(couche: usize, n: usize, u: f32, v: f32) -> Option<[f32; 4]> {
        let v = if n & 1 == 1 { v * 0.5 } else { 1.0 - v };
        (couche == n / 8 && n != 6 && (n != 3 || u < 0.5)).then_some([
            n as f32 / 16.0,
            n as f32 / 255.0,
            u,
            v,
        ])
    }

    fn indirect(couche: usize, n: usize, u: f32, v: f32) -> Option<[f32; 4]> {
        let teinte = if n < 8 { 0.2 } else { 0.6 };
        avec_amplification(couche, n, u, v).map(|c| [c[0], teinte, c[2], c[3]])
    }

    /// Compare les deux couches ; les pixels à cheval sur la diagonale d'une case ne comptent pas.
    fn compare(nom: &str, px: &[u8], attendu: Attendu) -> bool {
        let (mut faux, mut vus) = (0, 0);
        for (i, _) in px.iter().enumerate().step_by(4) {
            let (x, reste) = ((i % RANGEE) / 4, i / RANGEE);
            let (y, couche) = (reste % COTE, reste / COTE);
            let u = ((x % CASE) as f32 + 0.5) / CASE as f32;
            let v = ((y % CASE) as f32 + 0.5) / CASE as f32;
            if (u + v - 1.0).abs() < 0.1 {
                continue;
            }
            vus += 1;
            let n = y / CASE * CASES + x / CASE;
            let voulu =
                attendu(couche, n, u, v).map_or(FOND, |c| c.map(|c| (c * 255.0).round() as u8));
            let lu = &px[i..i + 4];
            if lu.iter().zip(voulu).any(|(a, b)| a.abs_diff(b) > 1) {
                faux += 1;
                if faux <= 4 {
                    println!("  couche {couche} case {n} ({x},{y}) : lu {lu:?}, attendu {voulu:?}");
                }
            }
        }
        println!("{nom} : {}/{vus} pixels justes", vus - faux);
        faux == 0
    }

    struct Dessin<'a> {
        nom: &'a str,
        pipeline: ID3D12PipelineState,
        groupes: [u32; 3],
        indirect: bool,
        attendu: Attendu,
    }

    pub fn tout(dossier: &Path) -> Res<bool> {
        let lit = |entree: &str| {
            let f = dossier.join(format!("mesh_{entree}.dxil"));
            std::fs::read(&f).map_err(|e| format!("{} : {e}", f.display()))
        };
        let (amplification, maillage, pixel) = (lit("as_main")?, lit("ms_main")?, lit("ps_main")?);
        let (seul, pixel_seul) = (lit("ms_seul")?, lit("ps_seul")?);
        let mut d: Option<ID3D12Device2> = None;
        // SAFETY : objets COM valides et gardés jusqu'à la fin du GPU, tailles et décalages dans les bornes des ressources.
        unsafe {
            ou(
                "D3D12CreateDevice",
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut d),
            )?;
            let d2 = d.ok_or("périphérique vide")?;
            let d: ID3D12Device = ou("ID3D12Device", d2.cast())?;
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            ou(
                "CheckFeatureSupport",
                d.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS7,
                    (&raw mut o).cast(),
                    std::mem::size_of_val(&o) as u32,
                ),
            )?;
            println!("niveau des shaders de maillage : {}", o.MeshShaderTier.0);
            if o.MeshShaderTier.0 == 0 {
                return Err("shaders de maillage non annoncés".into());
            }
            let q: ID3D12CommandQueue = ou(
                "CreateCommandQueue",
                d.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()),
            )?;
            let alloc: ID3D12CommandAllocator = ou(
                "CreateCommandAllocator",
                d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT),
            )?;
            let l: ID3D12GraphicsCommandList6 = ou(
                "CreateCommandList",
                d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None),
            )?;
            let cloture: ID3D12Fence = ou("CreateFence", d.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
            let racine: ID3D12RootSignature =
                ou("CreateRootSignature", d.CreateRootSignature(0, &maillage))?;

            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: COTE as u64,
                Height: COTE as u32,
                DepthOrArraySize: 2,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let cible = ressource(
                &d,
                D3D12_HEAP_TYPE_DEFAULT,
                &desc,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )?;
            let relu = tampon(
                &d,
                D3D12_HEAP_TYPE_READBACK,
                (RANGEE * COTE * 2) as u64,
                false,
            )?;
            let couleurs = charge(
                &d,
                &mots((0..16u32).flat_map(|n| [n as f32 / 16.0, 0.0, 0.0, 0.5].map(f32::to_bits))),
            )?;
            // Trois commandes (teinte, base, groupes) dont le compteur n'autorise que les deux premières.
            let commandes = charge(
                &d,
                &mots(
                    [(0.2f32, 0, 2), (0.6, 8, 2), (1.0, 0, 4)]
                        .into_iter()
                        .flat_map(|(t, base, g)| [t.to_bits(), base, g, 1, 1]),
                ),
            )?;
            let compteur = charge(&d, &mots([2]))?;
            let vues: ID3D12DescriptorHeap = ou(
                "CreateDescriptorHeap",
                d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                }),
            )?;
            let vue = vues.GetCPUDescriptorHandleForHeapStart();
            d.CreateRenderTargetView(
                &cible,
                Some(&D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2DArray: D3D12_TEX2D_ARRAY_RTV {
                            ArraySize: 2,
                            ..Default::default()
                        },
                    },
                }),
                vue,
            );
            let arguments = [
                D3D12_INDIRECT_ARGUMENT_DESC {
                    Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                    Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                        Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                            RootParameterIndex: 0,
                            DestOffsetIn32BitValues: 1,
                            Num32BitValuesToSet: 2,
                        },
                    },
                },
                D3D12_INDIRECT_ARGUMENT_DESC {
                    Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
                    ..Default::default()
                },
            ];
            let mut signature: Option<ID3D12CommandSignature> = None;
            ou(
                "CreateCommandSignature",
                d.CreateCommandSignature(
                    &D3D12_COMMAND_SIGNATURE_DESC {
                        ByteStride: 20,
                        NumArgumentDescs: 2,
                        pArgumentDescs: arguments.as_ptr(),
                        NodeMask: 0,
                    },
                    &racine,
                    &mut signature,
                ),
            )?;
            let signature = signature.ok_or("signature vide")?;

            let double = pipeline(&d2, &racine, &amplification, &maillage, &pixel)?;
            let dessins = [
                Dessin {
                    nom: "maillage et amplification",
                    pipeline: double.clone(),
                    groupes: [4, 1, 1],
                    indirect: false,
                    attendu: avec_amplification,
                },
                Dessin {
                    nom: "maillage seul",
                    pipeline: pipeline(&d2, &racine, &[], &seul, &pixel_seul)?,
                    groupes: [4, 4, 1],
                    indirect: false,
                    attendu: sans_amplification,
                },
                Dessin {
                    nom: "dessin indirect",
                    pipeline: double,
                    groupes: [0; 3],
                    indirect: true,
                    attendu: indirect,
                },
            ];
            let mut juste = true;
            for (tour, e) in dessins.iter().enumerate() {
                barriere(
                    &l,
                    &cible,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                l.ClearRenderTargetView(vue, &FOND.map(|c| c as f32 / 255.0), None);
                l.OMSetRenderTargets(1, Some(&vue), false, None);
                l.RSSetViewports(&[D3D12_VIEWPORT {
                    Width: COTE as f32,
                    Height: COTE as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]);
                l.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: COTE as i32,
                    bottom: COTE as i32,
                }]);
                l.SetGraphicsRootSignature(&racine);
                l.SetPipelineState(&e.pipeline);
                let constantes = [CASES as u32, 0.4f32.to_bits(), 0, 0];
                l.SetGraphicsRoot32BitConstants(0, 4, constantes.as_ptr().cast(), 0);
                l.SetGraphicsRootShaderResourceView(1, couleurs.GetGPUVirtualAddress());
                if e.indirect {
                    l.ExecuteIndirect(&signature, 3, &commandes, 0, &compteur, 0);
                } else {
                    l.DispatchMesh(e.groupes[0], e.groupes[1], e.groupes[2]);
                }
                barriere(
                    &l,
                    &cible,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                for couche in 0..2 {
                    let mut vers = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(relu.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: couche as u64 * (RANGEE * COTE) as u64,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                    Width: COTE as u32,
                                    Height: COTE as u32,
                                    Depth: 1,
                                    RowPitch: RANGEE as u32,
                                },
                            },
                        },
                    };
                    let mut de = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(cible.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: couche,
                        },
                    };
                    l.CopyTextureRegion(&vers, 0, 0, 0, &de, None);
                    ManuallyDrop::drop(&mut vers.pResource);
                    ManuallyDrop::drop(&mut de.pResource);
                }
                ou("Close", l.Close())?;
                q.ExecuteCommandLists(&[Some(ou("ID3D12CommandList", l.cast())?)]);
                let but = tour as u64 + 1;
                ou("Signal", q.Signal(&cloture, but))?;
                let t = std::time::Instant::now();
                while cloture.GetCompletedValue() < but {
                    if t.elapsed().as_secs() > 20 {
                        return Err("clôture jamais signalée en 20 s".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                if cloture.GetCompletedValue() == u64::MAX {
                    return Err("périphérique perdu".into());
                }
                ou("Reset(allocateur)", alloc.Reset())?;
                ou("Reset(liste)", l.Reset(&alloc, None))?;
                let mut p = std::ptr::null_mut();
                ou("Map", relu.Map(0, None, Some(&mut p)))?;
                let px = std::slice::from_raw_parts(p.cast::<u8>(), RANGEE * COTE * 2);
                juste &= compare(e.nom, px, e.attendu);
                relu.Unmap(0, None);
            }
            Ok(juste)
        }
    }
}
