//! Sonde de fermeture Direct3D 11 (étape 28k) : dessine avec des pipelines tout neufs puis détruit aussitôt le
//! périphérique, sans attendre le GPU, comme un programme qui se ferme en plein travail. Le moteur 3D du Mac ne doit
//! pas s'arrêter : chaque tour recrée un périphérique dans le même programme, et le dernier relit un pixel.
//! Usage : `d3d11_close.exe [tours]`. Code de retour 0 si le dernier rendu est exact.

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
    eprintln!("d3d11_close ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use windows::core::{s, PCSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    };
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    type Res<T> = Result<T, String>;
    /// Nombre de pipelines différents par tour.
    const VARIANTES: usize = 24;

    fn compile(source: &str, cible: PCSTR) -> Res<Vec<u8>> {
        let mut code: Option<ID3DBlob> = None;
        // SAFETY : source et pointeur de sortie valides pour l'appel ; le code est copié avant libération.
        unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                None,
                None,
                None,
                s!("main"),
                cible,
                0,
                0,
                &mut code,
                None,
            )
            .map_err(|e| format!("D3DCompile : {e}"))?;
            let c = code.ok_or("shader absent")?;
            Ok(std::slice::from_raw_parts(c.GetBufferPointer().cast(), c.GetBufferSize()).to_vec())
        }
    }

    pub fn run() -> Res<()> {
        let tours: usize = std::env::args()
            .nth(1)
            .and_then(|a| a.parse().ok())
            .unwrap_or(30);
        let vs = compile(
            "float4 main(uint i : SV_VertexID) : SV_Position { return float4(i == 2 ? 3 : -1, i == 1 ? 3 : -1, 0, 1); }",
            s!("vs_5_0"),
        )?;
        for tour in 0..tours {
            // Shaders différents à chaque tour : le Mac doit vraiment les compiler, l'encodage prend du retard.
            let ps = (0..VARIANTES)
                .map(|v| {
                    let k = tour * VARIANTES + v;
                    let src = format!(
                        "float4 main(float4 p : SV_Position) : SV_Target {{ float a = 0; for (int i = 0; i < {}; i++) a += sin(p.x * {k} + i); return float4(a * 0.00001, 1, 0, 1); }}",
                        20 + v
                    );
                    compile(&src, s!("ps_5_0"))
                })
                .collect::<Res<Vec<_>>>()?;
            let pixel =
                dessiner(&vs, &ps, tour + 1 == tours).map_err(|e| format!("tour {tour} : {e}"))?;
            if let Some(p) = pixel {
                println!("{tours} fermetures ; pixel {p:?}");
                if p[1] != 255 || p[0] > 1 || p[3] != 255 {
                    return Err("dernier rendu faux".into());
                }
                println!("fermeture -> OK");
            }
        }
        Ok(())
    }

    fn dessiner(vs: &[u8], ps: &[Vec<u8>], relire: bool) -> Res<Option<[u8; 4]>> {
        let e = |e: windows::core::Error| e.to_string();
        let (mut dev, mut ctx) = (None, None);
        // SAFETY : descripteurs et sorties valides ; objets COM vivants jusqu'à la fin de la fonction.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .map_err(e)?;
            let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (
                dev.ok_or("périphérique absent")?,
                ctx.ok_or("contexte absent")?,
            );
            let mut td = D3D11_TEXTURE2D_DESC {
                Width: 256,
                Height: 256,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let (mut rt, mut rtv, mut v) = (None, None, None);
            dev.CreateTexture2D(&td, None, Some(&mut rt)).map_err(e)?;
            let rt = rt.ok_or("texture absente")?;
            dev.CreateRenderTargetView(&rt, None, Some(&mut rtv))
                .map_err(e)?;
            dev.CreateVertexShader(vs, None, Some(&mut v)).map_err(e)?;
            ctx.OMSetRenderTargets(Some(&[rtv]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: 256.0,
                Height: 256.0,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(v.as_ref(), None);
            for code in ps {
                let mut p = None;
                dev.CreatePixelShader(code, None, Some(&mut p)).map_err(e)?;
                ctx.PSSetShader(p.as_ref(), None);
                ctx.Draw(3, 0);
                ctx.Flush();
            }
            if !relire {
                return Ok(None);
            }
            td.Usage = D3D11_USAGE_STAGING;
            td.BindFlags = 0;
            td.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut st = None;
            dev.CreateTexture2D(&td, None, Some(&mut st)).map_err(e)?;
            let st = st.ok_or("texture de relecture absente")?;
            ctx.CopyResource(&st, &rt);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(e)?;
            Ok(Some(*m.pData.cast::<[u8; 4]>()))
        }
    }
}
