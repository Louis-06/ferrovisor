//! Fichiers de réponses des installateurs (preseed, autoinstall, kickstart) et script de fin
//! d'installation, générés à partir de valeurs **déjà validées** : aucune n'est échappée, toutes
//! sont refusées si elles sortent de leur liste blanche ([`Plan::validate`]). Le mot de passe n'y
//! figure que haché (SHA-512 crypt) ; jamais en clair, jamais sur la ligne de commande du noyau.

use fv_agent_proto::regional::Regional;

use super::{invalid, safe_token, validate_hash, validate_hostname, Installer};
use crate::cloudinit::{validate_username, DesktopSeed};
use crate::ImageError;

/// Marqueur écrit sur la console série par l'installateur : l'hôte le lit dans `serial.log`.
pub const SENTINEL: &str = "FVINSTALL:";

/// Ce que l'installation doit produire.
pub struct Plan<'a> {
    pub installer: Installer,
    pub hostname: &'a str,
    pub username: &'a str,
    /// Hachage `$6$…`.
    pub password_hash: &'a str,
    pub regional: &'a Regional,
    pub desktop: Option<DesktopSeed<'a>>,
    /// L'agent Ferrovisor est dans le média (`fv-agent`).
    pub agent: bool,
    /// Étiquette de l'ISO de l'installateur (Fedora : `inst.stage2=hd:LABEL=`).
    pub iso_label: &'a str,
}

impl Plan<'_> {
    pub fn validate(&self) -> Result<(), ImageError> {
        validate_username(self.username)?;
        validate_hostname(self.hostname)?;
        validate_hash(self.password_hash)?;
        // Les réglages régionaux sont revalidés : la structure est publique.
        Regional::new(
            &self.regional.locale,
            &self.regional.timezone,
            &self.regional.keyboard,
            &self.regional.variant,
        )
        .map_err(invalid)?;
        if let Some(d) = &self.desktop {
            if !matches!(d.kind, "gnome" | "xfce") {
                return Err(invalid(format!("bureau inconnu : {:?}", d.kind)));
            }
            safe_token("clavier du bureau", d.keyboard)?;
            if !self.agent {
                return Err(invalid(
                    "un bureau est installé par l'agent Linux, absent du média",
                ));
            }
        }
        if self.installer == Installer::Fedora {
            safe_token("étiquette de l'ISO", self.iso_label)?;
            if self.iso_label.contains(',') || self.iso_label.contains('/') {
                return Err(invalid("étiquette d'ISO inutilisable dans inst.stage2"));
            }
        }
        Ok(())
    }

    /// Arguments de `fv-agent target-setup` (hors `--root`), tous validés.
    pub fn target_args(&self) -> String {
        let r = self.regional;
        let mut a = format!(
            "--user {} --locale {} --keyboard {}",
            self.username, r.locale, r.keyboard
        );
        if !r.variant.is_empty() {
            a.push_str(&format!(" --variant {}", r.variant));
        }
        if let Some(d) = &self.desktop {
            a.push_str(&format!(
                " --desktop {} --desktop-keyboard {}",
                d.kind, d.keyboard
            ));
            if !d.autologin {
                a.push_str(" --no-autologin");
            }
        }
        a
    }
}

fn country_of(locale: &str) -> &str {
    locale
        .split(['_', '.'])
        .nth(1)
        .filter(|c| c.len() == 2)
        .unwrap_or("US")
}

/// `fv.sh` : lancé par l'installateur (début, partitionnement, fin). Écrit sur le port série les
/// lignes `FVINSTALL: …` que l'hôte lit, et, à la fin, installe l'agent dans le système cible.
/// `late CIBLE` : `/target` (Debian, Kali, Ubuntu) ou `/mnt/sysimage` (Fedora).
pub fn fv_script(p: &Plan<'_>) -> String {
    let debian_like = matches!(p.installer, Installer::Debian | Installer::Kali);
    // Étape `part` (partitionnement) : le média est détecté (les pilotes de disque optique sont
    // chargés, ce qui n'est pas le cas pendant `early`) et `/cdrom` est déjà monté sur l'ISO.
    // Debian et Kali : `apt-setup` examine le premier lecteur de disque optique (`/dev/sr0`) comme
    // média d'installation et échoue (boîte « apt configuration problem ») si c'est le média de
    // réponses. L'agent est donc copié en mémoire dès le début, puis ce lecteur est retiré du
    // noyau (`/sys/block/srN/device/delete`) : l'installateur ne voit plus que l'ISO.
    let stage = if debian_like && p.agent {
        "\x20 m=/tmp/fvmedia\n\
\x20 mkdir -p \"$m\"\n\
\x20 for d in /dev/disk/by-label/{L} /dev/sr0 /dev/sr1 /dev/sr2 /dev/sr3; do\n\
\x20   [ -x /tmp/fv-agent ] && break\n\
\x20   [ -b \"$d\" ] || continue\n\
\x20   mount -t iso9660 -o ro \"$d\" \"$m\" 2>/dev/null || continue\n\
\x20   if [ -f \"$m/fv-agent\" ]; then\n\
\x20     cp \"$m/fv-agent\" /tmp/fv-agent && chmod 755 /tmp/fv-agent\n\
\x20     umount \"$m\" 2>/dev/null\n\
\x20     real=$(readlink -f \"$d\" 2>/dev/null || echo \"$d\")\n\
\x20     echo 1 > \"/sys/block/${real##*/}/device/delete\" 2>/dev/null\n\
\x20     break\n\
\x20   fi\n\
\x20   umount \"$m\" 2>/dev/null\n\
\x20 done\n"
            .replace("{L}", p.installer.media_label())
    } else {
        String::new()
    };
    let setup = if p.agent {
        format!(
            "  if [ -n \"$ok\" ] && \"$agent\" target-setup --root \"$t\" {args}; then\n\
             \x20   :\n\
             \x20 else\n\
             \x20   umount \"$m\" 2>/dev/null\n\
             \x20   say result=fail:agent\n\
             \x20   exit 1\n\
             \x20 fi\n",
            args = p.target_args()
        )
    } else {
        "  :\n".to_string()
    };
    format!(
        "#!/bin/sh\n\
# Généré par Ferrovisor (étape 16f). Aucun secret ici.\n\
say() {{\n\
\x20 for tty in /dev/ttyAMA0 /dev/console; do\n\
\x20   if echo \"{S} $1\" > $tty 2>/dev/null; then return 0; fi\n\
\x20 done\n\
\x20 return 0\n\
}}\n\
case \"$1\" in\n\
early) say stage=start ;;\n\
part)\n\
\x20 say stage=partition\n\
{stage}\
\x20 ;;\n\
fail) say result=fail ;;\n\
late)\n\
\x20 t=\"${{2:-/target}}\"\n\
\x20 say stage=agent\n\
\x20 m=/tmp/fvmedia\n\
\x20 mkdir -p \"$m\"\n\
\x20 ok=\n\
\x20 agent=\"$m/fv-agent\"\n\
\x20 if [ -x /tmp/fv-agent ]; then\n\
\x20   ok=1\n\
\x20   agent=/tmp/fv-agent\n\
\x20 else\n\
\x20   for d in /dev/disk/by-label/{L} /dev/sr0 /dev/sr1 /dev/sr2 /dev/sr3; do\n\
\x20     [ -b \"$d\" ] || continue\n\
\x20     mount -t iso9660 -o ro \"$d\" \"$m\" 2>/dev/null || continue\n\
\x20     if [ -f \"$m/fv-agent\" ]; then ok=1; break; fi\n\
\x20     umount \"$m\" 2>/dev/null\n\
\x20   done\n\
\x20 fi\n\
{setup}\
\x20 # Carte réseau : son nom (enp0sN) dépend de l'emplacement PCI, qui change quand les lecteurs\n\
\x20 # optiques disparaissent au redémarrage (enp0s5 dans l'installateur, enp0s4 ensuite) : la\n\
\x20 # configuration réseau écrite par l'installateur ne s'appliquerait plus. On fige le nom de\n\
\x20 # l'installateur par le pilote (virtio_net), pas par l'adresse MAC : un clone, qui reçoit\n\
\x20 # une autre MAC, garde son réseau.\n\
\x20 for n in /sys/class/net/*; do\n\
\x20   i=\"${{n##*/}}\"\n\
\x20   case \"$i\" in lo|*[!a-z0-9]*) continue ;; esac\n\
\x20   drv=$(readlink \"$n/device/driver\" 2>/dev/null)\n\
\x20   drv=\"${{drv##*/}}\"\n\
\x20   case \"$drv\" in ''|*[!a-z0-9_]*) continue ;; esac\n\
\x20   mkdir -p \"$t/etc/systemd/network\"\n\
\x20   printf '[Match]\\nDriver=%s\\n\\n[Link]\\nName=%s\\n' \"$drv\" \"$i\" > \"$t/etc/systemd/network/10-ferrovisor-nic.link\"\n\
\x20   break\n\
\x20 done\n\
\x20 # OpenSSH installé : actif au démarrage (Kali l'installe mais le laisse désactivé).\n\
\x20 for u in ssh sshd; do\n\
\x20   for d in usr/lib lib; do\n\
\x20     if [ -e \"$t/$d/systemd/system/$u.service\" ]; then\n\
\x20       chroot \"$t\" systemctl enable \"$u.service\" >/dev/null 2>&1\n\
\x20       break\n\
\x20     fi\n\
\x20   done\n\
\x20 done\n\
\x20 # SELinux (Fedora) : étiquettes des fichiers posés depuis l'extérieur du système.\n\
\x20 if [ -x \"$t/usr/sbin/restorecon\" ]; then\n\
\x20   chroot \"$t\" /usr/sbin/restorecon -RF /usr/local/sbin /etc/systemd/system /etc/systemd/network /etc/ferrovisor /var/lib/ferrovisor /etc/xdg/autostart 2>/dev/null\n\
\x20 fi\n\
\x20 umount \"$m\" 2>/dev/null\n\
\x20 rm -f /tmp/fv-agent\n\
\x20 say result=ok ;;\n\
esac\n\
exit 0\n",
        S = SENTINEL,
        L = p.installer.media_label(),
        stage = stage,
        setup = setup
    )
}

/// `preseed.cfg` (Debian et Kali).
pub fn preseed(p: &Plan<'_>) -> Result<String, ImageError> {
    p.validate()?;
    let r = p.regional;
    let (host, dir) = if p.installer == Installer::Kali {
        ("http.kali.org", "/kali")
    } else {
        ("deb.debian.org", "/debian")
    };
    // Kali : pas de dépôt « security » ni « updates » de Debian (apt-setup en proposerait un
    // inexistant pour `kali-rolling` : « Cannot access repository », constaté à l'étape 16f).
    let services = if p.installer == Installer::Kali {
        "d-i apt-setup/services-select multiselect\n"
    } else {
        ""
    };
    let tasks = if p.installer == Installer::Kali {
        ""
    } else {
        "standard"
    };
    let variant = if r.variant.is_empty() {
        String::new()
    } else {
        format!(
            "d-i keyboard-configuration/variantcode string {}\n",
            r.variant
        )
    };
    Ok(format!(
        "# Généré par Ferrovisor (étape 16f). Mot de passe : hachage SHA-512, jamais en clair.\n\
         d-i debian-installer/locale string {locale}\n\
         # Langue de l'installateur : `en` (la console série n'offre que C et English ; une autre\n\
         # langue serait ignorée et la question posée). La langue du système installé est celle de `locale`.\n\
         d-i debian-installer/language string en\n\
         d-i debian-installer/country string {country}\n\
         d-i keyboard-configuration/xkb-keymap select {kb}\n\
         d-i keyboard-configuration/layoutcode string {kb}\n\
         {variant}\
         d-i console-setup/ask_detect boolean false\n\
         d-i netcfg/choose_interface select auto\n\
         d-i netcfg/get_hostname string {host_name}\n\
         d-i netcfg/hostname string {host_name}\n\
         d-i netcfg/get_domain string\n\
         d-i netcfg/wireless_wep string\n\
         d-i hw-detect/load_firmware boolean false\n\
         d-i mirror/country string manual\n\
         d-i mirror/http/hostname string {mirror}\n\
         d-i mirror/http/directory string {mdir}\n\
         d-i mirror/http/proxy string\n\
         d-i passwd/root-login boolean false\n\
         d-i passwd/make-user boolean true\n\
         d-i passwd/user-fullname string {user}\n\
         d-i passwd/username string {user}\n\
         d-i passwd/user-password-crypted password {hash}\n\
         d-i user-setup/allow-password-weak boolean true\n\
         d-i user-setup/encrypt-home boolean false\n\
         d-i clock-setup/utc boolean true\n\
         d-i clock-setup/ntp boolean true\n\
         d-i time/zone string {tz}\n\
         d-i partman-auto/method string regular\n\
         d-i partman-auto/choose_recipe select atomic\n\
         d-i partman/default_filesystem string ext4\n\
         d-i partman-partitioning/confirm_write_new_label boolean true\n\
         d-i partman/choose_partition select finish\n\
         d-i partman/confirm boolean true\n\
         d-i partman/confirm_nooverwrite boolean true\n\
         d-i partman-md/device_remove_md boolean true\n\
         d-i partman-lvm/device_remove_lvm boolean true\n\
         d-i partman-lvm/confirm boolean true\n\
         d-i partman-lvm/confirm_nooverwrite boolean true\n\
         d-i apt-setup/cdrom/set-first boolean false\n\
         d-i apt-setup/use_mirror boolean true\n\
         {services}\
         tasksel tasksel/first multiselect {tasks}\n\
         d-i pkgsel/include string openssh-server\n\
         d-i pkgsel/upgrade select none\n\
         popularity-contest popularity-contest/participate boolean false\n\
         d-i grub-installer/only_debian boolean true\n\
         d-i grub-installer/with_other_os boolean false\n\
         d-i grub-installer/force-efi-extra-removable boolean true\n\
         d-i preseed/early_command string sh /fv.sh early\n\
         d-i partman/early_command string sh /fv.sh part\n\
         d-i preseed/late_command string sh /fv.sh late /target\n\
         d-i debian-installer/exit/poweroff boolean true\n\
         d-i finish-install/reboot_in_progress note\n",
        locale = r.locale,
        country = country_of(&r.locale),
        kb = r.keyboard,
        host_name = p.hostname,
        mirror = host,
        mdir = dir,
        user = p.username,
        hash = p.password_hash,
        tz = r.timezone,
        tasks = tasks,
        services = services,
    ))
}

/// `user-data` de l'autoinstall d'Ubuntu Server (média `cidata`).
pub fn autoinstall(p: &Plan<'_>) -> Result<String, ImageError> {
    p.validate()?;
    let r = p.regional;
    let variant = if r.variant.is_empty() {
        String::new()
    } else {
        format!("    variant: {}\n", r.variant)
    };
    Ok(format!(
        "#cloud-config\n\
         autoinstall:\n\
         \x20 version: 1\n\
         \x20 locale: {locale}\n\
         \x20 keyboard:\n\
         \x20   layout: {kb}\n\
         {variant_x}\
         \x20 timezone: {tz}\n\
         \x20 identity:\n\
         \x20   realname: {user}\n\
         \x20   username: {user}\n\
         \x20   hostname: {host}\n\
         \x20   password: '{hash}'\n\
         \x20 ssh:\n\
         \x20   install-server: true\n\
         \x20   allow-pw: true\n\
         \x20 storage:\n\
         \x20   layout:\n\
         \x20     name: direct\n\
         \x20 refresh-installer:\n\
         \x20   update: false\n\
         \x20 apt:\n\
         \x20   fallback: offline-install\n\
         \x20 early-commands:\n\
         \x20   - \"echo '{s} stage=start' > /dev/ttyAMA0 || true\"\n\
         \x20 late-commands:\n\
         \x20   - \"mkdir -p /fvm && mount -o ro /dev/disk/by-label/cidata /fvm && sh /fvm/fv.sh late /target\"\n\
         \x20 error-commands:\n\
         \x20   - \"echo '{s} result=fail' > /dev/ttyAMA0 || true\"\n\
         \x20 shutdown: poweroff\n",
        locale = r.locale,
        kb = r.keyboard,
        variant_x = variant,
        tz = r.timezone,
        user = p.username,
        host = p.hostname,
        hash = p.password_hash,
        s = SENTINEL,
    ))
}

/// `ks.cfg` de Fedora (volume `OEMDRV`).
pub fn kickstart(p: &Plan<'_>) -> Result<String, ImageError> {
    p.validate()?;
    let r = p.regional;
    let layout = if r.variant.is_empty() {
        r.keyboard.clone()
    } else {
        format!("{} ({})", r.keyboard, r.variant)
    };
    Ok(format!(
        "# Généré par Ferrovisor (étape 16f). Mot de passe : hachage SHA-512, jamais en clair.\n\
         text\n\
         lang {locale}\n\
         keyboard --xlayouts='{layout}'\n\
         timezone {tz} --utc\n\
         network --bootproto=dhcp --device=link --activate --hostname={host}\n\
         rootpw --lock\n\
         user --name={user} --groups=wheel --iscrypted --password={hash} --gecos={user}\n\
         firstboot --disabled\n\
         eula --agreed\n\
         selinux --enforcing\n\
         firewall --enabled --service=ssh\n\
         services --enabled=sshd\n\
         zerombr\n\
         clearpart --all --initlabel\n\
         autopart\n\
         poweroff\n\
         \n\
         %packages\n\
         @core\n\
         openssh-server\n\
         sudo\n\
         %end\n\
         \n\
         %pre --erroronfail\n\
         echo '{s} stage=start' > /dev/ttyAMA0 || true\n\
         %end\n\
         \n\
         %post --nochroot\n\
         mkdir -p /fvm\n\
         for d in /dev/disk/by-label/OEMDRV /dev/sr0 /dev/sr1 /dev/sr2 /dev/sr3; do\n\
         \x20 [ -b \"$d\" ] || continue\n\
         \x20 mount -t iso9660 -o ro \"$d\" /fvm 2>/dev/null || continue\n\
         \x20 [ -f /fvm/fv.sh ] && break\n\
         \x20 umount /fvm 2>/dev/null\n\
         done\n\
         sh /fvm/fv.sh late /mnt/sysimage || {{ echo '{s} result=fail' > /dev/ttyAMA0; exit 1; }}\n\
         %end\n\
         \n\
         %onerror\n\
         echo '{s} result=fail' > /dev/ttyAMA0 || true\n\
         %end\n",
        locale = r.locale,
        layout = layout,
        tz = r.timezone,
        host = p.hostname,
        user = p.username,
        hash = p.password_hash,
        s = SENTINEL,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypt::hash_password;

    pub fn reg() -> Regional {
        Regional::new("fr_FR.UTF-8", "Europe/Paris", "fr", "").unwrap()
    }

    fn plan<'a>(i: Installer, hash: &'a str, r: &'a Regional) -> Plan<'a> {
        Plan {
            installer: i,
            hostname: "vm-test",
            username: "louis",
            password_hash: hash,
            regional: r,
            desktop: Some(DesktopSeed {
                kind: "gnome",
                keyboard: "fr",
                autologin: true,
            }),
            agent: true,
            iso_label: "Fedora-E-dvd-aarch64-45",
        }
    }

    #[test]
    fn script_est_du_sh_valide_et_say_ne_masque_pas_la_cible() {
        // `say` ne doit pas réutiliser `t` (la cible) : sinon `late` installerait dans /dev/ttyAMA0
        // (défaut constaté sur Debian, étape 16f).
        let r = reg();
        for i in [
            Installer::Debian,
            Installer::Kali,
            Installer::Ubuntu,
            Installer::Fedora,
        ] {
            let sh = fv_script(&plan(i, "x", &r));
            assert!(!sh.contains("for t in"), "{sh}");
            assert!(sh.contains("10-ferrovisor-nic.link"), "{sh}");
            let d = tempfile::tempdir().unwrap();
            let f = d.path().join("fv.sh");
            std::fs::write(&f, &sh).unwrap();
            let ok = std::process::Command::new("sh")
                .arg("-n")
                .arg(&f)
                .status()
                .unwrap();
            assert!(ok.success(), "syntaxe sh invalide pour {i:?}");
        }
    }

    #[test]
    fn jamais_de_mot_de_passe_en_clair() {
        let secret = "Tr0ub4dor&3-secret";
        let h = hash_password(secret);
        let r = reg();
        for i in [
            Installer::Debian,
            Installer::Kali,
            Installer::Ubuntu,
            Installer::Fedora,
        ] {
            let p = plan(i, &h, &r);
            let texts = [
                preseed(&p).unwrap(),
                autoinstall(&p).unwrap(),
                kickstart(&p).unwrap(),
                fv_script(&p),
            ];
            for t in texts {
                assert!(!t.contains(secret));
            }
        }
        assert!(preseed(&plan(Installer::Debian, &h, &r))
            .unwrap()
            .contains(&h));
        assert!(autoinstall(&plan(Installer::Ubuntu, &h, &r))
            .unwrap()
            .contains(&format!("'{h}'")));
        assert!(kickstart(&plan(Installer::Fedora, &h, &r))
            .unwrap()
            .contains(&h));
    }

    #[test]
    fn valeurs_refusees_sans_echappement() {
        let h = hash_password("x");
        let r = reg();
        let mut p = plan(Installer::Debian, &h, &r);
        for bad in ["a b", "a;b", "$(id)", "x\ny", "A", "-x", "x'y", ""] {
            p.hostname = bad;
            assert!(preseed(&p).is_err(), "hôte {bad:?}");
        }
        p.hostname = "ok";
        for bad in ["root", "a b", "a\nb", "x;rm", "Louis", "$x", "a`b"] {
            p.username = bad;
            assert!(preseed(&p).is_err(), "compte {bad:?}");
        }
        p.username = "louis";
        for bad in ["", "$6$x", "$6$salt$short", "plain", "$6$s$a'b"] {
            p.password_hash = bad;
            assert!(preseed(&p).is_err(), "hachage {bad:?}");
        }
        p.password_hash = &h;
        let mut evil = reg();
        evil.timezone = "Europe/Paris\nd-i x".into();
        p.regional = &evil;
        assert!(preseed(&p).is_err());
        let mut evil = reg();
        evil.locale = "fr_FR.UTF-8; reboot".into();
        p.regional = &evil;
        assert!(kickstart(&p).is_err());
    }

    #[test]
    fn contenu_principal() {
        let h = hash_password("x");
        let r = Regional::new("fr_FR.UTF-8", "Europe/Paris", "fr", "mac").unwrap();
        let p = plan(Installer::Debian, &h, &r);
        let t = preseed(&p).unwrap();
        for l in [
            "d-i passwd/root-login boolean false",
            "d-i debian-installer/exit/poweroff boolean true",
            "d-i time/zone string Europe/Paris",
            "d-i keyboard-configuration/variantcode string mac",
            "d-i netcfg/get_hostname string vm-test",
            "d-i mirror/http/hostname string deb.debian.org",
        ] {
            assert!(t.contains(l), "{l}");
        }
        assert!(preseed(&plan(Installer::Kali, &h, &r))
            .unwrap()
            .contains("http.kali.org"));
        let k = kickstart(&plan(Installer::Fedora, &h, &r)).unwrap();
        assert!(k.contains("rootpw --lock") && k.contains("poweroff") && k.contains("'fr (mac)'"));
        assert!(k.contains("timezone Europe/Paris --utc"));
        let a = autoinstall(&plan(Installer::Ubuntu, &h, &r)).unwrap();
        assert!(a.starts_with("#cloud-config\nautoinstall:\n  version: 1\n"));
        assert!(a.contains("shutdown: poweroff") && a.contains("install-server: true"));
        assert!(a.contains("    variant: mac"), "{a}");
        let s = fv_script(&p);
        assert!(s.contains("target-setup --root \"$t\" --user louis --locale fr_FR.UTF-8 --keyboard fr --variant mac --desktop gnome --desktop-keyboard fr"));
    }

    #[test]
    fn bureau_sans_agent_refuse() {
        let h = hash_password("x");
        let r = reg();
        let mut p = plan(Installer::Ubuntu, &h, &r);
        p.agent = false;
        assert!(autoinstall(&p).is_err());
        p.desktop = None;
        assert!(autoinstall(&p).is_ok());
    }
}
