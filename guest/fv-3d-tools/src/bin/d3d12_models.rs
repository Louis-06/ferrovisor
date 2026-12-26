//! Vérifie les modèles de shaders de Direct3D 12 avec des shaders de calcul compilés par DXC, le compilateur de Microsoft.
//! Usage : `d3d12_models.exe <dossier>`, qui contient des `nom.dxil` (sources : `guest/fv-3d-tools/shaders`).
//! Chaque fil d'un shader vérifie lui-même ses résultats et écrit `0x600D0000`. Code de retour 0 si tout est juste.

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d12_models ne fonctionne que sous Windows");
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
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };

    type Res<T> = Result<T, String>;
    /// Fils de chaque essai : quatre groupes de 64.
    const FILS: usize = 256;
    const JUSTE: u32 = 0x600D_0000;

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

    fn image(d: &ID3D12Device, cote: u32, niveaux: u16, uav: bool) -> Res<ID3D12Resource> {
        image_de(d, cote, niveaux, uav, DXGI_FORMAT_R8G8B8A8_UNORM, 1)
    }

    fn image_de(
        d: &ID3D12Device,
        cote: u32,
        niveaux: u16,
        uav: bool,
        format: DXGI_FORMAT,
        couches: u16,
    ) -> Res<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: cote as u64,
            Height: cote,
            DepthOrArraySize: couches,
            MipLevels: niveaux,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: if uav {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let etat = if uav {
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_STATE_COPY_DEST
        };
        ressource(d, D3D12_HEAP_TYPE_DEFAULT, &desc, etat)
    }

    struct Banc {
        d: ID3D12Device,
        q: ID3D12CommandQueue,
        alloc: ID3D12CommandAllocator,
        l: ID3D12GraphicsCommandList,
        cloture: ID3D12Fence,
        tour: u64,
        vues: ID3D12DescriptorHeap,
        echantillons: ID3D12DescriptorHeap,
        /// Ressources désignées par les tas : elles doivent vivre aussi longtemps qu'eux.
        _gardees: Vec<ID3D12Resource>,
    }

    impl Banc {
        /// Exécute la liste ouverte et attend la fin du GPU (20 s au plus).
        fn execute(&mut self) -> Res<()> {
            // SAFETY : objets COM valides ; la liste est fermée avant l'envoi.
            unsafe {
                ou("Close", self.l.Close())?;
                self.q
                    .ExecuteCommandLists(&[Some(self.l.cast().map_err(|e| e.to_string())?)]);
                self.tour += 1;
                ou("Signal", self.q.Signal(&self.cloture, self.tour))?;
                let t = std::time::Instant::now();
                while self.cloture.GetCompletedValue() < self.tour {
                    if t.elapsed().as_secs() > 20 {
                        return Err("clôture jamais signalée en 20 s".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                if self.cloture.GetCompletedValue() == u64::MAX {
                    return Err("périphérique perdu".into());
                }
                ou("Reset(allocateur)", self.alloc.Reset())?;
                ou("Reset(liste)", self.l.Reset(&self.alloc, None))
            }
        }

        fn barriere(
            &self,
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
                self.l.ResourceBarrier(&b);
                let t = &mut *b[0].Anonymous.Transition;
                ManuallyDrop::drop(&mut t.pResource);
            }
        }

        fn nouveau() -> Res<Self> {
            let mut d: Option<ID3D12Device> = None;
            // SAFETY : sorties valides ; chaque descripteur créé reste dans les bornes de son tas (12 vues, 2 échantillonneurs).
            unsafe {
                ou(
                    "D3D12CreateDevice",
                    D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut d),
                )?;
                let d = d.ok_or("périphérique vide")?;
                let mut m = D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: D3D_SHADER_MODEL_6_6,
                };
                ou(
                    "CheckFeatureSupport",
                    d.CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut m).cast(),
                        std::mem::size_of_val(&m) as u32,
                    ),
                )?;
                println!(
                    "modèle de shaders annoncé : {}.{}",
                    m.HighestShaderModel.0 >> 4,
                    m.HighestShaderModel.0 & 15
                );
                let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
                let _ = d.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS,
                    (&raw mut o).cast(),
                    std::mem::size_of_val(&o) as u32,
                );
                println!(
                    "niveau de liaison des ressources : {}",
                    o.ResourceBindingTier.0
                );
                let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
                let _ = d.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS9,
                    (&raw mut o).cast(),
                    std::mem::size_of_val(&o) as u32,
                );
                println!(
                    "atomiques 64 bits sur les ressources typées : {}",
                    o.AtomicInt64OnTypedResourceSupported.as_bool()
                );
                let q: ID3D12CommandQueue = ou(
                    "CreateCommandQueue",
                    d.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()),
                )?;
                let alloc: ID3D12CommandAllocator = ou(
                    "CreateCommandAllocator",
                    d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT),
                )?;
                let l: ID3D12GraphicsCommandList = ou(
                    "CreateCommandList",
                    d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None),
                )?;
                let cloture = ou("CreateFence", d.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
                let tas = |genre, n| {
                    let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: genre,
                        NumDescriptors: n,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    };
                    ou::<ID3D12DescriptorHeap>(
                        "CreateDescriptorHeap",
                        d.CreateDescriptorHeap(&desc),
                    )
                };
                let vues = tas(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 12)?;
                let echantillons = tas(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, 2)?;

                let brut = charge(&d, &mots((0..64).map(|i| i * 7 + 1)))?;
                let autre = charge(&d, &mots((0..64).map(|i| i * 7 + 1001)))?;
                let structures = charge(
                    &d,
                    &mots((0..16u32).flat_map(|i| [i, (i as f32 * 0.5).to_bits(), 0, 42])),
                )?;
                let constantes = charge(&d, &mots(1..=8))?;
                let ecrit = tampon(&d, D3D12_HEAP_TYPE_DEFAULT, 1024, true)?;
                let lue = image(&d, 4, 1, false)?;
                let niveaux = image(&d, 4, 2, false)?;
                let peinte = image(&d, 4, 1, true)?;
                // Une rangée de texture occupe 256 octets dans un tampon de copie.
                let mut pixels = vec![0u8; 256 * 8];
                for y in 0..4 {
                    for x in 0..4 {
                        pixels[y * 256 + x * 4..][..4].copy_from_slice(&[x as u8, y as u8, 0, 255]);
                    }
                }
                for y in 0..2 {
                    for x in 0..2 {
                        pixels[(4 + y) * 256 + x * 4..][..4].copy_from_slice(&[0, 0, 50, 255]);
                    }
                }
                let source = charge(&d, &pixels)?;
                let depart =
                    d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                let debut = vues.GetCPUDescriptorHandleForHeapStart().ptr;
                let place = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: debut + (i * depart) as usize,
                };
                let srv_tampon = |r: &ID3D12Resource, i, format: DXGI_FORMAT, n, pas, drapeaux| {
                    let v = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: 0,
                                NumElements: n,
                                StructureByteStride: pas,
                                Flags: drapeaux,
                            },
                        },
                    };
                    d.CreateShaderResourceView(r, Some(&v), place(i));
                };
                srv_tampon(
                    &brut,
                    0,
                    DXGI_FORMAT_R32_TYPELESS,
                    64,
                    0,
                    D3D12_BUFFER_SRV_FLAG_RAW,
                );
                srv_tampon(
                    &structures,
                    1,
                    DXGI_FORMAT_UNKNOWN,
                    16,
                    16,
                    D3D12_BUFFER_SRV_FLAG_NONE,
                );
                srv_tampon(
                    &autre,
                    6,
                    DXGI_FORMAT_R32_TYPELESS,
                    64,
                    0,
                    D3D12_BUFFER_SRV_FLAG_RAW,
                );
                let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                    BufferLocation: constantes.GetGPUVirtualAddress(),
                    SizeInBytes: 256,
                };
                d.CreateConstantBufferView(Some(&cbv), place(2));
                d.CreateShaderResourceView(&lue, None, place(3));
                d.CreateShaderResourceView(&niveaux, None, place(7));
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            NumElements: 256,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                d.CreateUnorderedAccessView(&ecrit, None, Some(&uav), place(4));
                d.CreateUnorderedAccessView(&peinte, None, None, place(5));
                // Mots de 64 bits : Direct3D 12 les range dans le format R32G32_UINT.
                let doubles = image_de(&d, 8, 1, true, DXGI_FORMAT_R32G32_UINT, 1)?;
                let couches = image_de(&d, 8, 1, true, DXGI_FORMAT_R32G32_UINT, 2)?;
                let typee = tampon(&d, D3D12_HEAP_TYPE_DEFAULT, 1024, true)?;
                d.CreateUnorderedAccessView(&doubles, None, None, place(8));
                d.CreateUnorderedAccessView(&couches, None, None, place(9));
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32G32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            NumElements: 128,
                            ..Default::default()
                        },
                    },
                };
                d.CreateUnorderedAccessView(&typee, None, Some(&uav), place(10));
                let pas =
                    d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize;
                for (i, mode) in [
                    D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                ]
                .into_iter()
                .enumerate()
                {
                    let s = D3D12_SAMPLER_DESC {
                        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                        AddressU: mode,
                        AddressV: mode,
                        AddressW: mode,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    };
                    let h = D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: echantillons.GetCPUDescriptorHandleForHeapStart().ptr + i * pas,
                    };
                    d.CreateSampler(&s, h);
                }
                let mut banc = Self {
                    d,
                    q,
                    alloc,
                    l,
                    cloture,
                    tour: 0,
                    vues,
                    echantillons,
                    _gardees: Vec::new(),
                };
                for (cible, niveau, decalage, cote) in
                    [(&lue, 0, 0, 4), (&niveaux, 0, 0, 4), (&niveaux, 1, 1024, 2)]
                {
                    let vers = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(cible.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: niveau,
                        },
                    };
                    let de = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(source.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: decalage,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                    Width: cote,
                                    Height: cote,
                                    Depth: 1,
                                    RowPitch: 256,
                                },
                            },
                        },
                    };
                    banc.l.CopyTextureRegion(&vers, 0, 0, 0, &de, None);
                    drop(ManuallyDrop::into_inner(vers.pResource));
                    drop(ManuallyDrop::into_inner(de.pResource));
                }
                let lisible = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
                banc.barriere(&lue, D3D12_RESOURCE_STATE_COPY_DEST, lisible);
                banc.barriere(&niveaux, D3D12_RESOURCE_STATE_COPY_DEST, lisible);
                banc.execute()?;
                banc._gardees = vec![
                    brut, autre, structures, constantes, ecrit, lue, niveaux, peinte, doubles,
                    couches, typee,
                ];
                Ok(banc)
            }
        }

        fn essai(&mut self, nom: &str, code: &[u8]) -> Res<(usize, u32)> {
            let taille = 4096;
            // SAFETY : objets COM valides ; le bytecode vit pendant les créations ; relecture de FILS mots dans un tampon de
            // `taille` octets.
            unsafe {
                let racine: ID3D12RootSignature =
                    ou("CreateRootSignature", self.d.CreateRootSignature(0, code))?;
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(racine.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                };
                let pso = self
                    .d
                    .CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                drop(ManuallyDrop::into_inner(desc.pRootSignature));
                let pso = ou("CreateComputePipelineState", pso)?;
                let uav = tampon(&self.d, D3D12_HEAP_TYPE_DEFAULT, taille, true)?;
                let retour = tampon(&self.d, D3D12_HEAP_TYPE_READBACK, taille, false)?;
                self.l.SetDescriptorHeaps(&[
                    Some(self.vues.clone()),
                    Some(self.echantillons.clone()),
                ]);
                self.l.SetPipelineState(&pso);
                self.l.SetComputeRootSignature(&racine);
                self.l
                    .SetComputeRootUnorderedAccessView(0, uav.GetGPUVirtualAddress());
                if nom.starts_with("atomiques64") {
                    let pas = self
                        .d
                        .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                    let table = D3D12_GPU_DESCRIPTOR_HANDLE {
                        ptr: self.vues.GetGPUDescriptorHandleForHeapStart().ptr
                            + u64::from(8 * pas),
                    };
                    self.l.SetComputeRootDescriptorTable(1, table);
                }
                self.l.Dispatch(4, 1, 1);
                self.barriere(
                    &uav,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                self.l.CopyBufferRegion(&retour, 0, &uav, 0, taille);
                self.execute()?;
                let mut p = std::ptr::null_mut();
                ou("Map", retour.Map(0, None, Some(&mut p)))?;
                let v = std::slice::from_raw_parts(p.cast::<u32>(), FILS).to_vec();
                retour.Unmap(0, None);
                let justes = v.iter().filter(|x| **x == JUSTE).count();
                let fautes = v.iter().fold(0, |a, x| {
                    a | if x >> 16 == JUSTE >> 16 {
                        x & 0xffff
                    } else {
                        1 << 31
                    }
                });
                Ok((justes, fautes))
            }
        }
    }

    pub fn tout(dossier: &Path) -> Res<bool> {
        let mut banc = Banc::nouveau()?;
        let mut noms: Vec<_> = std::fs::read_dir(dossier)
            .map_err(|e| format!("{} : {e}", dossier.display()))?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "dxil"))
            // Shaders de maillage : essayés par `d3d12_mesh`.
            .filter(|p| {
                !p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("mesh_"))
            })
            .collect();
        noms.sort();
        if noms.is_empty() {
            return Err("aucun fichier .dxil".into());
        }
        let mut bon = true;
        for p in noms {
            let nom = p
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let code = std::fs::read(&p).map_err(|e| e.to_string())?;
            let ok = match banc.essai(&nom, &code) {
                Ok((n, 0)) if n == FILS => {
                    println!("{nom} : OK");
                    true
                }
                Ok((n, f)) => {
                    println!(
                        "{nom} : ECHEC, {n}/{FILS} fils justes, vérifications fausses 0x{f:08x}"
                    );
                    false
                }
                Err(e) => {
                    println!("{nom} : ECHEC, {e}");
                    false
                }
            };
            bon &= ok;
        }
        Ok(bon)
    }
}
