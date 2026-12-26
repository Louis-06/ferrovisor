//! Instantanés automatiques : pris avant un démarrage, ou pendant la marche si l'app est ouverte (disque seul, la VM
//! n'est figée qu'un instant). Les plus anciens s'effacent ; ceux de l'utilisateur ne sont jamais touchés.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use fv_backend::VmState;
use fv_config::{AutoSnapshots, VmBundle};
use tracing::{info, warn};

use crate::snapshot::{active_disk_path, read_metas, write_meta};
use crate::{CoreError, InstallPhase, Manager, Snapshot, VmInfo};

/// Place libre sur le Mac en dessous de laquelle rien n'est pris.
const MIN_FREE: u64 = 10 << 30;
pub const MAX_KEEP: u32 = 30;

/// Le dernier est-il assez ancien ? Une date future (horloge du Mac changée) ne bloque pas les suivants.
fn is_due(last: Option<DateTime<Utc>>, now: DateTime<Utc>, every_hours: u32) -> bool {
    last.map_or(true, |l| {
        l > now || now - l >= chrono::TimeDelta::hours(every_hours.into())
    })
}

/// Rien d'écrit sur le disque depuis le dernier instantané, quel qu'il soit : en prendre un autre n'apporterait rien.
fn unchanged(bundle: &VmBundle, metas: &[Snapshot]) -> bool {
    let time = |p: &std::path::Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let last = metas
        .iter()
        .filter_map(|m| time(&bundle.snapshot_dir(&m.id).join(crate::snapshot::META)))
        .max();
    match (time(&active_disk_path(bundle)), last) {
        (Some(disk), Some(last)) => disk <= last + Duration::from_secs(2),
        _ => false,
    }
}

fn free_space(path: &std::path::Path) -> Option<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: chaîne terminée par zéro, structure locale remplie par l'appel.
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        (libc::statfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail * u64::from(s.f_bsize))
    }
}

impl Manager {
    /// `every_hours` = 0 : désactivés.
    pub fn set_auto_snapshots(
        &self,
        name: &str,
        every_hours: u32,
        keep: u32,
    ) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let _edit = bundle.edit_lock()?;
        let mut config = bundle.load()?;
        config.auto_snapshots = AutoSnapshots {
            every_hours,
            keep: keep.clamp(1, MAX_KEEP),
        };
        bundle.save(&config)?;
        self.info(bundle)
    }

    /// Prend un instantané automatique s'il est temps. `None` : rien à faire.
    pub fn auto_snapshot(
        &self,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Snapshot>, CoreError> {
        let bundle = self.existing_bundle(name)?;
        let config = bundle.load()?;
        let auto = config.auto_snapshots;
        if auto.every_hours == 0 || config.template {
            return Ok(None);
        }
        let metas = read_metas(&bundle);
        let last = metas.iter().filter(|m| m.auto).map(|m| m.created_at).max();
        if !is_due(last, now, auto.every_hours) {
            return Ok(None);
        }
        let running = match self.backend.status(&bundle) {
            VmState::Stopped => false,
            VmState::Running => true,
            _ => return Ok(None),
        };
        if crate::suspend::suspended_id(&bundle).is_some()
            || (running && self.backend.vm_run_state(&bundle)?.status != "running")
            || (!running && unchanged(&bundle, &metas))
            || self.install_phase(name)? != InstallPhase::None
        {
            return Ok(None);
        }
        if free_space(bundle.root()).is_some_and(|f| f < MIN_FREE) {
            return Err(CoreError::Snapshot(
                "moins de 10 Gio libres sur le Mac : pas d'instantané automatique".into(),
            ));
        }
        let snap_name = format!(
            "Auto {}",
            now.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
        );
        let mut meta = if running {
            self.take_snapshot_disk_only(name, &snap_name, "", &|_| {})?
        } else {
            self.take_snapshot(name, &snap_name, "", &|_| {})?
        };
        meta.auto = true;
        let dir = bundle.snapshot_dir(&meta.id);
        write_meta(&dir, &meta)?;
        let mut autos: Vec<_> = metas.into_iter().filter(|m| m.auto).collect();
        autos.sort_by_key(|m| m.created_at);
        let extra = (autos.len() + 1).saturating_sub(auto.keep.max(1) as usize);
        for old in autos.iter().take(extra) {
            if let Err(e) = self.delete_snapshot(name, &old.id) {
                warn!(vm = name, %e, "ancien instantané automatique non effacé");
            }
        }
        // Après l'effacement, qui écrit sur le disque : voir `unchanged`.
        write_meta(&dir, &meta)?;
        info!(vm = name, id = %meta.id, "instantané automatique");
        Ok(Some(meta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{manager, req};
    use chrono::TimeDelta;

    #[test]
    fn echeances() {
        let t = Utc::now();
        assert!(is_due(None, t, 24));
        assert!(!is_due(Some(t - TimeDelta::hours(23)), t, 24));
        assert!(is_due(Some(t - TimeDelta::hours(24)), t, 24));
        assert!(
            is_due(Some(t + TimeDelta::hours(48)), t, 24),
            "horloge reculée"
        );
    }

    #[test]
    fn pris_a_l_echeance_les_plus_anciens_effaces() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let b = VmBundle::at(&m.create(req("vm")).unwrap().path);
        fake.set_state(&b, "v0");
        let t = Utc::now();
        assert!(m.auto_snapshot("vm", t).unwrap().is_none(), "désactivés");
        m.set_auto_snapshots("vm", 24, 2).unwrap();
        m.take_snapshot("vm", "le mien", "", &|_| {}).unwrap();
        // Écrit après le dernier instantané.
        let touch = |s: &str| {
            fake.set_state(&b, s);
            let f = fs::File::options()
                .write(true)
                .open(active_disk_path(&b))
                .unwrap();
            f.set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
                .unwrap();
        };
        let mut ids = Vec::new();
        for day in 0..4 {
            let at = t + TimeDelta::days(day);
            touch(&format!("v{day}"));
            let s = m.auto_snapshot("vm", at).unwrap().expect("à prendre");
            assert!(s.auto);
            ids.push(s.id);
            if day == 0 {
                assert!(m
                    .auto_snapshot("vm", at + TimeDelta::hours(1))
                    .unwrap()
                    .is_none());
            }
            // `created_at` est l'heure réelle : recalé pour simuler les jours.
            let dir = b.snapshot_dir(ids.last().unwrap());
            let mut meta = read_metas(&b)
                .into_iter()
                .find(|x| &x.id == ids.last().unwrap())
                .unwrap();
            meta.created_at = at;
            write_meta(&dir, &meta).unwrap();
        }
        let left: Vec<_> = m
            .snapshots("vm")
            .unwrap()
            .into_iter()
            .map(|e| e.meta)
            .collect();
        assert_eq!(
            left.iter()
                .filter(|s| s.auto)
                .map(|s| &s.id)
                .collect::<Vec<_>>(),
            [&ids[2], &ids[3]]
        );
        assert!(left.iter().any(|s| s.name == "le mien"));
    }

    #[test]
    fn rien_si_le_disque_n_a_pas_change() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let b = VmBundle::at(&m.create(req("vm")).unwrap().path);
        fake.set_state(&b, "v0");
        m.set_auto_snapshots("vm", 1, 5).unwrap();
        let t = Utc::now();
        assert!(m.auto_snapshot("vm", t).unwrap().is_some());
        assert!(m
            .auto_snapshot("vm", t + TimeDelta::days(9))
            .unwrap()
            .is_none());
    }

    #[test]
    fn pris_avant_le_demarrage() {
        let d = tempfile::tempdir().unwrap();
        let (m, fake) = manager(d.path());
        let b = VmBundle::at(&m.create(req("vm")).unwrap().path);
        fake.set_state(&b, "v0");
        m.set_auto_snapshots("vm", 24, 5).unwrap();
        m.start("vm").unwrap();
        let s = m.snapshots("vm").unwrap();
        assert!(s.len() == 1 && s[0].meta.auto && !s[0].meta.while_running);
    }
}
