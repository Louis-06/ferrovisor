//! Sonde Direct3D 11 (étape 28q) : tessellation, geometry shaders et listes de commandes, dans les
//! cas qui faisaient échouer le moteur 3D (patchs incomplets, dessin direct puis indexé avec les mêmes
//! shaders, requête non fermée, listes nulles). Chaque essai dessine puis relit le pixel central.
//! Usage : `d3d11_lists.exe`. Code de retour : nombre d'essais ratés.

#[cfg(windows)]
fn main() {
    match imp::run() {
        Ok(n) => std::process::exit(n),
        Err(e) => {
            println!("ARRET : {e}");
            std::process::exit(100);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d11_lists ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::ffi::{c_void, CString};
    use std::time::{Duration, Instant};

    use windows::core::{Interface, PCSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    const HLSL: &str = r#"
struct P { float4 p : SV_Position; };
struct C { float4 p : POS; };
P vs(float4 p : POSITION) { P o; o.p = p; return o; }
C vsc(float4 p : POSITION) { C o; o.p = p; return o; }
float4 ps() : SV_Target { return float4(0, 1, 0, 1); }
struct K { float e[3] : SV_TessFactor; float i : SV_InsideTessFactor; };
K kc(InputPatch<C, 3> v) { K k; k.e[0] = k.e[1] = k.e[2] = 2; k.i = 2; return k; }
[domain("tri")] [partitioning("integer")] [outputtopology("triangle_cw")]
[outputcontrolpoints(3)] [patchconstantfunc("kc")]
C hs(InputPatch<C, 3> v, uint i : SV_OutputControlPointID) { return v[i]; }
[domain("tri")] P ds(K k, float3 b : SV_DomainLocation, const OutputPatch<C, 3> v) {
  P o; o.p = v[0].p * b.x + v[1].p * b.y + v[2].p * b.z; return o;
}
[maxvertexcount(3)] void gs(triangle C v[3], inout TriangleStream<P> s) {
  for (int i = 0; i < 3; i++) { P o; o.p = v[i].p; s.Append(o); }
}
"#;

    type R<T> = Result<T, String>;
    fn e<T>(quoi: &'static str) -> impl Fn(windows::core::Error) -> R<T> {
        move |x| Err(format!("{quoi} : {x}"))
    }

    fn compiler(entree: &str, profil: &str) -> R<ID3DBlob> {
        let (entree, profil) = (CString::new(entree).unwrap(), CString::new(profil).unwrap());
        let mut code = None;
        // SAFETY : source et noms valides pendant l'appel, pointeur de sortie valide.
        unsafe {
            D3DCompile(
                HLSL.as_ptr() as *const c_void,
                HLSL.len(),
                PCSTR::null(),
                None,
                None,
                PCSTR(entree.as_ptr() as *const u8),
                PCSTR(profil.as_ptr() as *const u8),
                0,
                0,
                &mut code,
                None,
            )
        }
        .or_else(e("D3DCompile"))?;
        code.ok_or_else(|| "D3DCompile sans résultat".into())
    }

    fn octets(b: &ID3DBlob) -> &[u8] {
        // SAFETY : le blob garde ses octets tant qu'il existe.
        unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
    }

    struct Banc {
        dev: ID3D11Device,
        ctx: ID3D11DeviceContext,
        cible: ID3D11Texture2D,
        vue: ID3D11RenderTargetView,
        relecture: ID3D11Texture2D,
        disposition: ID3D11InputLayout,
        vs: ID3D11VertexShader,
        vsc: ID3D11VertexShader,
        ps: ID3D11PixelShader,
        hs: ID3D11HullShader,
        ds: ID3D11DomainShader,
        gs: ID3D11GeometryShader,
        sommets: ID3D11Buffer,
        i16: ID3D11Buffer,
        i32: ID3D11Buffer,
        dynamique: ID3D11Buffer,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Simple,
        Tess,
        Geom,
    }

    impl Banc {
        fn nouveau() -> R<Self> {
            let (mut dev, mut ctx) = (None, None);
            // SAFETY : tous les pointeurs passés sont valides pendant les appels.
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
                .or_else(e("D3D11CreateDevice"))?;
                let dev: ID3D11Device = dev.ok_or("pas d'appareil")?;
                let mut td = D3D11_TEXTURE2D_DESC {
                    Width: 64,
                    Height: 64,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let (mut cible, mut relecture, mut vue) = (None, None, None);
                dev.CreateTexture2D(&td, None, Some(&mut cible))
                    .or_else(e("cible"))?;
                td.Usage = D3D11_USAGE_STAGING;
                td.BindFlags = 0;
                td.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                dev.CreateTexture2D(&td, None, Some(&mut relecture))
                    .or_else(e("relecture"))?;
                let cible: ID3D11Texture2D = cible.ok_or("cible")?;
                dev.CreateRenderTargetView(&cible, None, Some(&mut vue))
                    .or_else(e("vue"))?;
                let (b_vs, b_vsc) = (compiler("vs", "vs_5_0")?, compiler("vsc", "vs_5_0")?);
                let (mut vs, mut vsc, mut ps) = (None, None, None);
                let (mut hs, mut ds, mut gs) = (None, None, None);
                dev.CreateVertexShader(octets(&b_vs), None, Some(&mut vs))
                    .or_else(e("vs"))?;
                dev.CreateVertexShader(octets(&b_vsc), None, Some(&mut vsc))
                    .or_else(e("vsc"))?;
                dev.CreatePixelShader(octets(&compiler("ps", "ps_5_0")?), None, Some(&mut ps))
                    .or_else(e("ps"))?;
                dev.CreateHullShader(octets(&compiler("hs", "hs_5_0")?), None, Some(&mut hs))
                    .or_else(e("hs"))?;
                dev.CreateDomainShader(octets(&compiler("ds", "ds_5_0")?), None, Some(&mut ds))
                    .or_else(e("ds"))?;
                dev.CreateGeometryShader(octets(&compiler("gs", "gs_5_0")?), None, Some(&mut gs))
                    .or_else(e("gs"))?;
                let element = D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(c"POSITION".as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                };
                let mut disposition = None;
                dev.CreateInputLayout(&[element], octets(&b_vs), Some(&mut disposition))
                    .or_else(e("disposition"))?;
                let tampon =
                    |donnees: &[u8], lien: D3D11_BIND_FLAG, dynamique: bool| -> R<ID3D11Buffer> {
                        let d = D3D11_BUFFER_DESC {
                            ByteWidth: donnees.len() as u32,
                            Usage: if dynamique {
                                D3D11_USAGE_DYNAMIC
                            } else {
                                D3D11_USAGE_DEFAULT
                            },
                            BindFlags: lien.0 as u32,
                            CPUAccessFlags: if dynamique {
                                D3D11_CPU_ACCESS_WRITE.0 as u32
                            } else {
                                0
                            },
                            MiscFlags: 0,
                            StructureByteStride: 0,
                        };
                        let init = D3D11_SUBRESOURCE_DATA {
                            pSysMem: donnees.as_ptr() as *const c_void,
                            SysMemPitch: 0,
                            SysMemSlicePitch: 0,
                        };
                        let mut b = None;
                        dev.CreateBuffer(&d, Some(&init), Some(&mut b))
                            .or_else(e("tampon"))?;
                        b.ok_or_else(|| "tampon".into())
                    };
                // Sommets 0 à 2 : hors écran ; 3 à 5 : triangle couvrant tout l'écran.
                let s: [f32; 24] = [
                    5., 5., 0., 1., 6., 5., 0., 1., 5., 6., 0., 1., //
                    -1., 3., 0., 1., 3., -1., 0., 1., -1., -1., 0., 1.,
                ];
                let so: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
                let o16: Vec<u8> = [3u16, 4, 5, 0]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect();
                let o32: Vec<u8> = [3u32, 4, 5].iter().flat_map(|v| v.to_le_bytes()).collect();
                Ok(Self {
                    sommets: tampon(&so, D3D11_BIND_VERTEX_BUFFER, false)?,
                    i16: tampon(&o16, D3D11_BIND_INDEX_BUFFER, false)?,
                    i32: tampon(&o32, D3D11_BIND_INDEX_BUFFER, false)?,
                    dynamique: tampon(&[0u8; 256], D3D11_BIND_VERTEX_BUFFER, true)?,
                    ctx: ctx.ok_or("pas de contexte")?,
                    cible,
                    vue: vue.ok_or("vue")?,
                    relecture: relecture.ok_or("relecture")?,
                    disposition: disposition.ok_or("disposition")?,
                    vs: vs.ok_or("vs")?,
                    vsc: vsc.ok_or("vsc")?,
                    ps: ps.ok_or("ps")?,
                    hs: hs.ok_or("hs")?,
                    ds: ds.ok_or("ds")?,
                    gs: gs.ok_or("gs")?,
                    dev,
                })
            }
        }

        fn preparer(&self, c: &ID3D11DeviceContext, m: Mode) {
            let (pas, zero) = (16u32, 0u32);
            // SAFETY : objets COM valides, tableaux d'une seule entrée.
            unsafe {
                c.ClearState();
                c.ClearRenderTargetView(&self.vue, &[1.0, 0.0, 0.0, 1.0]);
                c.OMSetRenderTargets(Some(&[Some(self.vue.clone())]), None);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: 64.0,
                    Height: 64.0,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                c.IASetInputLayout(&self.disposition);
                c.IASetVertexBuffers(
                    0,
                    1,
                    Some(&Some(self.sommets.clone())),
                    Some(&pas),
                    Some(&zero),
                );
                c.IASetPrimitiveTopology(if m == Mode::Tess {
                    D3D11_PRIMITIVE_TOPOLOGY_3_CONTROL_POINT_PATCHLIST
                } else {
                    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST
                });
                c.VSSetShader(
                    if m == Mode::Simple {
                        &self.vs
                    } else {
                        &self.vsc
                    },
                    None,
                );
                c.PSSetShader(&self.ps, None);
                if m == Mode::Tess {
                    c.HSSetShader(&self.hs, None);
                    c.DSSetShader(&self.ds, None);
                }
                if m == Mode::Geom {
                    c.GSSetShader(&self.gs, None);
                }
            }
        }

        fn index(&self, c: &ID3D11DeviceContext, large: bool) {
            // SAFETY : tampons valides.
            unsafe {
                if large {
                    c.IASetIndexBuffer(&self.i32, DXGI_FORMAT_R32_UINT, 0);
                } else {
                    c.IASetIndexBuffer(&self.i16, DXGI_FORMAT_R16_UINT, 0);
                }
            }
        }

        /// Pixel central : `true` s'il est vert (dessiné), `false` s'il est rouge (fond).
        fn vert(&self) -> R<bool> {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY : textures de même taille ; lecture dans la zone mappée (64 lignes).
            unsafe {
                self.ctx.CopyResource(&self.relecture, &self.cible);
                self.ctx
                    .Map(&self.relecture, 0, D3D11_MAP_READ, 0, Some(&mut m))
                    .or_else(e("Map"))?;
                let p = (m.pData as *const u8).add(32 * m.RowPitch as usize + 32 * 4);
                let (r, v) = (*p, *p.add(1));
                self.ctx.Unmap(&self.relecture, 0);
                match (r, v) {
                    (255, 0) => Ok(false),
                    (0, 255) => Ok(true),
                    x => Err(format!("couleur inattendue {x:?}")),
                }
            }
        }

        fn differe(&self) -> R<ID3D11DeviceContext> {
            let mut c = None;
            // SAFETY : pointeur de sortie valide.
            unsafe { self.dev.CreateDeferredContext(0, Some(&mut c)) }
                .or_else(e("CreateDeferredContext"))?;
            c.ok_or_else(|| "pas de contexte différé".into())
        }

        fn requete(&self, q: D3D11_QUERY) -> R<ID3D11Query> {
            let mut r = None;
            let d = D3D11_QUERY_DESC {
                Query: q,
                MiscFlags: 0,
            };
            // SAFETY : descripteur et pointeur de sortie valides.
            unsafe { self.dev.CreateQuery(&d, Some(&mut r)) }.or_else(e("CreateQuery"))?;
            r.ok_or_else(|| "pas de requête".into())
        }
    }

    fn finir(c: &ID3D11DeviceContext) -> R<ID3D11CommandList> {
        let mut l = None;
        // SAFETY : pointeur de sortie valide.
        unsafe { c.FinishCommandList(false, Some(&mut l)) }.or_else(e("FinishCommandList"))?;
        l.ok_or_else(|| "pas de liste".into())
    }

    /// Attend une requête ; renvoie sa valeur.
    fn attendre(c: &ID3D11DeviceContext, q: &ID3D11Query) -> R<u64> {
        let debut = Instant::now();
        let mut v = 0u64;
        loop {
            // SAFETY : la requête n'écrit pas plus de 8 octets (événement : 4).
            unsafe {
                let n = q.GetDataSize();
                c.GetData(q, Some(&mut v as *mut u64 as *mut c_void), n.min(8), 0)
                    .or_else(e("GetData"))?;
            }
            // GetData renvoie S_FALSE (accepté par `Result`) tant que la valeur n'est pas prête.
            if v != 0 {
                return Ok(v);
            }
            if debut.elapsed() > Duration::from_secs(3) {
                return Err("requête jamais prête".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    type Essai = (&'static str, fn(&Banc) -> R<bool>);

    pub fn run() -> R<i32> {
        let b = Banc::nouveau()?;
        let essais: &[Essai] = &[
            ("dessin simple", |b| {
                b.preparer(&b.ctx, Mode::Simple);
                unsafe { b.ctx.Draw(3, 3) };
                b.vert()
            }),
            ("tessellation", |b| {
                b.preparer(&b.ctx, Mode::Tess);
                unsafe { b.ctx.Draw(3, 3) };
                b.vert()
            }),
            ("tessellation, patch incomplet", |b| {
                b.preparer(&b.ctx, Mode::Tess);
                unsafe {
                    b.ctx.Draw(2, 3);
                    b.ctx.DrawInstanced(1, 2, 3, 0);
                }
                Ok(!b.vert()?)
            }),
            ("tessellation, patch et demi", |b| {
                b.preparer(&b.ctx, Mode::Tess);
                unsafe { b.ctx.Draw(5, 3) };
                b.vert()
            }),
            ("tessellation, direct puis indexé", |b| {
                direct_puis_indexe(b, Mode::Tess)
            }),
            ("tessellation, index 16 puis 32 bits", |b| {
                index_16_puis_32(b, Mode::Tess)
            }),
            ("geometry shader", |b| {
                b.preparer(&b.ctx, Mode::Geom);
                unsafe { b.ctx.Draw(3, 3) };
                b.vert()
            }),
            ("geometry shader, direct puis indexé", |b| {
                direct_puis_indexe(b, Mode::Geom)
            }),
            ("geometry shader, index 16 puis 32 bits", |b| {
                index_16_puis_32(b, Mode::Geom)
            }),
            ("liste de commandes", |b| {
                let d = b.differe()?;
                b.preparer(&d, Mode::Simple);
                unsafe {
                    d.Draw(3, 3);
                    let l = finir(&d)?;
                    b.ctx.ExecuteCommandList(&l, false);
                }
                b.vert()
            }),
            ("liste, requête non fermée", |b| {
                let q = b.requete(D3D11_QUERY_OCCLUSION)?;
                let q2 = b.requete(D3D11_QUERY_OCCLUSION)?;
                let d = b.differe()?;
                b.preparer(&d, Mode::Simple);
                unsafe {
                    d.Begin(&q);
                    d.Begin(&q2);
                    d.Draw(3, 3);
                    let l = finir(&d)?;
                    b.ctx.ExecuteCommandList(&l, false);
                }
                b.vert()
            }),
            ("liste abandonnée", |b| {
                let d = b.differe()?;
                b.preparer(&d, Mode::Simple);
                unsafe {
                    d.Draw(3, 3);
                    let _ = d.FinishCommandList(false, None);
                }
                b.preparer(&d, Mode::Simple);
                unsafe {
                    d.Draw(3, 3);
                    let l = finir(&d)?;
                    b.ctx.ExecuteCommandList(&l, true);
                }
                b.vert()
            }),
            ("liste, événement après la copie", |b| {
                for i in 0..20 {
                    let q = b.requete(D3D11_QUERY_EVENT)?;
                    let d = b.differe()?;
                    b.preparer(&d, Mode::Simple);
                    unsafe {
                        for _ in 0..200 {
                            d.Draw(3, 3);
                        }
                        d.CopyResource(&b.relecture, &b.cible);
                        d.End(&q);
                        let l = finir(&d)?;
                        b.ctx.ExecuteCommandList(&l, false);
                        attendre(&b.ctx, &q)?;
                        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                        let r = b.ctx.Map(
                            &b.relecture,
                            0,
                            D3D11_MAP_READ,
                            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                            Some(&mut m),
                        );
                        if let Err(x) = r {
                            return Err(format!("tour {i} : événement prêt avant la copie ({x})"));
                        }
                        b.ctx.Unmap(&b.relecture, 0);
                    }
                }
                Ok(true)
            }),
            ("liste, tampon dynamique", |b| {
                let d = b.differe()?;
                b.preparer(&d, Mode::Simple);
                let c1: ID3D11DeviceContext1 = d.cast().or_else(e("contexte 1"))?;
                let boite = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: 16,
                    bottom: 1,
                    back: 1,
                };
                let zero = [0u8; 16];
                unsafe {
                    // Sans DISCARD avant : appel invalide, sans effet, qui ne doit rien arrêter.
                    c1.UpdateSubresource1(
                        &b.dynamique,
                        0,
                        Some(&boite),
                        zero.as_ptr() as *const c_void,
                        0,
                        0,
                        D3D11_COPY_NO_OVERWRITE.0 as u32,
                    );
                    d.Draw(3, 3);
                    let l = finir(&d)?;
                    b.ctx.ExecuteCommandList(&l, false);
                }
                b.vert()
            }),
            ("liste dans une liste", |b| {
                let (d, d2) = (b.differe()?, b.differe()?);
                b.preparer(&d, Mode::Simple);
                unsafe {
                    d.Draw(3, 3);
                    let l = finir(&d)?;
                    d2.ExecuteCommandList(&l, false);
                    let l2 = finir(&d2)?;
                    b.ctx.ExecuteCommandList(&l2, false);
                }
                b.vert()
            }),
        ];
        let mut rates = 0;
        for (nom, f) in essais {
            let r = f(&b);
            if !matches!(r, Ok(true)) {
                rates += 1;
            }
            match r {
                Ok(true) => println!("OK      {nom}"),
                Ok(false) => println!("ERREUR  {nom}"),
                Err(x) => println!("ERREUR  {nom} : {x}"),
            }
        }
        // SAFETY : appareil valide.
        if let Err(x) = unsafe { b.dev.GetDeviceRemovedReason() } {
            println!("ERREUR  carte perdue : {x}");
            rates += 1;
        }
        println!("{} essais, {rates} raté(s)", essais.len());
        Ok(rates)
    }

    fn direct_puis_indexe(b: &Banc, m: Mode) -> R<bool> {
        b.preparer(&b.ctx, m);
        b.index(&b.ctx, false);
        // SAFETY : tampons liés assez grands. Le premier dessin est hors écran.
        unsafe {
            b.ctx.Draw(3, 0);
            b.ctx.DrawIndexed(3, 0, 0);
        }
        b.vert()
    }

    fn index_16_puis_32(b: &Banc, m: Mode) -> R<bool> {
        b.preparer(&b.ctx, m);
        b.index(&b.ctx, false);
        // SAFETY : idem ; l'index 3 du tampon 16 bits vaut 0 (hors écran).
        unsafe {
            b.ctx.DrawIndexed(3, 1, -3);
            b.ctx.ClearRenderTargetView(&b.vue, &[1.0, 0.0, 0.0, 1.0]);
            b.index(&b.ctx, true);
            b.ctx.DrawIndexed(3, 0, 0);
        }
        b.vert()
    }
}
