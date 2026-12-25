//! Matériel d'une VM changé après sa création : vCPU, mémoire, taille du disque.
//!
//! Le disque ne fait que **grandir** (rétrécir couperait des données). L'hôte allonge le fichier
//! creux, puis l'agent de l'invité étend la partition du système à sa connexion suivante (voir
//! [`GrowState`]) : Windows et les installateurs Debian placent une partition derrière celle du
//! système, l'espace ajouté resterait sinon inutilisable.

use std::fs;
use std::path::PathBuf;

use fv_backend::VmState;
use fv_config::VmBundle;
use serde::Serialize;

use crate::{CoreError, Manager, VmInfo};

const GIB: u64 = 1024 * 1024 * 1024;
/// Taille maximale d'un disque : au-delà, c'est une faute de frappe.
pub const MAX_DISK_GIB: u64 = 8192;
/// Mémoire minimale proposée après la création.
pub const MIN_MEMORY_MIB: u64 = 512;

/// Refuse une mémoire avec laquelle aucun système ne démarre.
pub(crate) fn check_min_memory(memory_mib: u64) -> Result<(), CoreError> {
    if memory_mib < MIN_MEMORY_MIB {
        return Err(CoreError::Hardware(format!(
            "mémoire trop petite : {memory_mib} Mio (au moins {MIN_MEMORY_MIB})"
        )));
    }
    Ok(())
}
/// `HostMessage::Exec` de l'extension : hors des plages de `exec_sync` et de `fvctl`.
pub(crate) const GROW_EXEC_ID: u64 = 1 << 50;
/// L'agent tue la commande au bout de ce délai : jamais en plein déplacement de partition. Mesuré
/// à 3 min 30 dans un Windows tout juste démarré.
pub(crate) const GROW_TIMEOUT_MS: u64 = 1_200_000;

/// Changement demandé ; `None` laisse la valeur actuelle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HardwareUpdate {
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    pub disk_gib: Option<u64>,
}

/// Extension de la partition du système après l'agrandissement du disque.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum GrowState {
    None,
    /// Se fera à la prochaine connexion de l'agent.
    Pending,
    /// Refusée ou en échec : l'espace ajouté est à attribuer à la main dans l'invité.
    Failed(String),
}

fn marker(bundle: &VmBundle) -> PathBuf {
    bundle.root().join("disk-grow")
}

fn set_marker(bundle: &VmBundle, content: Option<&str>) {
    let path = marker(bundle);
    let r = match content {
        Some(c) => fs::write(&path, c),
        None => match fs::remove_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        },
    };
    if let Err(e) = r {
        tracing::warn!("état d'agrandissement du disque ({}) : {e}", path.display());
    }
}

pub(crate) fn grow_state(bundle: &VmBundle) -> GrowState {
    match fs::read_to_string(marker(bundle)) {
        Err(_) => GrowState::None,
        Ok(s) if s.trim().is_empty() => GrowState::Pending,
        Ok(s) => GrowState::Failed(s.trim().to_string()),
    }
}

/// Commande à envoyer à l'agent si une extension est en attente. Une extension refusée est
/// retentée : l'utilisateur a pu libérer la place, et la commande ne fait rien s'il n'y a rien à faire.
pub(crate) fn grow_command(bundle: &VmBundle, linux: bool) -> Option<String> {
    (grow_state(bundle) != GrowState::None).then(|| {
        if linux {
            GROW_LINUX.to_string()
        } else {
            format!(
                "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
                encoded_command(GROW_WINDOWS)
            )
        }
    })
}

/// Compte rendu de la commande : dernière ligne `FV-DISK <code>`.
pub(crate) fn grow_finished(bundle: &VmBundle, output: &str) -> GrowState {
    let line = output
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("FV-DISK "))
        .unwrap_or("error ?")
        .trim();
    let (code, detail) = line.split_once(' ').unwrap_or((line, ""));
    // Un autre lien (app, `fvctl`) vient de lancer l'extension : elle est en cours.
    if code == "busy" {
        return grow_state(bundle);
    }
    let reason = match code {
        "grown" | "same" => None,
        "blocked" => Some(
            "une autre partition suit celle du système : attribuez l'espace ajouté depuis \
             l'outil de disques du système"
                .to_string(),
        ),
        "layout" => Some(
            "ce découpage du disque (LVM, chiffrement ou autre) n'est pas étendu \
             automatiquement : attribuez l'espace ajouté depuis le système"
                .to_string(),
        ),
        _ => Some(format!("la partition n'a pas pu être étendue : {detail}")),
    };
    set_marker(bundle, reason.as_deref());
    grow_state(bundle)
}

/// PowerShell `-EncodedCommand` : base64 de l'UTF-16 (évite toute règle de guillemets de `cmd`).
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    fv_agent_proto::base64_encode(&bytes)
}

/// Windows : procédure de Microsoft (KB5028997). La partition de récupération n'est supprimée que
/// si elle est la seule derrière `C:` et si `reagentc /disable` a bien remis `Winre.wim` sur `C:`.
const GROW_WINDOWS: &str = r#"$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
$x=New-Object Threading.Mutex($false,'Global\FvDiskGrow')
if(!$x.WaitOne(0)){'FV-DISK busy';exit}
try{
Update-HostStorageCache
$c=Get-Partition -DriveLetter C;$d=$c.DiskNumber
$n=@(Get-Partition -DiskNumber $d|?{$_.Offset -gt $c.Offset})
$tail=(Get-Disk -Number $d).Size-(Get-Partition -DiskNumber $d|%{$_.Offset+$_.Size}|measure -Max).Maximum
$re=0
if($n.Count -and $tail -lt 64MB){'FV-DISK same';exit}
if($n.Count){
if($n.Count -ne 1 -or $n[0].GptType -ne '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'){'FV-DISK blocked';exit}
reagentc /disable|Out-Null
if(!(Test-Path C:\Windows\System32\Recovery\Winre.wim)){reagentc /enable|Out-Null;'FV-DISK blocked';exit}
$re=[Math]::Max($n[0].Size,750MB)
Remove-Partition -DiskNumber $d -PartitionNumber $n[0].PartitionNumber -Confirm:$false
}
$m=(Get-PartitionSupportedSize -DriveLetter C).SizeMax-$re
$m=$m-$m%1MB
$g=$m -gt $c.Size
if($g){Resize-Partition -DriveLetter C -Size $m}
if($re){
$p=New-Partition -DiskNumber $d -UseMaximumSize -GptType '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'
$p|Format-Volume -FileSystem NTFS -Confirm:$false|Out-Null
"select disk $d`nselect partition $($p.PartitionNumber)`ngpt attributes=0x8000000000000001"|diskpart|Out-Null
reagentc /enable|Out-Null
}
if($g){'FV-DISK grown'}else{'FV-DISK same'}
}catch{'FV-DISK error '+$_.Exception.Message}"#;

/// Linux : `sfdisk` (util-linux, présent partout), sans démonter la racine. Une partition d'échange
/// seule derrière la racine est recréée à la fin, avec le même UUID (`/etc/fstab` reste juste).
const GROW_LINUX: &str = r#"export LC_ALL=C PATH=/usr/sbin:/sbin:/usr/bin:/bin
end(){ echo "FV-DISK $*"; exit 0; }
exec 9>/run/fv-disk-grow; flock -n 9 || end busy
src=$(findmnt -nro SOURCE / | head -1); src=${src%%\[*}; fs=$(findmnt -nro FSTYPE / | head -1)
src=$(readlink -f "$src"); b=${src##*/}; s=/sys/class/block
[ -r "$s/$b/partition" ] || end layout
case $fs in ext4|ext3|xfs|btrfs) ;; *) end layout ;; esac
n=$(cat "$s/$b/partition"); disk=$(basename "$(readlink -f "$s/$b/..")"); dev=/dev/$disk
start=$(cat "$s/$b/start"); size=$(cat "$s/$b/size"); total=$(cat "$s/$disk/size")
last=$((start+size)); after=; count=0
for p in "$s/$disk/$disk"*; do
  [ -r "$p/start" ] || continue
  a=$(cat "$p/start"); z=$(cat "$p/size"); [ "$a" -gt "$start" ] || continue
  [ "$z" -gt 2 ] || { count=9; continue; }
  count=$((count+1)); after=${p##*/}; [ $((a+z)) -gt "$last" ] && last=$((a+z))
done
[ $((total-last)) -ge 131072 ] || { [ $count = 0 ] || end same; }
sw=0; err=
if [ $count != 0 ]; then
  [ $count = 1 ] && [ "$(blkid -po value -s TYPE "/dev/$after")" = swap ] || end blocked
  sw=$(cat "$s/$after/size"); sn=$(cat "$s/$after/partition"); su=$(blkid -po value -s UUID "/dev/$after")
  if grep -q "^/dev/$after " /proc/swaps; then swapoff "/dev/$after" || end error swapoff; on=1; fi
fi
sfdisk --relocate gpt-bak-std "$dev" >/dev/null 2>&1
if [ $sw != 0 ]; then sfdisk --no-reread --no-tell-kernel --delete "$dev" "$sn" >/dev/null 2>&1 || end error sfdisk; partx -d --nr "$sn" "$dev" 2>/dev/null; fi
new=$(( (total-2048-sw)/2048*2048 - start ))
if [ $new -gt "$size" ]; then
  if out=$(echo ", $new" | sfdisk --no-reread --no-tell-kernel --force -N "$n" "$dev" 2>&1); then
    partx -u --nr "$n" "$dev" || err=partx
  else err="sfdisk $(echo "$out" | tail -1)"; new=$size; fi
fi
if [ $sw != 0 ]; then
  echo "$((start+new)), $sw, S" | sfdisk --no-reread --no-tell-kernel --force -N "$sn" "$dev" >/dev/null 2>&1 || end error swap
  partx -a --nr "$sn" "$dev"; udevadm settle; mkswap -U "$su" "/dev/$after" >/dev/null || end error mkswap
  [ -z "$on" ] || swapon "/dev/$after"
fi
case $fs in
  ext*) out=$(resize2fs "$src" 2>&1) ;;
  xfs) out=$(xfs_growfs / 2>&1) ;;
  btrfs) out=$(btrfs filesystem resize max / 2>&1) ;;
esac || end error "$(echo "$out" | tail -1)"
[ -z "$err" ] || end error "$err"
[ $new -gt "$size" ] && end grown
end same"#;

impl Manager {
    /// Change vCPU, mémoire et taille du disque d'une VM arrêtée (tout ou rien).
    pub fn update_hardware(&self, name: &str, up: &HardwareUpdate) -> Result<VmInfo, CoreError> {
        let bundle = self.existing_bundle(name)?;
        self.refuse_legacy(&bundle)?;
        let _edit = bundle.edit_lock()?;
        let config = bundle.load()?;
        let mut next = config.clone();
        next.cpus = up.cpus.unwrap_or(next.cpus);
        next.memory_mib = up.memory_mib.unwrap_or(next.memory_mib);
        next.disk_gib = up.disk_gib.unwrap_or(next.disk_gib);
        if next == config {
            return self.info(bundle);
        }
        if self.backend.status(&bundle) != VmState::Stopped {
            return Err(CoreError::Running(name.to_string()));
        }
        // Une seule opération à la fois avec les instantanés (ils clonent le même disque).
        let _lock = crate::snapshot::OpLock::acquire(&bundle, name)?;
        if next.memory_mib != config.memory_mib {
            check_min_memory(next.memory_mib)?;
        }
        next.validate()?;
        if next.disk_gib != config.disk_gib {
            self.grow_disk(&bundle, next.disk_gib)?;
        }
        bundle.save(&next)?;
        self.info(bundle)
    }

    fn grow_disk(&self, bundle: &VmBundle, gib: u64) -> Result<(), CoreError> {
        let path = bundle.raw_disk_path();
        let io = |source| CoreError::Io {
            context: format!("agrandissement du disque {}", path.display()),
            source,
        };
        let f = fs::OpenOptions::new().write(true).open(&path).map_err(io)?;
        let len = f.metadata().map_err(io)?.len();
        // La taille réelle fait foi, pas celle de `config.json`.
        let want = gib.saturating_mul(GIB);
        if want < len {
            return Err(CoreError::Hardware(format!(
                "le disque fait {} Gio et ne peut que grandir : le réduire effacerait des données",
                len.div_ceil(GIB)
            )));
        }
        if gib > MAX_DISK_GIB {
            return Err(CoreError::Hardware(format!(
                "disque trop grand : {gib} Gio (au plus {MAX_DISK_GIB})"
            )));
        }
        if want > len {
            f.set_len(want).map_err(io)?;
            f.sync_all().map_err(io)?;
            set_marker(bundle, Some(""));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, req};

    fn manager(dir: &std::path::Path) -> Manager {
        testutil::manager(dir).0
    }

    fn len(b: &VmBundle) -> u64 {
        fs::metadata(b.raw_disk_path()).unwrap().len()
    }

    #[test]
    fn creation_refuse_memoire_infime_et_nom_a_espaces() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        let mut r = req("petite");
        r.memory_mib = Some(1);
        assert!(m
            .create(r)
            .unwrap_err()
            .to_string()
            .contains("au moins 512"));
        for bad in [" ", "a ", " a"] {
            assert!(m.create(req(bad)).is_err(), "{bad:?}");
        }
        m.create(req("a b")).unwrap();
        assert!(m
            .clone_vm("a b", "  ", Default::default(), &|_| {})
            .is_err());
        assert!(m.find_snapshot("a b", "absent").is_err());
        assert_eq!(m.list().unwrap().len(), 1);
    }

    #[test]
    fn agrandit_sans_jamais_retrecir() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("k")).unwrap();
        let b = m.existing_bundle("k").unwrap();
        assert_eq!(grow_state(&b), GrowState::None);
        let i = m
            .update_hardware(
                "k",
                &HardwareUpdate {
                    cpus: Some(1),
                    memory_mib: Some(1024),
                    disk_gib: Some(3),
                },
            )
            .unwrap();
        assert_eq!(
            (i.config.cpus, i.config.memory_mib, i.config.disk_gib),
            (1, 1024, 3)
        );
        assert_eq!(len(&b), 3 * GIB);
        assert_eq!(grow_state(&b), GrowState::Pending);
        let petit = HardwareUpdate {
            disk_gib: Some(2),
            ..Default::default()
        };
        assert!(matches!(
            m.update_hardware("k", &petit),
            Err(CoreError::Hardware(_))
        ));
        assert_eq!(len(&b), 3 * GIB);
        assert_eq!(b.load().unwrap().disk_gib, 3);
    }

    #[test]
    fn valeurs_refusees_ne_changent_rien() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("k")).unwrap();
        let b = m.existing_bundle("k").unwrap();
        let (avant, taille) = (b.load().unwrap(), len(&b));
        for up in [
            HardwareUpdate {
                cpus: Some(0),
                disk_gib: Some(5),
                ..Default::default()
            },
            HardwareUpdate {
                memory_mib: Some(100),
                disk_gib: Some(5),
                ..Default::default()
            },
            HardwareUpdate {
                memory_mib: Some(u64::MAX),
                ..Default::default()
            },
            HardwareUpdate {
                disk_gib: Some(MAX_DISK_GIB + 1),
                ..Default::default()
            },
        ] {
            assert!(m.update_hardware("k", &up).is_err(), "{up:?}");
        }
        assert_eq!(b.load().unwrap(), avant);
        assert_eq!(len(&b), taille);
        assert_eq!(grow_state(&b), GrowState::None);
    }

    #[test]
    fn compte_rendu_de_l_invite() {
        let d = tempfile::tempdir().unwrap();
        let m = manager(d.path());
        m.create(req("k")).unwrap();
        let b = m.existing_bundle("k").unwrap();
        assert_eq!(grow_command(&b, true), None);
        set_marker(&b, Some(""));
        assert!(grow_command(&b, true).unwrap().contains("sfdisk"));
        // Limite de la ligne de commande de `cmd.exe`.
        assert!(grow_command(&b, false).unwrap().len() < 8000);
        assert!(matches!(
            grow_finished(&b, "bruit\r\nFV-DISK blocked\r\n"),
            GrowState::Failed(_)
        ));
        // Un refus est retenté à la connexion suivante.
        assert!(grow_command(&b, false).is_some());
        assert!(matches!(grow_finished(&b, ""), GrowState::Failed(_)));
        assert_eq!(grow_finished(&b, "FV-DISK grown"), GrowState::None);
    }
}
