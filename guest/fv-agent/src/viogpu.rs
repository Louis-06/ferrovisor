//! Dialogue avec le pilote d'affichage viogpudo (virtio-win) par `D3DKMTEscape`, comme le font
//! `viogpuap.exe` et `viogpures.exe` du dépôt virtio-win/kvm-guest-drivers-windows
//! (`viogpu/shared/viogpum.h`, `viogpu/viogpures/GpuAdapter.cpp`).
//!
//! Le pilote garde un « mode personnalisé » (taille libre, `FlexResolution = 1`). L'escape
//! `VIOGPU_SET_CUSTOM_RESOLUTION` le règle (et le mémorise dans le registre du pilote) ; il faut
//! ensuite demander à Windows de passer à ce mode avec `SetDisplayConfig`, car Windows ne
//! relit pas seul la liste des modes du pilote.

use std::mem::{size_of, zeroed};
use std::ptr::{addr_of_mut, null, null_mut};

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTEscape, D3DKMTOpenAdapterFromHdc, D3DKMT_CLOSEADAPTER, D3DKMT_ESCAPE,
    D3DKMT_OPENADAPTERFROMHDC,
};
use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows_sys::Win32::Foundation::LUID;
use windows_sys::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, HDC,
};

use crate::logic::{escape_pack_resolution, escape_unpack_resolution, fits_escape};

const VIOGPU_GET_DEVICE_ID: u16 = 0;
const VIOGPU_GET_CUSTOM_RESOLUTION: u16 = 1;
const VIOGPU_SET_CUSTOM_RESOLUTION: u16 = 2;
/// Début de l'identifiant matériel d'un virtio-gpu (vendeur Red Hat 1AF4, périphérique 1050).
const VIRTIO_GPU_DEVICE_ID: &str = r"PCI\VEN_1AF4&DEV_1050";

/// `VIOGPU_ESCAPE` de `viogpum.h` : `#pragma pack(1)`, `Type`, `DataLength`, puis une union dont
/// seuls les 4 premiers octets servent ici (`ULONG Id` ou `{ USHORT X; USHORT Y }`).
/// Le pilote 3D (viogpu3d) exige un tampon d'au moins `sizeof(VIOGPU_ESCAPE)` = 108 octets
/// (union de 104 octets) et refuse sinon `STATUS_INVALID_BUFFER_SIZE` ; viogpudo accepte un tampon
/// plus grand. Le tampon est donc complété à 108 octets.
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct VioGpuEscape {
    kind: u16,
    data_length: u16,
    data: u32,
    _union_padding: [u8; 100],
}

const _: () = assert!(size_of::<VioGpuEscape>() == 108);

pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Un adaptateur d'affichage reconnu comme virtio-gpu, avec le résultat de son ouverture.
pub struct Candidate {
    /// Nom GDI (`\\.\DISPLAY1`).
    pub gdi_name: String,
    pub device_id: String,
    pub device_string: String,
    pub active: bool,
    /// L'adaptateur ouvert, ou la raison de l'échec.
    pub adapter: Result<Adapter, String>,
}

impl Candidate {
    /// Numéro de l'écran : 0 pour le principal.
    pub fn screen(&self) -> u32 {
        crate::logic::screen_of_device(&self.device_id)
    }
}

/// Adaptateur ouvert par `D3DKMTOpenAdapterFromHdc` ; fermé à la destruction.
pub struct Adapter {
    dc: HDC,
    handle: u32,
}

impl Drop for Adapter {
    fn drop(&mut self) {
        // SAFETY: handles obtenus à l'ouverture et fermés uniquement ici.
        unsafe {
            D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                hAdapter: self.handle,
            });
            DeleteDC(self.dc);
        }
    }
}

impl Adapter {
    /// Un escape viogpu : renvoie le champ de données (en sortie) ou le NTSTATUS d'échec.
    fn escape(&self, kind: u16, data_length: u16, data: u32) -> Result<u32, i32> {
        let mut esc = VioGpuEscape {
            kind,
            data_length,
            data,
            _union_padding: [0; 100],
        };
        // SAFETY: `esc` vit pendant l'appel ; la taille passée est celle de la structure.
        let status = unsafe {
            let mut req: D3DKMT_ESCAPE = zeroed();
            req.hAdapter = self.handle;
            req.pPrivateDriverData = addr_of_mut!(esc).cast();
            req.PrivateDriverDataSize = size_of::<VioGpuEscape>() as u32;
            D3DKMTEscape(&req)
        };
        if status < 0 {
            Err(status)
        } else {
            Ok(esc.data)
        }
    }

    /// Identifiant de l'adaptateur côté pilote (crée au passage l'événement de résolution).
    pub fn device_id(&self) -> Result<u32, i32> {
        self.escape(VIOGPU_GET_DEVICE_ID, 4, 0)
    }

    /// Mode personnalisé courant du pilote : la taille que l'hôte a demandée.
    pub fn custom_resolution(&self) -> Result<(u16, u16), i32> {
        self.escape(VIOGPU_GET_CUSTOM_RESOLUTION, 4, 0)
            .map(escape_unpack_resolution)
    }

    fn set_custom_resolution(&self, x: u16, y: u16) -> Result<(), i32> {
        self.escape(
            VIOGPU_SET_CUSTOM_RESOLUTION,
            4,
            escape_pack_resolution(x, y),
        )
        .map(|_| ())
    }
}

fn open(gdi_wide: &[u16; 32]) -> Result<Adapter, String> {
    // SAFETY: nom de périphérique terminé par NUL ; les handles sont libérés en cas d'échec.
    unsafe {
        let dc = CreateDCW(null(), gdi_wide.as_ptr(), null(), null());
        if dc.is_null() {
            return Err("CreateDCW a échoué".into());
        }
        let mut req: D3DKMT_OPENADAPTERFROMHDC = zeroed();
        req.hDc = dc;
        let status = D3DKMTOpenAdapterFromHdc(&mut req);
        if status < 0 {
            DeleteDC(dc);
            return Err(format!(
                "D3DKMTOpenAdapterFromHdc a échoué (NTSTATUS 0x{:08X})",
                status as u32
            ));
        }
        Ok(Adapter {
            dc,
            handle: req.hAdapter,
        })
    }
}

/// Parcourt les adaptateurs d'affichage et renvoie ceux qui sont des virtio-gpu (actifs ou non).
pub fn candidates() -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut i = 0u32;
    loop {
        // SAFETY: structure initialisée à zéro avec sa taille ; remplie par EnumDisplayDevicesW.
        let dd = unsafe {
            let mut dd: DISPLAY_DEVICEW = zeroed();
            dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(null(), i, &mut dd, 0) == 0 {
                break;
            }
            dd
        };
        i += 1;
        let device_id = from_wide(&dd.DeviceID);
        if !device_id
            .to_ascii_uppercase()
            .starts_with(VIRTIO_GPU_DEVICE_ID)
        {
            continue;
        }
        let active = dd.StateFlags & DISPLAY_DEVICE_ACTIVE != 0;
        let adapter = if active {
            open(&dd.DeviceName)
        } else {
            Err("adaptateur inactif (DISPLAY_DEVICE_ACTIVE absent)".into())
        };
        out.push(Candidate {
            gdi_name: from_wide(&dd.DeviceName),
            device_id,
            device_string: from_wide(&dd.DeviceString),
            active,
            adapter,
        });
    }
    out
}

/// Nom GDI (`\\.\DISPLAYn`) de la source `id` de l'adaptateur `adapter`.
pub fn source_gdi_name(adapter: LUID, id: u32) -> Option<String> {
    // SAFETY: paquet initialisé avec son type et sa taille.
    unsafe {
        let mut n: DISPLAYCONFIG_SOURCE_DEVICE_NAME = zeroed();
        n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        n.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        n.header.adapterId = adapter;
        n.header.id = id;
        (DisplayConfigGetDeviceInfo(&mut n.header) == 0).then(|| from_wide(&n.viewGdiDeviceName))
    }
}

/// Fait passer l'affichage `gdi_name` à `width`×`height` : modifie la taille de la source dans
/// la configuration active puis l'applique (`SetDisplayConfig`, comme viogpuap).
fn apply_display_config(gdi_name: &str, width: u32, height: u32) -> Result<(), String> {
    change_display_config(gdi_name, |modes, idx| {
        // SAFETY: `idx` désigne un mode source (vérifié par `change_display_config`).
        let source = unsafe { &mut modes[idx].Anonymous.sourceMode };
        source.width = width;
        source.height = height;
    })
}

/// Fait de `gdi_name` l'écran principal, celui placé en (0, 0), sans changer la disposition des écrans.
fn make_primary(gdi_name: &str) -> Result<(), String> {
    change_display_config(gdi_name, |modes, idx| {
        // SAFETY: l'union n'est lue qu'en mode source, d'après `infoType` (`idx` : vérifié par `change_display_config`).
        unsafe {
            let origin = modes[idx].Anonymous.sourceMode.position;
            for m in modes
                .iter_mut()
                .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            {
                let at = &mut m.Anonymous.sourceMode.position;
                at.x -= origin.x;
                at.y -= origin.y;
            }
        }
    })
}

/// La fenêtre principale de l'app montre la carte principale, et la tablette vise l'écran principal de Windows : c'est le même.
/// Windows en choisit parfois un autre quand la carte d'un écran supplémentaire démarre la première.
fn keep_main_primary(all: &[Candidate]) -> Result<(), String> {
    if !all.iter().any(|c| c.active && c.screen() > 0) || crate::win::screen_busy() {
        return Ok(());
    }
    let Some(main) = all.iter().find(|c| c.active && c.screen() == 0) else {
        return Ok(());
    };
    let Some(mode) = crate::win::mode_of(&main.gdi_name) else {
        return Ok(());
    };
    // SAFETY: `dmPosition` est rempli pour un écran (pas une imprimante).
    let at = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
    if (at.x, at.y) == (0, 0) {
        return Ok(());
    }
    make_primary(&main.gdi_name)?;
    crate::win::log("INFO", "écran principal rétabli");
    Ok(())
}

/// Modifie la configuration d'affichage active ; `change` reçoit les modes et l'indice du mode source de `gdi_name`.
fn change_display_config(
    gdi_name: &str,
    change: impl FnOnce(&mut [DISPLAYCONFIG_MODE_INFO], usize),
) -> Result<(), String> {
    // SAFETY: tailles données par GetDisplayConfigBufferSizes, tampons initialisés à zéro,
    // accès à l'union limité à `sourceMode` après vérification du type du mode.
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        let r = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm);
        if r != 0 {
            return Err(format!("GetDisplayConfigBufferSizes a échoué (code {r})"));
        }
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![zeroed(); nm as usize];
        let r = QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            null_mut(),
        );
        if r != 0 {
            return Err(format!("QueryDisplayConfig a échoué (code {r})"));
        }
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        let path = paths
            .iter()
            .find(|p| {
                source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id).as_deref()
                    == Some(gdi_name)
            })
            .ok_or_else(|| format!("aucun chemin actif pour {gdi_name}"))?;
        let idx = path.sourceInfo.Anonymous.modeInfoIdx as usize;
        modes
            .get(idx)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            .ok_or_else(|| format!("mode source introuvable (indice {idx})"))?;
        change(&mut modes, idx);
        let r = SetDisplayConfig(
            np,
            paths.as_ptr(),
            nm,
            modes.as_ptr(),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE,
        );
        if r == 0 {
            Ok(())
        } else {
            Err(format!("SetDisplayConfig a échoué (code {r})"))
        }
    }
}

/// Règle la taille personnalisée du pilote viogpudo sur `width`×`height` puis l'applique.
/// En cas d'échec de l'application, l'ancienne taille du pilote est rétablie (l'escape la
/// mémorise dans le registre : il ne faut pas laisser une taille inapplicable).
pub fn set_resolution(width: u32, height: u32) -> Result<(), String> {
    let (x, y) = fits_escape(width, height)
        .ok_or_else(|| format!("{width}×{height} dépasse 16 bits (limite du pilote)"))?;
    let cands: Vec<_> = candidates()
        .into_iter()
        .filter(|c| c.screen() == 0)
        .collect();
    let mut last_err = "aucun adaptateur virtio-gpu (PCI\\VEN_1AF4&DEV_1050) actif".to_string();
    for c in &cands {
        let adapter = match &c.adapter {
            Ok(a) => a,
            Err(e) => {
                last_err = format!("{} : {e}", c.gdi_name);
                continue;
            }
        };
        let previous = adapter.custom_resolution().ok();
        if let Err(st) = adapter.set_custom_resolution(x, y) {
            last_err = format!(
                "{} : escape SET_CUSTOM_RESOLUTION refusé (NTSTATUS 0x{:08X} ; pilote viogpudo \
                 trop ancien ?)",
                c.gdi_name, st as u32
            );
            continue;
        }
        // Ce que le pilote a réellement retenu (borné par ses minimums) fait foi.
        let (ax, ay) = adapter.custom_resolution().unwrap_or((x, y));
        match apply_display_config(&c.gdi_name, u32::from(ax), u32::from(ay)) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if let Some((px, py)) = previous {
                    let _ = adapter.set_custom_resolution(px, py);
                }
                last_err = format!("{} : {e} (taille du pilote : {ax}×{ay})", c.gdi_name);
            }
        }
    }
    Err(last_err)
}

/// Suit la taille que l'hôte demande au pilote **3D** (viogpu3d) et l'applique.
///
/// Sous viogpu3d, `viogpuap.exe` (qui devrait appliquer la taille du pilote après l'événement
/// `VioGpuResolutionEvent`) ne change pas le mode sous Ferrovisor : la taille arrive bien dans le
/// « mode personnalisé » du pilote (`VIOGPU_GET_CUSTOM_RESOLUTION`) mais Windows reste à l'ancienne.
/// L'assistant de session fait donc lui-même ce que fait viogpuap : il compare la taille du pilote
/// au mode courant et applique l'écart par `SetDisplayConfig` (`set_resolution`). Sans pilote 3D
/// (viogpudo 2D), rien n'est fait : la taille y est pilotée par l'hôte via l'agent. Une taille que Windows prend
/// ensuite de lui-même (jeu, Paramètres) est respectée : voir `logic::SizeFollow`.
/// Les écrans supplémentaires, toujours sous viogpudo, suivent la même règle.
pub fn follow_driver_size() {
    use std::time::{Duration, Instant};
    let mut follow = [(); 9].map(|()| crate::logic::SizeFollow::default());
    let start = Instant::now();
    // Adaptateurs gardés d'un tour à l'autre (énumérer les écrans chaque seconde est le plus
    // coûteux) ; revus au premier échec, et périodiquement au cas où l'affichage a changé.
    let mut kept: Vec<Candidate> = Vec::new();
    let mut since = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if since.elapsed() >= Duration::from_secs(30) {
            kept.clear();
        }
        if kept.is_empty() {
            since = Instant::now();
            kept = candidates();
            if let Err(e) = keep_main_primary(&kept) {
                // Refusé pendant l'ouverture de la session : on réessaie sans attendre la prochaine revue.
                if start.elapsed() < Duration::from_secs(60) {
                    kept.clear();
                    continue;
                }
                crate::win::log("WARN", &format!("écran principal : {e}"));
            }
            kept.retain(|c| {
                (c.device_string.contains("3D") || c.screen() > 0) && c.adapter.is_ok()
            });
            if kept.is_empty() {
                std::thread::sleep(Duration::from_secs(9));
                continue;
            }
        }
        let mut lost = false;
        for c in &kept {
            let Ok(adapter) = &c.adapter else { continue };
            let (Ok(want), Some(cur)) = (
                adapter.custom_resolution(),
                crate::win::mode_of(&c.gdi_name),
            ) else {
                lost = true;
                continue;
            };
            let want = (u32::from(want.0), u32::from(want.1));
            let mode = (cur.dmPelsWidth, cur.dmPelsHeight);
            // Un jeu en plein écran occupe l'écran principal.
            let busy = c.screen() == 0 && crate::win::screen_busy();
            let f = &mut follow[c.screen() as usize];
            if !f.apply(want, mode, busy, start.elapsed()) {
                continue;
            }
            // Le pilote 3D refuse SET_CUSTOM_RESOLUTION : sa taille est déjà la bonne, il suffit de l'appliquer.
            let r = apply_display_config(&c.gdi_name, want.0, want.1);
            crate::win::log(
                "INFO",
                &format!(
                    "écran {} : taille demandée {}×{} (mode {}×{}) → {}",
                    c.screen() + 1,
                    want.0,
                    want.1,
                    mode.0,
                    mode.1,
                    r.as_ref()
                        .map_or_else(|e| format!("échec : {e}"), |()| "appliquée".into())
                ),
            );
            if r.is_ok() && c.screen() > 0 {
                crate::win::rescale_screens();
            }
            lost |= r.is_err();
        }
        if lost {
            kept.clear();
        }
    }
}

/// Met le curseur au point `at` de l'écran supplémentaire `screen`, vu par l'hôte à la taille `view`.
pub fn pointer_at(screen: u32, at: (u32, u32), view: (u32, u32)) {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    /// Nom GDI de l'écran visé en dernier : l'énumération est trop lente pour chaque mouvement.
    static LAST: Mutex<Option<(u32, String, Instant)>> = Mutex::new(None);
    if screen == 0 {
        return;
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let known =
        matches!(&*last, Some((s, _, t)) if *s == screen && t.elapsed() < Duration::from_secs(5));
    if !known {
        let found = candidates()
            .into_iter()
            .find(|c| c.active && c.screen() == screen);
        *last = found.map(|c| (screen, c.gdi_name, Instant::now()));
    }
    let Some((_, name, _)) = &*last else { return };
    let Some(mode) = crate::win::mode_of(name) else {
        *last = None;
        return;
    };
    // SAFETY: `dmPosition` est rempli pour un écran (pas une imprimante).
    let origin = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
    let (x, y) = crate::logic::point_on_screen(
        (origin.x, origin.y),
        (mode.dmPelsWidth, mode.dmPelsHeight),
        at,
        view,
    );
    // SAFETY: simples entiers.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y) };
}

/// Une seule passe sur l'écran de connexion (`fv-agent.exe --taille-connexion`) : applique la taille que l'hôte
/// demande au pilote 3D si le mode courant en diffère. Aucune entrée (ni tube, ni fenêtre, ni fichier) : le seul
/// renseignement lu est la taille du pilote. Code de sortie : voir `logic::login_size_verdict`.
pub fn login_size_once() -> i32 {
    use crate::logic::{
        LOGIN_SIZE_ALREADY, LOGIN_SIZE_APPLIED, LOGIN_SIZE_FAILED, LOGIN_SIZE_NO_3D,
    };
    let cands = candidates();
    let Some(c) = cands.iter().find(|c| c.device_string.contains("3D")) else {
        return LOGIN_SIZE_NO_3D;
    };
    let Ok(want) = c
        .adapter
        .as_ref()
        .map_err(|_| ())
        .and_then(|a| a.custom_resolution().map_err(|_| ()))
    else {
        return LOGIN_SIZE_FAILED;
    };
    let Some(cur) = crate::win::current_mode() else {
        return LOGIN_SIZE_FAILED;
    };
    let (w, h) = (u32::from(want.0), u32::from(want.1));
    if w == 0 || h == 0 {
        return LOGIN_SIZE_FAILED;
    }
    if (cur.dmPelsWidth, cur.dmPelsHeight) == (w, h) {
        return LOGIN_SIZE_ALREADY;
    }
    match apply_display_config(&c.gdi_name, w, h) {
        Ok(()) => LOGIN_SIZE_APPLIED,
        Err(_) => LOGIN_SIZE_FAILED,
    }
}
