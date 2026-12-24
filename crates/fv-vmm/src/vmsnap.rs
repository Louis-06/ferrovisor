//! Instantanés à chaud côté machine (phase 10, jalon 10j) : pause et reprise des vCPU, sauvegarde
//! et chargement de l'état complet. Voir `snap.rs` pour le format et le portail, et
//! `docs/phase-10.md` §13.2 pour la conception.
//!
//! ## Déroulement d'une sauvegarde (`stop`, puis `fv-save-state`)
//!
//! 1. **Pause** : `want = true`, `hv_vcpus_exit`, attente que chaque vCPU se gare (une sortie en
//!    cours est terminée d'abord : un appel PSCI ou un accès MMIO n'est jamais coupé en deux),
//!    puis fermeture du portail global (fils d'E/S NVMe, NAT, console, TPM, entrées : le travail
//!    en vol se termine, rien de nouveau ne démarre). Chaque vCPU a copié son état en se garant.
//! 2. **État** : GIC (`hv_gic_state_*`), puis chaque périphérique du bus et du bus PCI.
//! 3. **RAM** : fichier creux (blocs de 16 Kio nuls non écrits).
//! 4. **Disque** : `clonefile(2)` du disque brut (instantané, copie à la demande).
//! 5. `cont` rouvre le portail et réveille les vCPU.
//!
//! ## Chargement (`fv-load-state` sur un `fv-vmm --paused` neuf)
//!
//! Vérification de l'en-tête (RAM, vCPU, matériel, versions de chaque section) **avant** de
//! toucher à quoi que ce soit ; puis RAM, périphériques, GIC (`hv_gic_set_state`, vCPU créés et
//! jamais exécutés), registres des vCPU et ICC (dans le fil propriétaire de chaque vCPU), compteur
//! virtuel recalé, lignes d'interruption ré-affirmées.

use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::ctl::{LoadRequest, SaveInfo, SaveRequest};
use crate::hvf::{self, Vcpu, VcpuState};
use crate::snap::{self, SnapReader, SnapWriter, StateFile};
use crate::vm::{Power, Shared};

/// Délai maximal pour garer les vCPU et fermer le portail.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct PauseSt {
    /// Arrêt demandé (les vCPU se garent, les inactifs ne démarrent pas).
    pub want: bool,
    /// Le vCPU est garé ou inactif (en attente de CPU_ON).
    pub parked: Vec<bool>,
    /// État copié par chaque vCPU en se garant.
    pub saved: Vec<Option<VcpuState>>,
    /// État à appliquer par le fil propriétaire.
    pub load: Vec<Option<VcpuState>>,
    /// Décalage du compteur virtuel depuis une restauration, pour tous les vCPU : ceux qui
    /// étaient éteints le prennent à leur démarrage.
    pub vtimer_offset: Option<u64>,
    pub applied: Vec<bool>,
    pub errors: Vec<String>,
    /// La machine a déjà exécuté du code invité (le chargement d'un état n'est plus permis).
    pub ran: bool,
}

pub struct Pause {
    pub m: Mutex<PauseSt>,
    pub cv: Condvar,
}

impl Pause {
    pub fn new(cpus: usize, start_paused: bool) -> Self {
        Self {
            m: Mutex::new(PauseSt {
                want: start_paused,
                parked: vec![false; cpus],
                saved: vec![None; cpus],
                load: vec![None; cpus],
                vtimer_offset: None,
                applied: vec![false; cpus],
                errors: Vec::new(),
                ran: false,
            }),
            cv: Condvar::new(),
        }
    }

    pub fn wanted(&self) -> bool {
        self.m.lock().unwrap().want
    }

    pub fn set_parked(&self, idx: usize, v: bool) {
        let mut st = self.m.lock().unwrap();
        if st.parked[idx] != v {
            st.parked[idx] = v;
            self.cv.notify_all();
        }
    }

    /// Point de garage d'un vCPU en exécution (haut de sa boucle, état cohérent). Renvoie `true`
    /// s'il s'est garé (puis a été relancé).
    pub fn park_point(&self, idx: usize, vcpu: &Vcpu) -> bool {
        let mut st = self.m.lock().unwrap();
        if !st.want {
            return false;
        }
        match vcpu.save_state() {
            Ok(s) => st.saved[idx] = Some(s),
            Err(e) => st.errors.push(format!("vCPU {idx} : {e}")),
        }
        st.parked[idx] = true;
        self.cv.notify_all();
        while st.want {
            st = self.cv.wait(st).unwrap();
        }
        st.parked[idx] = false;
        true
    }

    /// État à restaurer pour ce vCPU, s'il y en a un (fil inactif en attente).
    pub fn take_load(&self, idx: usize) -> Option<(VcpuState, u64)> {
        let mut st = self.m.lock().unwrap();
        Some((st.load[idx].take()?, st.vtimer_offset?))
    }

    pub fn vtimer_offset(&self) -> Option<u64> {
        self.m.lock().unwrap().vtimer_offset
    }

    pub fn mark_applied(&self, idx: usize, r: Result<(), String>) {
        let mut st = self.m.lock().unwrap();
        if let Err(e) = r {
            st.errors.push(format!("vCPU {idx} : {e}"));
        }
        st.applied[idx] = true;
        self.cv.notify_all();
    }

    /// La machine s'arrête : plus d'attente possible.
    pub fn cancel(&self) {
        let mut st = self.m.lock().unwrap();
        st.want = false;
        self.cv.notify_all();
    }
}

fn unix_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// Garde la machine en pause : vCPU garés, portail fermé. Idempotent.
pub(crate) fn pause_all(sh: &Shared) -> Result<(), String> {
    let n = sh.cpus.len();
    {
        let mut st = sh.pause.m.lock().unwrap();
        if st.want {
            return Ok(());
        }
        st.want = true;
        st.saved = vec![None; n];
        st.errors.clear();
    }
    let deadline = Instant::now() + PAUSE_TIMEOUT;
    loop {
        let ids = sh.hv_ids.lock().unwrap().clone();
        hvf::vcpus_exit(&ids);
        // Inactif (hors tension, démarrage en attente) : rien à copier. Lu avant de prendre `m` : un vCPU
        // qui démarre prend `power` puis `m`, l'ordre inverse bloquerait les deux. `want` est déjà
        // vrai : un vCPU inactif ici le reste.
        let idle: Vec<bool> = sh
            .cpus
            .iter()
            .map(|c| !matches!(*c.power.lock().unwrap(), Power::Running))
            .collect();
        let st = sh.pause.m.lock().unwrap();
        if (0..n).all(|i| st.parked[i] || idle[i]) {
            break;
        }
        if Instant::now() > deadline {
            drop(st);
            resume_all(sh);
            return Err("les vCPU ne se garent pas (pause impossible)".into());
        }
        let _ = sh
            .pause
            .cv
            .wait_timeout(st, Duration::from_millis(5))
            .unwrap();
    }
    if let Err(e) = snap::gate().pause(PAUSE_TIMEOUT) {
        resume_all(sh);
        return Err(e);
    }
    Ok(())
}

/// Reprend l'exécution (vCPU, acteurs asynchrones).
pub(crate) fn resume_all(sh: &Shared) {
    {
        let mut st = sh.pause.m.lock().unwrap();
        st.want = false;
        sh.pause.cv.notify_all();
    }
    sh.pause.m.lock().unwrap().ran = true;
    snap::gate().resume();
    for c in &sh.cpus {
        // Prend le verrou pour ne pas perdre le réveil d'un fil sur le point d'attendre.
        drop(c.power.lock().unwrap());
        c.cv.notify_all();
    }
}

/// Un instantané est-il possible sur cette machine ? `Err(raison)` sinon.
fn check_supported(sh: &Shared) -> Result<(), String> {
    match &sh.snap.blocker {
        Some(why) => Err(why.clone()),
        None => Ok(()),
    }
}

/// Noms et versions des sections que cette machine sait relire.
fn expected_sections(sh: &Shared) -> Vec<(String, u32)> {
    let mut v = vec![("vm".to_string(), 1), ("gic".to_string(), 1)];
    for i in 0..sh.cpus.len() {
        v.push((format!("vcpu{i}"), 1));
    }
    v.extend(sh.bus.state_names());
    v.extend(sh.pci.lock().unwrap().state_names());
    v
}

fn ms(t: Instant) -> u64 {
    t.elapsed().as_millis() as u64
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".partial");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, data).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("écriture de {} : {e}", tmp.display())
    })?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("publication de {} : {e}", path.display())
    })
}

/// `clonefile(2)` (APFS : instantané, copie à la demande) ; repli sur une copie ordinaire.
pub fn clone_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "chemin avec NUL"))
    };
    let (s, d) = (c(src)?, c(dst)?);
    // SAFETY: deux chaînes C valides ; `clonefile` ne les conserve pas.
    let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) };
    if rc == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    if matches!(
        e.raw_os_error(),
        Some(libc::ENOTSUP | libc::EXDEV | libc::ENOSYS | libc::EINVAL)
    ) {
        std::fs::copy(src, dst).map(|_| ())
    } else {
        Err(e)
    }
}

/// Sauvegarde l'état de la machine **en pause** dans les fichiers de `req`.
pub(crate) fn save(sh: &Shared, req: &SaveRequest) -> Result<SaveInfo, String> {
    let _bypass = snap::gate().bypass();
    let t_total = Instant::now();
    {
        let st = sh.pause.m.lock().unwrap();
        if !st.want {
            return Err("la machine doit être en pause (commande stop) avant fv-save-state".into());
        }
    }
    check_supported(sh)?;
    if crate::diskfull::waiting() {
        return Err("le disque du Mac était plein : reprenez la VM, puis réessayez".into());
    }
    let n = sh.cpus.len();
    let mut steps = Vec::new();
    let t = Instant::now();
    let mut file = StateFile::new(sh.mem.size(), n as u32, sh.snap.desc.clone());

    // Machine : heure, états d'alimentation PSCI.
    let (saved, errors) = {
        let st = sh.pause.m.lock().unwrap();
        (st.saved.clone(), st.errors.clone())
    };
    if let Some(e) = errors.first() {
        return Err(e.clone());
    }
    let mut w = SnapWriter::new();
    w.u64((unix_ns() >> 64) as u64);
    w.u64(unix_ns() as u64);
    w.u32(n as u32);
    for c in &sh.cpus {
        match *c.power.lock().unwrap() {
            Power::Off => w.u8(0),
            Power::Start { entry, context } => {
                w.u8(1);
                w.u64(entry);
                w.u64(context);
            }
            Power::Running | Power::Resume => w.u8(2),
        }
    }
    file.add("vm", 1, w);
    // vCPU : l'état copié à l'arrêt ; un vCPU hors tension n'en a pas.
    for (i, state) in saved.iter().enumerate() {
        let mut w = SnapWriter::new();
        match state {
            Some(s) => {
                w.bool(true);
                s.write(&mut w);
            }
            None => w.bool(false),
        }
        file.add(format!("vcpu{i}"), 1, w);
    }
    // Les acteurs sont à l'arrêt : GIC d'abord (les lignes sont ré-affirmées au chargement
    // d'après l'état des périphériques lus ensuite), puis les périphériques.
    let gic = hvf::gic_save_state().map_err(|e| e.to_string())?;
    let mut w = SnapWriter::new();
    w.bytes(&gic);
    file.add("gic", 1, w);
    for (name, version, w) in sh.bus.save_states().map_err(String::from)? {
        file.add(name, version, w);
    }
    for (name, version, w) in sh.pci.lock().unwrap().save_states() {
        file.add(name, version, w);
    }
    let bytes = file.to_bytes();
    steps.push(("etat".to_string(), ms(t)));

    // RAM (fichier creux).
    let t = Instant::now();
    let mut ram_tmp = req.ram.as_os_str().to_owned();
    ram_tmp.push(".partial");
    let ram_tmp = std::path::PathBuf::from(ram_tmp);
    let f = std::fs::File::create(&ram_tmp)
        .map_err(|e| format!("création de {} : {e}", ram_tmp.display()))?;
    // SAFETY: vCPU garés et portail fermé : plus aucun écrivain de la RAM.
    let ram = unsafe { std::slice::from_raw_parts(sh.mem.host_ptr(), sh.mem.size() as usize) };
    let ram_bytes = snap::write_sparse(&f, ram).map_err(|e| {
        let _ = std::fs::remove_file(&ram_tmp);
        format!("écriture de la RAM : {e}")
    })?;
    drop(f);
    std::fs::rename(&ram_tmp, &req.ram).map_err(|e| {
        let _ = std::fs::remove_file(&ram_tmp);
        format!("publication de la RAM : {e}")
    })?;
    steps.push(("ram".to_string(), ms(t)));

    // Disque : clone atomique au moment de la pause.
    if let Some(dst) = &req.disk_clone {
        let t = Instant::now();
        let src = sh
            .snap
            .nvme_rw
            .first()
            .ok_or("aucun disque NVMe inscriptible à cloner")?;
        let _ = std::fs::remove_file(dst);
        clone_file(src, dst).map_err(|e| {
            let _ = std::fs::remove_file(&req.ram);
            format!("clonage du disque : {e}")
        })?;
        steps.push(("disque".to_string(), ms(t)));
    }
    // L'état est publié en dernier : sa présence atteste que le reste est complet.
    write_atomic(&req.state, &bytes)?;
    steps.push(("total".to_string(), ms(t_total)));
    Ok(SaveInfo {
        state_bytes: bytes.len() as u64,
        ram_bytes,
        steps,
    })
}

/// Charge un état dans cette machine (neuve, en pause, jamais exécutée).
pub(crate) fn load(sh: &Shared, req: &LoadRequest) -> Result<(), String> {
    let _bypass = snap::gate().bypass();
    let n = sh.cpus.len();
    {
        let st = sh.pause.m.lock().unwrap();
        if !st.want {
            return Err("la machine doit être en pause (démarrée avec --paused)".into());
        }
        if st.ran {
            return Err("la machine a déjà exécuté l'invité : chargement impossible".into());
        }
    }
    check_supported(sh)?;
    let data = std::fs::read(&req.state)
        .map_err(|e| format!("lecture de {} : {e}", req.state.display()))?;
    let file = StateFile::from_bytes(&data).map_err(String::from)?;
    file.check_compatible(
        sh.mem.size(),
        n as u32,
        &sh.snap.desc,
        &expected_sections(sh),
    )
    .map_err(String::from)?;
    let sect = |name: &str| -> Result<&[u8], String> {
        file.section(name)
            .map(|s| s.data.as_slice())
            .ok_or_else(|| format!("section {name} absente"))
    };
    // Section « vm » : heure de la sauvegarde et états d'alimentation.
    let mut r = SnapReader::new(sect("vm")?);
    let hi = r.u64().map_err(String::from)?;
    let lo = r.u64().map_err(String::from)?;
    let saved_ns = u128::from(hi) << 64 | u128::from(lo);
    if r.u32().map_err(String::from)? as usize != n {
        return Err("nombre de vCPU incohérent dans la section vm".into());
    }
    let mut powers = Vec::new();
    for _ in 0..n {
        powers.push(match r.u8().map_err(String::from)? {
            0 => Power::Off,
            1 => Power::Start {
                entry: r.u64().map_err(String::from)?,
                context: r.u64().map_err(String::from)?,
            },
            _ => Power::Resume,
        });
    }
    r.finish("vm").map_err(String::from)?;
    let mut vstates = Vec::new();
    for i in 0..n {
        let mut r = SnapReader::new(sect(&format!("vcpu{i}"))?);
        vstates.push(if r.bool().map_err(String::from)? {
            Some(VcpuState::read(&mut r).map_err(String::from)?)
        } else {
            None
        });
    }
    // Les vCPU doivent exister (GIC) : attente de leur création.
    let deadline = Instant::now() + PAUSE_TIMEOUT;
    while sh.hv_ids.lock().unwrap().len() < n {
        if Instant::now() > deadline {
            return Err("les vCPU ne sont pas créés".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    // RAM (la région est neuve, donc à zéro : seuls les blocs de données sont lus).
    let f = std::fs::File::open(&req.ram)
        .map_err(|e| format!("lecture de {} : {e}", req.ram.display()))?;
    // SAFETY: machine jamais exécutée, vCPU garés, portail fermé : accès exclusif.
    let ram = unsafe { std::slice::from_raw_parts_mut(sh.mem.host_ptr(), sh.mem.size() as usize) };
    snap::read_sparse(&f, ram).map_err(|e| format!("lecture de la RAM : {e}"))?;

    // Périphériques.
    for s in &file.sections {
        if let Some(name) = s.name.strip_prefix("bus:") {
            sh.bus
                .load_state(name, &mut SnapReader::new(&s.data))
                .map_err(String::from)?;
        } else if let Some(rest) = s.name.strip_prefix("pci:") {
            let slot: usize = rest
                .split(':')
                .next()
                .and_then(|x| x.parse().ok())
                .ok_or_else(|| format!("section {} invalide", s.name))?;
            sh.pci
                .lock()
                .unwrap()
                .load_state(slot, &mut SnapReader::new(&s.data))
                .map_err(|e| format!("{} : {e}", s.name))?;
        }
    }

    // GIC : après les vCPU créés, avant leur première exécution ; puis leurs registres.
    let mut r = SnapReader::new(sect("gic")?);
    let gic = r.bytes().map_err(String::from)?.to_vec();
    hvf::gic_restore_state(&gic).map_err(|e| e.to_string())?;

    let elapsed_ns = unix_ns().saturating_sub(saved_ns);
    let advance = if std::env::var_os("FV_VMM_RESTORE_CLOCK_FROZEN").is_some() {
        0
    } else {
        hvf::ns_to_ticks(elapsed_ns)
    };
    let offset = hvf::common_vtimer_offset(vstates.iter().flatten(), advance);
    {
        let mut st = sh.pause.m.lock().unwrap();
        st.errors.clear();
        st.vtimer_offset = Some(offset);
        for i in 0..n {
            st.applied[i] = false;
            st.load[i] = vstates[i]
                .clone()
                .filter(|_| matches!(powers[i], Power::Resume));
            if st.load[i].is_none() {
                st.applied[i] = true;
            }
        }
    }
    for (i, c) in sh.cpus.iter().enumerate() {
        *c.power.lock().unwrap() = powers[i];
        c.cv.notify_all();
    }
    // Attente de l'application des registres par les fils propriétaires.
    let deadline = Instant::now() + PAUSE_TIMEOUT;
    let mut st = sh.pause.m.lock().unwrap();
    while !st.applied.iter().all(|a| *a) {
        if Instant::now() > deadline {
            return Err("les vCPU n'ont pas appliqué leur état".into());
        }
        st = sh
            .pause
            .cv
            .wait_timeout(st, Duration::from_millis(20))
            .unwrap()
            .0;
    }
    if let Some(e) = st.errors.first() {
        return Err(e.clone());
    }
    drop(st);

    // Lignes d'interruption : l'état du GIC est en place, celui des périphériques aussi.
    sh.bus.restore_irq();
    sh.pci.lock().unwrap().restore_irq();
    Ok(())
}
