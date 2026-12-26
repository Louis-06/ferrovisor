//! Compteur d'images de n'importe quel programme Direct3D (étape 31) : écoute les événements « Present » que DXGI
//! publie par ETW, comme PresentMon, sans rien injecter dans le programme mesuré.
//! Usage (administrateur) : `fv_frames [secondes] [début du nom du programme]`.
//! Une ligne par programme : images/s, 1 % bas, médiane, 95e et 99e centiles, pire image, saccades.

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
    eprintln!("fv_frames ne fonctionne que sous Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::time::Duration;

    use fv_3d_tools::stats::cadence;
    use windows::core::{GUID, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Diagnostics::Etw::*;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    type Res<T> = Result<T, String>;

    const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
    /// `Present` et `PresentMultiplaneOverlay`, au début de l'appel.
    const PRESENT: [u16; 2] = [42, 55];
    const SESSION: &str = "ferrovisor-fv_frames";

    /// Instants (QPC) des présentations, par processus et chaîne d'images.
    type Releves = BTreeMap<(u32, u64), Vec<i64>>;

    fn large(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn code(nom: &str, r: WIN32_ERROR) -> Res<()> {
        if r == ERROR_SUCCESS {
            return Ok(());
        }
        Err(format!("{nom} = {}", r.0))
    }

    /// Propriétés suivies de la place du nom de session, dans un tampon aligné.
    fn proprietes() -> Vec<u64> {
        let taille = size_of::<EVENT_TRACE_PROPERTIES>() + 512;
        let mut t = vec![0u64; taille.div_ceil(8)];
        // SAFETY : tampon mis à zéro, aligné sur 8 octets et assez grand pour la structure.
        let p = unsafe { &mut *t.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>() };
        p.Wnode.BufferSize = (t.len() * 8) as u32;
        p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        p.Wnode.ClientContext = 1; // horloge QPC
        p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        p.FlushTimer = 1;
        p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        t
    }

    unsafe extern "system" fn recu(e: *mut EVENT_RECORD) {
        // SAFETY : événement valide pendant l'appel ; `UserContext` pointe sur les relevés de `run`, que seul le fil de
        // `ProcessTrace` touche tant qu'il tourne.
        unsafe {
            let e = &*e;
            if e.EventHeader.ProviderId != DXGI
                || !PRESENT.contains(&e.EventHeader.EventDescriptor.Id)
            {
                return;
            }
            // Premier champ des deux événements : le pointeur de la chaîne d'images.
            let chaine = if e.UserDataLength >= 8 {
                e.UserData.cast::<u64>().read_unaligned()
            } else {
                0
            };
            (*e.UserContext.cast::<Releves>())
                .entry((e.EventHeader.ProcessId, chaine))
                .or_default()
                .push(e.EventHeader.TimeStamp);
        }
    }

    fn nom(pid: u32) -> String {
        let mut b = [0u16; 512];
        let mut n = b.len() as u32;
        // SAFETY : tampon et taille cohérents ; la poignée est fermée.
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return "?".into();
            };
            let r =
                QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
            let _ = CloseHandle(h);
            if r.is_err() {
                return "?".into();
            }
        }
        let s = String::from_utf16_lossy(&b[..n as usize]);
        s.rsplit('\\').next().unwrap_or("?").to_string()
    }

    pub fn run() -> Res<()> {
        let mut a = std::env::args().skip(1);
        let secondes: u64 = a
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10)
            .clamp(1, 7200);
        let filtre = a.next().unwrap_or_default().to_lowercase();
        let session = large(SESSION);
        let mut releves = Releves::new();
        // SAFETY : structures locales valides pendant les appels ; le fil d'écoute est fini avant la lecture des relevés.
        unsafe {
            // Une session restée d'un essai interrompu empêcherait la suivante.
            let mut p = proprietes();
            let _ = ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(session.as_ptr()),
                p.as_mut_ptr().cast(),
                EVENT_TRACE_CONTROL_STOP,
            );
            let mut p = proprietes();
            let mut h = CONTROLTRACE_HANDLE::default();
            code(
                "StartTrace",
                StartTraceW(&mut h, PCWSTR(session.as_ptr()), p.as_mut_ptr().cast()),
            )?;
            let arret = || {
                let mut p = proprietes();
                ControlTraceW(
                    h,
                    PCWSTR::null(),
                    p.as_mut_ptr().cast(),
                    EVENT_TRACE_CONTROL_STOP,
                )
            };
            let r = EnableTraceEx2(
                h,
                &DXGI,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION as u8,
                0,
                0,
                0,
                None,
            );
            if let Err(e) = code("EnableTraceEx2", r) {
                let _ = arret();
                return Err(e);
            }
            let mut nom_session = session.clone();
            let mut j = EVENT_TRACE_LOGFILEW {
                LoggerName: PWSTR(nom_session.as_mut_ptr()),
                Context: (&raw mut releves).cast::<c_void>(),
                ..Default::default()
            };
            j.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME
                | PROCESS_TRACE_MODE_EVENT_RECORD
                | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
            j.Anonymous2.EventRecordCallback = Some(recu);
            let lecture = OpenTraceW(&mut j);
            if lecture.Value == u64::MAX {
                let _ = arret();
                return Err("OpenTrace refusé".into());
            }
            let fil = std::thread::spawn(move || ProcessTrace(&[lecture], None, None));
            std::thread::sleep(Duration::from_secs(secondes));
            // L'arrêt de la session fait rendre la main à `ProcessTrace`.
            let _ = arret();
            let fini = fil
                .join()
                .map_err(|_| "fil d'écoute interrompu".to_string())?;
            let _ = CloseTrace(lecture);
            code("ProcessTrace", fini)?;
        }
        let mut f = 0i64;
        // SAFETY : sortie locale valide.
        unsafe { QueryPerformanceFrequency(&mut f) }.map_err(|e| e.to_string())?;
        let mut maintenant = 0i64;
        // SAFETY : sortie locale valide.
        unsafe { QueryPerformanceCounter(&mut maintenant) }.map_err(|e| e.to_string())?;
        let mut lignes = Vec::new();
        for ((pid, _), mut t) in releves {
            let n = nom(pid);
            if !n.to_lowercase().starts_with(&filtre) {
                continue;
            }
            t.sort_unstable();
            let d: Vec<f64> = t
                .windows(2)
                .map(|w| (w[1] - w[0]) as f64 * 1000.0 / f as f64)
                .collect();
            // Gels, datés en temps universel comme le journal du moteur 3D côté Mac.
            for w in t.windows(2) {
                let ms = (w[1] - w[0]) * 1000 / f;
                if ms >= 100 {
                    let avant = (maintenant - w[1]) * 1000 / f;
                    let u = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as i64)
                        - avant;
                    let s = u / 1000 % 86_400;
                    println!(
                        "gel {n} {ms} ms, fini a {:02}:{:02}:{:02}.{:03}",
                        s / 3600,
                        s / 60 % 60,
                        s % 60,
                        u % 1000
                    );
                }
            }
            if let Some(c) = cadence(&d) {
                lignes.push((n, pid, c));
            }
        }
        lignes.sort_by_key(|l| std::cmp::Reverse(l.2.images));
        for (n, pid, c) in &lignes {
            println!(
                "images {n} pid={pid} n={} ips={:.1} bas1={:.1} mediane={:.2} p95={:.2} p99={:.2} pire={:.1} saccades={}",
                c.images, c.moyenne_ips, c.bas_1, c.mediane, c.p95, c.p99, c.pire, c.saccades
            );
        }
        if lignes.is_empty() {
            return Err("aucune image présentée".into());
        }
        Ok(())
    }
}
