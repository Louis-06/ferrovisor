//! Transfert de fichiers Mac → Windows par glisser-déposer (phase 4a), côté hôte.
//!
//! Chaque dépôt est cloné dans `<bundle>/shares/transfer/<id>/` (voir `sharing`), partage Samba
//! `FerrovisorTransfer` en lecture seule vu de Windows. Le clonage APFS (`clonefile(2)`) est
//! instantané et ne consomme aucune place disque, y compris pour un dossier (cloné récursivement
//! d'un coup, liens symboliques non suivis). Si le clonage échoue (autre volume, système de
//! fichiers sans clones), la copie ordinaire prend le relais.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use fv_config::VmBundle;

use crate::sharing::{self, ShareLayout, TRANSFER_SHARE};
use crate::BackendError;

/// Âge au-delà duquel un dépôt oublié est supprimé (au démarrage de la VM et à chaque dépôt).
pub const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// Marge après l'accusé de l'agent avant de supprimer un dépôt : l'agent répond quand l'Explorateur
/// commence à copier, et un gros dossier peut lui prendre longtemps. Le dépôt est un clone (APFS) : le
/// garder ne coûte presque rien.
pub const DROP_MARGIN: Duration = Duration::from_secs(2 * 3600);
/// Longueur d'un identifiant de dépôt (caractères hexadécimaux).
pub const ID_LEN: usize = 16;

/// `CLONE_NOFOLLOW` de `<sys/clonefile.h>` : un lien symbolique est cloné en tant que tel.
const CLONE_NOFOLLOW: u32 = 0x0001;

/// Un dépôt préparé : les éléments sont dans le partage, prêts à être annoncés à l'agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropTicket {
    pub id: String,
    /// Chemins UNC complets, tels que vus de Windows, un par élément déposé.
    pub unc_paths: Vec<String>,
}

/// Comment un élément est arrivé dans le partage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transferred {
    /// `clonefile` : instantané, aucune place disque.
    Cloned,
    /// Copie ordinaire (clonage impossible).
    Copied,
}

fn err(msg: impl Into<String>) -> BackendError {
    BackendError::Share(msg.into())
}

// ---------------------------------------------------------------------------------------------
// Identifiants et noms.

/// Identifiant aléatoire de dépôt : 16 caractères hexadécimaux minuscules.
pub fn new_id() -> Result<String, BackendError> {
    let mut buf = [0u8; ID_LEN / 2];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| BackendError::io("lecture de /dev/urandom", e))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// `true` pour un nom de dossier de dépôt produit par [`new_id`].
pub fn is_drop_id(name: &str) -> bool {
    name.len() == ID_LEN && name.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// Nom utilisable côté Windows : les caractères interdits (`< > : " / \ | ? *`, contrôles) et un
/// point ou une espace final deviennent `_`, un nom réservé (`CON`, `NUL`, `COM1`…) est préfixé
/// de `_`. Un nom ordinaire est inchangé.
pub fn windows_safe_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
        s.push('_');
    }
    if s.is_empty() {
        return "sans nom".into();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        s.insert(0, '_');
    }
    s
}

/// Nom libre dans `taken` (comparaison insensible à la casse, comme Windows) : « a.txt » puis
/// « a (2).txt », « a (3).txt »… Le nom retenu est ajouté à `taken`.
pub fn unique_name(name: &str, taken: &mut HashSet<String>) -> String {
    let key = |n: &str| n.to_lowercase();
    if taken.insert(key(name)) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 2.. {
        let candidate = format!("{stem} ({n}){ext}");
        if taken.insert(key(&candidate)) {
            return candidate;
        }
    }
    unreachable!()
}

/// Chemin UNC d'un élément d'un dépôt, vu de Windows.
pub fn unc_path(id: &str, name: &str) -> String {
    format!(r"{}\{id}\{name}", sharing::unc(TRANSFER_SHARE))
}

/// Convertit une URL `file://` (ou un chemin absolu, laissé tel quel) en chemin. Le
/// pourcentage-encodage est décodé en UTF-8 ; seul l'hôte vide ou `localhost` est accepté.
pub fn file_url_to_path(input: &str) -> Result<PathBuf, BackendError> {
    let Some(rest) = input.strip_prefix("file://") else {
        return if input.starts_with('/') {
            Ok(PathBuf::from(input))
        } else {
            Err(err(format!("ni URL de fichier ni chemin absolu : {input}")))
        };
    };
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(i) if rest[..i].eq_ignore_ascii_case("localhost") => &rest[i..],
        _ => return Err(err(format!("URL de fichier non locale : {input}"))),
    };
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = path
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| err(format!("pourcentage-encodage invalide : {input}")))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    if out.contains(&0) {
        return Err(err("octet nul dans le chemin"));
    }
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&out)))
}

// ---------------------------------------------------------------------------------------------
// Clonage et copie.

/// `clonefile(2)` de `src` vers `dst` (qui ne doit pas exister) ; liens symboliques non suivis.
pub fn clonefile(src: &Path, dst: &Path) -> std::io::Result<()> {
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (s, d) = (c(src)?, c(dst)?);
    // SAFETY: deux chaînes C valides, terminées par NUL, le temps de l'appel.
    let rc = unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Copie ordinaire récursive : fichiers par blocs de 1 Mio (`progress` reçoit les octets copiés),
/// dossiers récursifs, liens symboliques recréés tels quels (jamais suivis), droits conservés.
/// Les fichiers spéciaux (sockets, tubes) sont ignorés.
pub fn copy_recursive(
    src: &Path,
    dst: &Path,
    progress: &mut dyn FnMut(u64),
) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    let ty = meta.file_type();
    if ty.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)
    } else if ty.is_dir() {
        // Dossier créé modifiable le temps de la copie ; droits d'origine rétablis ensuite.
        fs::create_dir(dst)?;
        fs::set_permissions(dst, fs::Permissions::from_mode(0o700))?;
        let mut names: Vec<_> = fs::read_dir(src)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for n in names {
            copy_recursive(&src.join(&n), &dst.join(&n), progress)?;
        }
        fs::set_permissions(
            dst,
            fs::Permissions::from_mode(meta.permissions().mode() & 0o7777),
        )
    } else if ty.is_file() {
        let mut input = File::open(src)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            progress(n as u64);
        }
        fs::set_permissions(
            dst,
            fs::Permissions::from_mode(meta.permissions().mode() & 0o7777),
        )
    } else {
        Ok(())
    }
}

/// Place `src` en `dst` : clonage, sinon copie ordinaire. `cloner` est injectable pour les tests.
pub fn transfer_item_with(
    src: &Path,
    dst: &Path,
    cloner: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    progress: &mut dyn FnMut(u64),
) -> Result<Transferred, BackendError> {
    match cloner(src, dst) {
        Ok(()) => return Ok(Transferred::Cloned),
        Err(e) => {
            tracing::debug!(
                "clonefile {} → {} : {e} ; copie ordinaire",
                src.display(),
                dst.display()
            );
            // Reste d'un clonage partiel : on repart d'un emplacement vide.
            let _ = remove_tree(dst);
        }
    }
    copy_recursive(src, dst, progress)
        .map(|()| Transferred::Copied)
        .map_err(|e| {
            let _ = remove_tree(dst);
            BackendError::io(format!("copie de {}", src.display()), e)
        })
}

/// `chmod` qui ne suit jamais un lien (l'invité peut en poser un entre le contrôle et l'appel).
fn chmod_nofollow(path: &Path, mode: u32) -> std::io::Result<()> {
    let c = c_path(path)?;
    // SAFETY: chemin C valide.
    let r = unsafe {
        libc::fchmodat(
            libc::AT_FDCWD,
            c.as_ptr(),
            mode as libc::mode_t,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn c_path(path: &Path) -> std::io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

/// Supprime un dossier (ou fichier) sans suivre les liens, y compris des dossiers sans droit
/// d'écriture (clones de dossiers en lecture seule).
pub fn remove_tree(path: &Path) -> std::io::Result<()> {
    fn unlock(p: &Path) {
        let Ok(meta) = fs::symlink_metadata(p) else {
            return;
        };
        if meta.is_dir() {
            let _ = chmod_nofollow(p, 0o700);
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    unlock(&e.path());
                }
            }
        }
    }
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => {
            unlock(path);
            fs::remove_dir_all(path)
        }
        Ok(_) => fs::remove_file(path),
    }
}

/// Prépare un dépôt dans `transfer_root` : crée `<id>/` (0700) et y place chaque source sous son
/// nom d'origine (rendu valide pour Windows, collisions numérotées). Renvoie le ticket et, pour
/// chaque élément, la manière dont il est arrivé. En cas d'échec, le dépôt est supprimé.
pub fn prepare_drop_in(
    transfer_root: &Path,
    sources: &[PathBuf],
    cloner: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    progress: &mut dyn FnMut(u64),
) -> Result<(DropTicket, Vec<Transferred>), BackendError> {
    if sources.is_empty() {
        return Err(err("aucun fichier à transférer"));
    }
    let root = transfer_root.canonicalize().map_err(|e| {
        BackendError::io(
            format!("dossier de transfert {}", transfer_root.display()),
            e,
        )
    })?;
    for s in sources {
        if !s.is_absolute() {
            return Err(err(format!("chemin non absolu : {}", s.display())));
        }
        fs::symlink_metadata(s).map_err(|e| BackendError::io(format!("{}", s.display()), e))?;
        // Jamais le partage de transfert lui-même (récursion, fuite d'un autre dépôt).
        if s.canonicalize().is_ok_and(|c| c.starts_with(&root)) {
            return Err(err(format!(
                "{} se trouve dans le dossier de transfert",
                s.display()
            )));
        }
        if s.file_name().is_none() {
            return Err(err(format!("élément sans nom : {}", s.display())));
        }
    }
    let id = new_id()?;
    let dir = root.join(&id);
    fs::create_dir(&dir)
        .map_err(|e| BackendError::io(format!("création de {}", dir.display()), e))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let result = (|| {
        let mut taken = HashSet::new();
        let mut unc_paths = Vec::new();
        let mut how = Vec::new();
        for s in sources {
            let raw = s.file_name().unwrap_or_default().to_string_lossy();
            let name = unique_name(&windows_safe_name(&raw), &mut taken);
            how.push(transfer_item_with(s, &dir.join(&name), cloner, progress)?);
            unc_paths.push(unc_path(&id, &name));
        }
        Ok((
            DropTicket {
                id: id.clone(),
                unc_paths,
            },
            how,
        ))
    })();
    if result.is_err() {
        let _ = remove_tree(&dir);
    }
    result
}

/// Prépare le dépôt de `inputs` (URL `file://` ou chemins absolus) dans le partage de transfert
/// de la VM.
pub fn prepare_drop(bundle: &VmBundle, inputs: &[String]) -> Result<DropTicket, BackendError> {
    let sources = inputs
        .iter()
        .map(|s| file_url_to_path(s))
        .collect::<Result<Vec<_>, _>>()?;
    let root = ShareLayout::new(bundle).transfer_dir();
    fs::create_dir_all(&root)
        .map_err(|e| BackendError::io(format!("création de {}", root.display()), e))?;
    let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));
    prepare_drop_in(&root, &sources, &clonefile, &mut |_| {}).map(|(t, _)| t)
}

// ---------------------------------------------------------------------------------------------
// Boîte d'envoi (phase 4b) : fichiers de Windows vers le Mac.

/// Un nom d'élément annoncé par l'agent : un seul composant, jamais un chemin (l'agent est dans
/// un invité : ses réponses ne sont pas dignes de confiance).
pub fn validate_export_name(name: &str) -> Result<(), BackendError> {
    let bad = name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']);
    if bad {
        Err(err(format!("nom d'élément exporté refusé : « {name} »")))
    } else {
        Ok(())
    }
}

/// Dossier `<id>/` d'un export dans `outbox_root` (identifiant valide uniquement).
pub fn export_dir(outbox_root: &Path, id: &str) -> Result<PathBuf, BackendError> {
    if !is_drop_id(id) {
        return Err(err(format!("identifiant d'export invalide : {id}")));
    }
    Ok(outbox_root.join(id))
}

/// Dossier voisin de la boîte d'envoi, que l'invité ne voit pas : les éléments y sont mis à l'abri
/// avant d'être contrôlés.
fn received_root(outbox_root: &Path) -> PathBuf {
    outbox_root.with_file_name("outbox-recus")
}

/// Ouvre un dossier sans suivre de lien au dernier composant.
fn open_dir_at(parent: Option<&OwnedFd>, name: &Path) -> std::io::Result<OwnedFd> {
    let c = c_path(name)?;
    let at = parent.map_or(libc::AT_FDCWD, |p| p.as_raw_fd());
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: chemin C valide ; le descripteur ouvert est aussitôt possédé.
    unsafe {
        let fd = libc::openat(at, c.as_ptr(), flags);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Élément `name` de l'export `id`, prêt à être livré : sorti de la boîte d'envoi, contrôlé, marqué
/// en quarantaine. Un second appel rend le même chemin.
///
/// La boîte d'envoi est un dossier que l'invité modifie à tout moment : il peut remplacer `<id>` par
/// un lien vers un dossier du Mac, y compris entre un contrôle et la livraison. Le déplacement part
/// donc du dossier `<id>` ouvert sans suivre de lien, et le contrôle porte sur l'élément déjà mis
/// hors de portée de l'invité.
pub fn export_item(outbox_root: &Path, id: &str, name: &str) -> Result<PathBuf, BackendError> {
    validate_export_name(name)?;
    export_dir(outbox_root, id)?;
    let safe_dir = received_root(outbox_root).join(id);
    let path = safe_dir.join("prets").join(name);
    if fs::symlink_metadata(&path).is_ok() {
        return Ok(path);
    }
    let wrap = |e| BackendError::io(format!("élément exporté « {name} »"), e);
    let id_dir = open_dir_at(None, outbox_root)
        .and_then(|root| open_dir_at(Some(&root), Path::new(id)))
        .map_err(wrap)?;
    let checking = safe_dir.join("controle");
    for dir in [checking.as_path(), &safe_dir.join("prets")] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(wrap)?;
    }
    let candidate = checking.join(name);
    let (from, to) = (
        c_path(Path::new(name)).map_err(wrap)?,
        c_path(&candidate).map_err(wrap)?,
    );
    // SAFETY: chemins C valides, descripteur de dossier ouvert ; `rename` ne suit pas un lien final.
    if unsafe {
        libc::renameat(
            id_dir.as_raw_fd(),
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
        )
    } != 0
    {
        return Err(wrap(std::io::Error::last_os_error()));
    }
    let checked = match find_symlink(&candidate, 0) {
        Some(bad) => Err(err(format!(
            "« {name} » est ou contient un lien symbolique ou un élément incontrôlable ({}) : refusé",
            bad.strip_prefix(&checking).unwrap_or(&bad).display()
        ))),
        None => quarantine(&candidate)
            .and_then(|()| fs::rename(&candidate, &path))
            .map_err(wrap),
    };
    if checked.is_err() {
        let _ = remove_tree(&candidate);
    }
    checked.map(|()| path)
}

/// Marque un arbre venu de l'invité comme un téléchargement (`com.apple.quarantine`) : macOS
/// demande confirmation avant d'ouvrir une app, un script ou un raccourci qui s'y trouve.
fn quarantine(path: &Path) -> std::io::Result<()> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    quarantine_tree(path, format!("0081;{now:08x};Ferrovisor;").as_bytes())
}

fn quarantine_tree(path: &Path, value: &[u8]) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for e in fs::read_dir(path)? {
            quarantine_tree(&e?.path(), value)?;
        }
    }
    let c = c_path(path)?;
    // SAFETY: chemin, nom et valeur valides pendant l'appel ; les liens ne sont pas suivis.
    let set = || unsafe {
        libc::setxattr(
            c.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if set() == 0 {
        return Ok(());
    }
    // Fichier en lecture seule : le droit d'écriture est rendu le temps de poser l'attribut.
    let mode = meta.permissions().mode() & 0o7777;
    chmod_nofollow(path, mode | 0o200)?;
    let r = set();
    let e = std::io::Error::last_os_error();
    chmod_nofollow(path, mode)?;
    if r == 0 {
        Ok(())
    } else {
        Err(e)
    }
}

/// Supprime un export : boîte d'envoi et éléments mis à l'abri.
pub fn remove_export(outbox_root: &Path, id: &str) -> Result<(), BackendError> {
    let received = remove_drop(&received_root(outbox_root), id);
    remove_drop(outbox_root, id).and(received)
}

/// Premier lien symbolique d'un arbre (l'invité n'est pas digne de confiance : un lien posé dans
/// un export pointerait vers un fichier du Mac une fois livré). Un élément impossible à contrôler
/// (illisible, trop imbriqué) est signalé aussi : dans le doute, l'export est refusé.
pub fn find_symlink(path: &Path, depth: usize) -> Option<PathBuf> {
    let suspect = || Some(path.to_path_buf());
    let Ok(meta) = fs::symlink_metadata(path) else {
        return suspect();
    };
    if meta.file_type().is_symlink() {
        return suspect();
    }
    if !meta.is_dir() {
        // Tube, socket ou périphérique : jamais livré.
        return if meta.is_file() { None } else { suspect() };
    }
    if depth >= 128 {
        return suspect();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return suspect();
    };
    for e in entries {
        let Ok(e) = e else { return suspect() };
        if let Some(p) = find_symlink(&e.path(), depth + 1) {
            return Some(p);
        }
    }
    None
}

/// Taille totale (octets) d'un élément exporté (fichier ou dossier, liens non suivis).
pub fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    fs::read_dir(path)
        .map(|rd| rd.flatten().map(|e| tree_size(&e.path())).sum())
        .unwrap_or(0)
}

/// Déplace `src` (élément reçu, voir [`export_item`]) en `dst` (qui ne doit pas exister) : `rename` (même volume : instantané), sinon
/// clonage puis suppression, sinon copie ordinaire puis suppression.
pub fn move_item(src: &Path, dst: &Path) -> Result<Transferred, BackendError> {
    match fs::rename(src, dst) {
        Ok(()) => return Ok(Transferred::Cloned),
        Err(e) => tracing::debug!(
            "rename {} → {} : {e} ; clonage ou copie",
            src.display(),
            dst.display()
        ),
    }
    let how = transfer_item_with(src, dst, &clonefile, &mut |_| {})?;
    if how == Transferred::Copied {
        // La copie ordinaire (autre volume) ne garde pas forcément les attributs.
        if let Err(e) = quarantine(dst) {
            let _ = remove_tree(dst);
            return Err(BackendError::io(
                format!("marquage de {}", dst.display()),
                e,
            ));
        }
    }
    remove_tree(src)
        .map_err(|e| BackendError::io(format!("suppression de {}", src.display()), e))?;
    Ok(how)
}

/// Livre les éléments `names` de l'export `id` dans le dossier `dest_dir` (créé s'il manque),
/// sous leur nom, ou « nom (2) » si ce nom y existe déjà (macOS ne distingue pas la casse).
/// Renvoie les chemins créés, dans l'ordre. Ne supprime pas `<id>/` (voir [`remove_export`]).
pub fn deliver_in(
    outbox_root: &Path,
    id: &str,
    names: &[String],
    dest_dir: &Path,
) -> Result<Vec<PathBuf>, BackendError> {
    let sources = names
        .iter()
        .map(|n| export_item(outbox_root, id, n))
        .collect::<Result<Vec<_>, _>>()?;
    fs::create_dir_all(dest_dir)
        .map_err(|e| BackendError::io(format!("création de {}", dest_dir.display()), e))?;
    let mut taken: HashSet<String> = fs::read_dir(dest_dir)
        .map_err(|e| BackendError::io(format!("lecture de {}", dest_dir.display()), e))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    let mut out = Vec::new();
    for (name, src) in names.iter().zip(sources) {
        let dst = dest_dir.join(unique_name(name, &mut taken));
        move_item(&src, &dst)?;
        out.push(dst);
    }
    Ok(out)
}

/// Livre l'élément `name` de l'export `id` à l'emplacement exact `dest` (qui ne doit pas exister :
/// c'est l'URL demandée par une promesse de fichier du Finder).
pub fn deliver_item_to(
    outbox_root: &Path,
    id: &str,
    name: &str,
    dest: &Path,
) -> Result<(), BackendError> {
    let src = export_item(outbox_root, id, name)?;
    if fs::symlink_metadata(dest).is_ok() {
        return Err(err(format!("{} existe déjà", dest.display())));
    }
    move_item(&src, dest).map(|_| ())
}

/// Boîte d'envoi d'une VM.
pub fn outbox_root(bundle: &VmBundle) -> PathBuf {
    ShareLayout::new(bundle).outbox_dir()
}

// ---------------------------------------------------------------------------------------------
// Nettoyage.

/// Supprime un dépôt (`id` valide uniquement : jamais un chemin arbitraire).
pub fn remove_drop(transfer_root: &Path, id: &str) -> Result<(), BackendError> {
    if !is_drop_id(id) {
        return Err(err(format!("identifiant de dépôt invalide : {id}")));
    }
    let dir = transfer_root.join(id);
    remove_tree(&dir).map_err(|e| BackendError::io(format!("suppression de {}", dir.display()), e))
}

/// Supprime les dépôts de plus de `max_age` (d'après la date de modification de `<id>/`). Ne
/// touche qu'aux dossiers nommés comme un identifiant de dépôt. Renvoie le nombre supprimé.
pub fn cleanup_old(transfer_root: &Path, now: SystemTime, max_age: Duration) -> usize {
    let Ok(rd) = fs::read_dir(transfer_root) else {
        return 0;
    };
    let mut removed = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !is_drop_id(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .unwrap_or_default();
        if age > max_age && remove_tree(&e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Nettoyage d'une VM (démarrage, et chaque nouveau dépôt) : dépôts de plus de [`MAX_AGE`].
pub fn cleanup_bundle(bundle: &VmBundle) -> usize {
    let layout = ShareLayout::new(bundle);
    let now = SystemTime::now();
    cleanup_old(&layout.transfer_dir(), now, MAX_AGE)
        + cleanup_old(&layout.outbox_dir(), now, MAX_AGE)
        + cleanup_old(&received_root(&layout.outbox_dir()), now, MAX_AGE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn no_progress() -> impl FnMut(u64) {
        |_| {}
    }

    #[test]
    fn noms_valides_pour_windows() {
        assert_eq!(windows_safe_name("photo été.jpg"), "photo été.jpg");
        assert_eq!(windows_safe_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(windows_safe_name("fin."), "fin_");
        assert_eq!(windows_safe_name("fin "), "fin_");
        assert_eq!(windows_safe_name("a\\b|c\"d<e>"), "a_b_c_d_e_");
        assert_eq!(windows_safe_name("con.txt"), "_con.txt");
        assert_eq!(windows_safe_name("COM1"), "_COM1");
        assert_eq!(windows_safe_name("COM0"), "COM0");
        assert_eq!(windows_safe_name("console.txt"), "console.txt");
        assert_eq!(windows_safe_name(""), "sans nom");
        assert_eq!(windows_safe_name("tab\there"), "tab_here");
    }

    #[test]
    fn noms_uniques_sans_casse() {
        let mut t = HashSet::new();
        assert_eq!(unique_name("a.txt", &mut t), "a.txt");
        assert_eq!(unique_name("A.TXT", &mut t), "A (2).TXT");
        assert_eq!(unique_name("a.txt", &mut t), "a (3).txt");
        assert_eq!(unique_name("dossier", &mut t), "dossier");
        assert_eq!(unique_name("dossier", &mut t), "dossier (2)");
        assert_eq!(unique_name(".caché", &mut t), ".caché");
        assert_eq!(unique_name(".caché", &mut t), ".caché (2)");
    }

    #[test]
    fn urls_de_fichier() {
        let p = |s: &str| file_url_to_path(s).unwrap();
        assert_eq!(
            p("file:///Users/louis/a.txt"),
            PathBuf::from("/Users/louis/a.txt")
        );
        assert_eq!(
            p("file:///Users/louis/Mon%20dossier/%C3%A9t%C3%A9%20100%25.txt"),
            PathBuf::from("/Users/louis/Mon dossier/été 100%.txt")
        );
        assert_eq!(p("file://localhost/tmp/x/"), PathBuf::from("/tmp/x/"));
        assert_eq!(p("/déjà/un/chemin"), PathBuf::from("/déjà/un/chemin"));
        for mauvais in [
            "file://autre-hote/tmp/x",
            "file://",
            "relatif/x",
            "https://example.com/x",
            "file:///a%zz",
            "file:///a%0",
            "file:///a%00b",
        ] {
            assert!(file_url_to_path(mauvais).is_err(), "{mauvais}");
        }
    }

    #[test]
    fn identifiants() {
        let a = new_id().unwrap();
        assert!(is_drop_id(&a), "{a}");
        assert_ne!(a, new_id().unwrap());
        assert!(!is_drop_id("ABCDEF0123456789"));
        assert!(!is_drop_id("../../etc/passwd"));
        assert!(!is_drop_id("abc"));
        assert_eq!(
            unc_path("0123456789abcdef", "a b.txt"),
            r"\\10.0.2.4\FerrovisorTransfer\0123456789abcdef\a b.txt"
        );
    }

    /// Fichier, dossier (avec sous-dossier et lien symbolique) clonés en un dépôt.
    fn fixture(d: &Path) -> Vec<PathBuf> {
        let src = d.join("src");
        fs::create_dir_all(src.join("Dossier/sous")).unwrap();
        fs::write(src.join("fichier é.txt"), "bonjour").unwrap();
        fs::write(src.join("Dossier/a.bin"), vec![7u8; 3 << 20]).unwrap();
        fs::write(src.join("Dossier/sous/b.txt"), "b").unwrap();
        // Lien vers l'extérieur (ne doit jamais être suivi) et lien relatif.
        fs::write(d.join("secret.txt"), "secret").unwrap();
        symlink(d.join("secret.txt"), src.join("Dossier/vers-secret")).unwrap();
        symlink("a.bin", src.join("Dossier/relatif")).unwrap();
        vec![src.join("fichier é.txt"), src.join("Dossier")]
    }

    fn assert_fixture_ok(dir: &Path) {
        assert_eq!(
            fs::read_to_string(dir.join("fichier é.txt")).unwrap(),
            "bonjour"
        );
        assert_eq!(fs::read(dir.join("Dossier/a.bin")).unwrap().len(), 3 << 20);
        assert_eq!(
            fs::read_to_string(dir.join("Dossier/sous/b.txt")).unwrap(),
            "b"
        );
        // Les liens sont des liens (cibles intactes), pas des copies de ce qu'ils désignent.
        let l = dir.join("Dossier/vers-secret");
        assert!(fs::symlink_metadata(&l).unwrap().file_type().is_symlink());
        assert_eq!(
            fs::read_link(&l).unwrap().file_name().unwrap(),
            "secret.txt"
        );
        let r = dir.join("Dossier/relatif");
        assert!(fs::symlink_metadata(&r).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&r).unwrap(), PathBuf::from("a.bin"));
    }

    #[test]
    fn clonage_reel_fichier_dossier_et_liens() {
        let d = tmp();
        let sources = fixture(d.path());
        let root = d.path().join("transfer");
        fs::create_dir(&root).unwrap();
        let (ticket, how) =
            prepare_drop_in(&root, &sources, &clonefile, &mut no_progress()).unwrap();
        assert_eq!(how.len(), 2);
        assert!(is_drop_id(&ticket.id));
        assert_eq!(
            ticket.unc_paths,
            vec![
                format!(r"\\10.0.2.4\FerrovisorTransfer\{}\fichier é.txt", ticket.id),
                format!(r"\\10.0.2.4\FerrovisorTransfer\{}\Dossier", ticket.id),
            ]
        );
        let dir = root.join(&ticket.id);
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_fixture_ok(&dir);
        // Indépendance : modifier le clone ne touche pas la source.
        fs::write(dir.join("fichier é.txt"), "modifié").unwrap();
        assert_eq!(fs::read_to_string(&sources[0]).unwrap(), "bonjour");
        // APFS (volume des tests) : les deux éléments sont de vrais clones.
        if how.iter().all(|h| *h == Transferred::Cloned) {
            let before = fs::metadata(sources[1].join("a.bin")).unwrap();
            assert_eq!(before.len(), 3 << 20);
        }
    }

    #[test]
    fn autre_volume_repli_sur_la_copie_avec_progression() {
        let d = tmp();
        let sources = fixture(d.path());
        let root = d.path().join("transfer");
        fs::create_dir(&root).unwrap();
        // Clonage qui échoue comme entre deux volumes (EXDEV), après avoir laissé un reste.
        let exdev = |_: &Path, dst: &Path| -> std::io::Result<()> {
            fs::create_dir_all(dst)?;
            fs::write(dst.join("reste"), "x")?;
            Err(std::io::Error::from_raw_os_error(libc::EXDEV))
        };
        let mut copied = 0u64;
        let (ticket, how) = prepare_drop_in(&root, &sources, &exdev, &mut |n| copied += n).unwrap();
        assert_eq!(how, vec![Transferred::Copied; 2]);
        assert_eq!(copied, 7 + (3 << 20) + 1);
        let dir = root.join(&ticket.id);
        assert_fixture_ok(&dir);
        assert!(
            !dir.join("Dossier/reste").exists(),
            "reste de clonage nettoyé"
        );
    }

    #[test]
    fn copie_conserve_les_droits_et_les_dossiers_en_lecture_seule() {
        let d = tmp();
        let src = d.path().join("ro");
        fs::create_dir_all(src.join("in")).unwrap();
        fs::write(src.join("in/f"), "x").unwrap();
        fs::set_permissions(src.join("in/f"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(src.join("in"), fs::Permissions::from_mode(0o555)).unwrap();
        let root = d.path().join("transfer");
        fs::create_dir(&root).unwrap();
        let fail = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(libc::ENOTSUP));
        let (t, _) =
            prepare_drop_in(&root, std::slice::from_ref(&src), &fail, &mut no_progress()).unwrap();
        let copy = root.join(&t.id).join("ro");
        assert_eq!(
            fs::metadata(copy.join("in")).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert_eq!(
            fs::metadata(copy.join("in/f"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        // Suppression malgré les dossiers en lecture seule.
        remove_drop(&root, &t.id).unwrap();
        assert!(!root.join(&t.id).exists());
        fs::set_permissions(src.join("in"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn collisions_de_noms_et_refus() {
        let d = tmp();
        fs::create_dir_all(d.path().join("a")).unwrap();
        fs::create_dir_all(d.path().join("b")).unwrap();
        fs::write(d.path().join("a/x:y.txt"), "1").unwrap();
        fs::write(d.path().join("b/x:y.txt"), "2").unwrap();
        let root = d.path().join("transfer");
        fs::create_dir(&root).unwrap();
        let (t, _) = prepare_drop_in(
            &root,
            &[d.path().join("a/x:y.txt"), d.path().join("b/x:y.txt")],
            &clonefile,
            &mut no_progress(),
        )
        .unwrap();
        let dir = root.join(&t.id);
        assert_eq!(fs::read_to_string(dir.join("x_y.txt")).unwrap(), "1");
        assert_eq!(fs::read_to_string(dir.join("x_y (2).txt")).unwrap(), "2");
        // Source absente, relative, vide ; source dans le partage de transfert : refusées sans
        // laisser de dépôt vide.
        let avant = fs::read_dir(&root).unwrap().count();
        for mauvais in [
            vec![d.path().join("absent")],
            vec![PathBuf::from("relatif")],
            vec![],
            vec![dir.join("x_y.txt")],
            vec![root.clone()],
        ] {
            assert!(
                prepare_drop_in(&root, &mauvais, &clonefile, &mut no_progress()).is_err(),
                "{mauvais:?}"
            );
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), avant);
        // Échec en cours de route (le clonage et la copie échouent pour la deuxième source) :
        // le dépôt est retiré.
        let cible = d.path().join("a/x:y.txt");
        let eio = |src: &Path, dst: &Path| -> std::io::Result<()> {
            if src == cible {
                clonefile(src, dst)
            } else {
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            }
        };
        let illisible = d.path().join("b/illisible");
        fs::write(&illisible, "x").unwrap();
        fs::set_permissions(&illisible, fs::Permissions::from_mode(0o000)).unwrap();
        let res = prepare_drop_in(
            &root,
            &[d.path().join("a/x:y.txt"), illisible.clone()],
            &eio,
            &mut no_progress(),
        );
        fs::set_permissions(&illisible, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(res.is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), avant);
    }

    fn tmp_file(d: &Path, name: &str) -> PathBuf {
        let p = d.join(name);
        fs::write(&p, "").unwrap();
        p
    }

    #[test]
    fn nettoyage_par_age() {
        let d = tmp();
        let root = d.path().join("transfer");
        fs::create_dir(&root).unwrap();
        let (t1, _) = prepare_drop_in(
            &root,
            &[tmp_file(d.path(), "f1")],
            &clonefile,
            &mut no_progress(),
        )
        .unwrap();
        let (t2, _) = prepare_drop_in(
            &root,
            &[tmp_file(d.path(), "f2")],
            &clonefile,
            &mut no_progress(),
        )
        .unwrap();
        // Éléments étrangers : jamais touchés.
        fs::create_dir(root.join("pas-un-id")).unwrap();
        fs::write(root.join("0123456789abcdef"), "fichier, pas dossier").unwrap();
        let now = SystemTime::now();
        // Maintenant : rien n'est trop vieux.
        assert_eq!(cleanup_old(&root, now, MAX_AGE), 0);
        // 23 h plus tard : toujours rien ; 25 h plus tard : les deux dépôts partent.
        assert_eq!(
            cleanup_old(&root, now + Duration::from_secs(23 * 3600), MAX_AGE),
            0
        );
        assert!(root.join(&t1.id).exists() && root.join(&t2.id).exists());
        assert_eq!(
            cleanup_old(&root, now + Duration::from_secs(25 * 3600), MAX_AGE),
            2
        );
        assert!(!root.join(&t1.id).exists() && !root.join(&t2.id).exists());
        assert!(root.join("pas-un-id").exists() && root.join("0123456789abcdef").exists());
        assert_eq!(cleanup_old(&d.path().join("absent"), now, MAX_AGE), 0);
    }

    #[test]
    fn suppression_d_un_depot_refuse_les_chemins_arbitraires() {
        let d = tmp();
        let root = d.path().join("transfer");
        fs::create_dir(&root).unwrap();
        fs::write(d.path().join("important"), "x").unwrap();
        for mauvais in ["../important", "..", "", "ABCDEF0123456789", "a/b"] {
            assert!(remove_drop(&root, mauvais).is_err(), "{mauvais}");
        }
        assert!(d.path().join("important").exists());
        // Déjà supprimé : sans erreur.
        remove_drop(&root, "0123456789abcdef").unwrap();
    }

    #[test]
    fn depot_via_le_bundle_et_les_urls() {
        let d = tmp();
        let bundle = VmBundle::at(d.path().join("v.fvm"));
        let f = d.path().join("Mon fichier.txt");
        fs::write(&f, "x").unwrap();
        let url = format!("file://{}", f.display().to_string().replace(' ', "%20"));
        let t = prepare_drop(&bundle, &[url]).unwrap();
        let on_disk = ShareLayout::new(&bundle)
            .transfer_dir()
            .join(&t.id)
            .join("Mon fichier.txt");
        assert_eq!(fs::read_to_string(on_disk).unwrap(), "x");
        assert!(prepare_drop(&bundle, &["https://x".into()]).is_err());
        assert_eq!(cleanup_bundle(&bundle), 0);
    }

    // ----- Boîte d'envoi (phase 4b) -----

    const XID: &str = "0123456789abcdef";

    /// Une boîte d'envoi avec l'export `XID` contenant « a.txt », « Dossier/b.bin », « lien ».
    fn outbox_with_export() -> (tempfile::TempDir, PathBuf) {
        let d = tmp();
        let root = d.path().join("outbox");
        let e = root.join(XID);
        fs::create_dir_all(e.join("Dossier")).unwrap();
        fs::write(e.join("a.txt"), "alpha").unwrap();
        fs::write(e.join("Dossier/b.bin"), [7u8; 100]).unwrap();
        symlink("/etc/hosts", e.join("lien")).unwrap();
        (d, root)
    }

    #[test]
    fn lien_cache_dans_un_dossier_exporte_refuse() {
        let (_d, root) = outbox_with_export();
        let e = root.join(XID);
        symlink("/etc/hosts", e.join("Dossier/piege")).unwrap();
        let err = export_item(&root, XID, "Dossier").unwrap_err().to_string();
        assert!(err.contains("lien symbolique"), "{err}");
        assert!(!received_root(&root)
            .join(XID)
            .join("prets/Dossier")
            .exists());
        assert!(find_symlink(&e.join("a.txt"), 0).is_none());
        // Dans le doute (absent, trop imbriqué) : signalé.
        assert!(find_symlink(&e.join("absent"), 0).is_some());
        assert!(find_symlink(&e, 128).is_some());
    }

    /// Attribut de quarantaine d'un fichier, s'il en a un.
    fn quarantine_of(p: &Path) -> Option<String> {
        let c = c_path(p).unwrap();
        let mut buf = [0u8; 128];
        // SAFETY: tampon local de la taille annoncée.
        let n = unsafe {
            libc::getxattr(
                c.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
    }

    #[test]
    fn dossier_d_export_remplace_par_un_lien_refuse() {
        // L'invité remplace `<id>` par un lien vers un dossier du Mac et annonce ce qu'il contient.
        let (d, root) = outbox_with_export();
        let prive = d.path().join("prive");
        fs::create_dir_all(prive.join("cles")).unwrap();
        fs::write(prive.join("cles/id"), "secret").unwrap();
        fs::remove_dir_all(root.join(XID)).unwrap();
        symlink(&prive, root.join(XID)).unwrap();
        let dest = d.path().join("dest");
        assert!(export_item(&root, XID, "cles").is_err());
        assert!(deliver_in(&root, XID, &["cles".into()], &dest).is_err());
        assert!(deliver_item_to(&root, XID, "cles", &d.path().join("x")).is_err());
        // Ni copié, ni déplacé, et l'effacement de l'export ne touche pas la cible.
        remove_export(&root, XID).unwrap();
        assert_eq!(fs::read_to_string(prive.join("cles/id")).unwrap(), "secret");
        assert!(!dest.join("cles").exists() && !d.path().join("x").exists());
    }

    #[test]
    fn element_recu_hors_de_portee_de_l_invite_et_en_quarantaine() {
        let (d, root) = outbox_with_export();
        let ro = root.join(XID).join("Dossier/lecture.command");
        fs::write(&ro, "#!/bin/sh").unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
        let p = export_item(&root, XID, "Dossier").unwrap();
        assert!(!p.starts_with(&root));
        assert_eq!(export_item(&root, XID, "Dossier").unwrap(), p);
        // Un piège posé après coup à l'ancien emplacement n'a plus d'effet.
        symlink("/etc", root.join(XID).join("Dossier")).unwrap();
        let dest = d.path().join("dest");
        let out = deliver_in(&root, XID, &["Dossier".into()], &dest).unwrap();
        for f in ["", "b.bin", "lecture.command"] {
            let q = quarantine_of(&out[0].join(f)).unwrap();
            assert!(q.starts_with("0081;") && q.contains("Ferrovisor"), "{q}");
        }
        let mode = fs::metadata(out[0].join("lecture.command")).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o555);
        remove_export(&root, XID).unwrap();
        assert!(!received_root(&root).join(XID).exists());
    }

    #[test]
    fn noms_exportes_valides() {
        for ok in ["a.txt", "é à.docx", ".caché", "a b (2)"] {
            assert!(validate_export_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "../x", "a\\b", "a\0b"] {
            assert!(validate_export_name(bad).is_err(), "{bad:?}");
        }
        assert!(export_dir(Path::new("/o"), "../..").is_err());
        assert!(export_dir(Path::new("/o"), XID).is_ok());
    }

    #[test]
    fn livraison_dans_un_dossier_avec_collisions() {
        let (d, root) = outbox_with_export();
        let dest = d.path().join("Mac/Documents");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("A.TXT"), "déjà là").unwrap();
        let names = vec!["a.txt".to_string(), "Dossier".to_string()];
        let out = deliver_in(&root, XID, &names, &dest).unwrap();
        assert_eq!(out[0], dest.join("a (2).txt"));
        assert_eq!(out[1], dest.join("Dossier"));
        assert_eq!(fs::read_to_string(&out[0]).unwrap(), "alpha");
        assert_eq!(fs::read(out[1].join("b.bin")).unwrap(), vec![7u8; 100]);
        assert_eq!(fs::read_to_string(dest.join("A.TXT")).unwrap(), "déjà là");
        // Déplacé : plus dans la boîte d'envoi.
        assert!(!root.join(XID).join("a.txt").exists());
        // Le dossier de l'export se supprime ensuite sans erreur.
        remove_drop(&root, XID).unwrap();
        assert!(!root.join(XID).exists());
    }

    #[test]
    fn livraison_refuse_liens_et_noms_dangereux() {
        let (d, root) = outbox_with_export();
        let dest = d.path().join("dest");
        for bad in ["lien", "../outbox", "inconnu", "Dossier/b.bin"] {
            assert!(
                deliver_in(&root, XID, &[bad.to_string()], &dest).is_err(),
                "{bad}"
            );
        }
        // Rien n'a été livré, le reste de l'export est intact.
        assert!(root.join(XID).join("a.txt").exists());
        assert_eq!(fs::read_dir(&dest).map_or(0, |d| d.count()), 0);
        assert!(deliver_in(&root, "pas-un-id", &["a.txt".into()], &dest).is_err());
    }

    #[test]
    fn livraison_a_un_emplacement_exact() {
        let (d, root) = outbox_with_export();
        let dest = d.path().join("promesse.txt");
        deliver_item_to(&root, XID, "a.txt", &dest).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "alpha");
        // Une destination existante n'est jamais écrasée.
        fs::write(d.path().join("x.txt"), "x").unwrap();
        let again = deliver_item_to(&root, XID, "Dossier", &d.path().join("x.txt"));
        assert!(again.is_err());
        assert_eq!(fs::read_to_string(d.path().join("x.txt")).unwrap(), "x");
        // L'élément refusé reste livrable ailleurs.
        deliver_item_to(&root, XID, "Dossier", &d.path().join("Dossier")).unwrap();
        assert_eq!(tree_size(&d.path().join("Dossier")), 100);
    }

    #[test]
    fn clonage_impossible_repli_sur_la_copie_depuis_la_boite_d_envoi() {
        // Un autre volume fait échouer `rename` et `clonefile` : la copie ordinaire prend le relais.
        let (d, root) = outbox_with_export();
        let src = root.join(XID).join("Dossier");
        let dst = d.path().join("copie");
        let how = transfer_item_with(
            &src,
            &dst,
            &|_, _| Err(std::io::Error::other("exdev")),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(how, Transferred::Copied);
        assert_eq!(fs::read(dst.join("b.bin")).unwrap(), vec![7u8; 100]);
    }

    #[test]
    fn nettoyage_de_la_boite_d_envoi() {
        let d = tmp();
        let b = VmBundle::at(d.path().join("v.fvm"));
        let outbox = outbox_root(&b);
        fs::create_dir_all(outbox.join(XID)).unwrap();
        fs::create_dir_all(outbox.join("pas-un-id")).unwrap();
        // Récent : conservé ; plus de 24 h : supprimé ; un dossier quelconque n'est jamais touché.
        assert_eq!(cleanup_bundle(&b), 0);
        let later = SystemTime::now() + MAX_AGE + Duration::from_secs(60);
        assert_eq!(cleanup_old(&outbox, later, MAX_AGE), 1);
        assert!(outbox.join("pas-un-id").exists());
    }
}
