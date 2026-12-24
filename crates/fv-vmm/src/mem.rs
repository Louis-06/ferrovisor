//! Mémoire de l'invité : région de RAM unique (mmap anonyme) et accès DMA pour les périphériques.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};

/// Taille de page de l'hôte et granule du mappage HVF (16 Kio sur Apple Silicon).
pub const PAGE: usize = 16 * 1024;

/// Région mémoire hôte anonyme, alignée sur une page.
pub struct HostRegion {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: la région est un bloc mmap indépendant ; les accès concurrents sont de la responsabilité
// de l'invité (comme sur du matériel) et passent par des copies d'octets.
unsafe impl Send for HostRegion {}
unsafe impl Sync for HostRegion {}

impl HostRegion {
    /// Alloue `len` octets (arrondis à la page) remplis de zéros.
    pub fn anonymous(len: usize) -> io::Result<Self> {
        let len = len.div_ceil(PAGE) * PAGE;
        // SAFETY: mmap anonyme sans adresse imposée.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            ptr: ptr.cast(),
            len,
        })
    }

    /// Alloue `len` octets que d'autres processus peuvent projeter : la région et son descripteur (segment sans nom).
    pub fn shared(len: usize) -> io::Result<(Self, OwnedFd)> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let len = len.div_ceil(PAGE) * PAGE;
        for _ in 0..16 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = std::ffi::CString::new(format!("/fv-{}-{n}", std::process::id())).unwrap();
            // SAFETY: nom valide ; `O_EXCL` refuse un segment préparé par un autre, et le nom disparaît aussitôt.
            let fd = unsafe {
                let fd = libc::shm_open(
                    name.as_ptr(),
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                    0o600 as libc::c_uint,
                );
                if fd < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(e);
                }
                libc::shm_unlink(name.as_ptr());
                OwnedFd::from_raw_fd(fd)
            };
            // SAFETY: descripteur valide.
            if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } < 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok((Self::from_shared(&fd, len)?, fd));
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Projette `len` octets d'un segment partagé, qui doit les contenir.
    pub fn from_shared(fd: &OwnedFd, len: usize) -> io::Result<Self> {
        let len = len.div_ceil(PAGE) * PAGE;
        // SAFETY: fstat remplit une structure locale.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if len == 0 || (st.st_size as u64) < len as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "segment partagé trop court",
            ));
        }
        // SAFETY: nouvelle projection, dans la taille du segment.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            ptr: ptr.cast(),
            len,
        })
    }

    /// Mappage privé (copie à l'écriture) d'un fichier, `len` octets (le fichier peut être plus
    /// court : le reste est à zéro, ou plus long : il est tronqué).
    pub fn from_file(file: &std::fs::File, len: usize, writable: bool) -> io::Result<Self> {
        let region = Self::anonymous(len)?;
        let mut done = 0usize;
        while done < len {
            // SAFETY: lecture dans la région fraîchement allouée, bornes vérifiées.
            let n = unsafe {
                libc::pread(
                    file.as_raw_fd(),
                    region.ptr.add(done).cast(),
                    len - done,
                    done as libc::off_t,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if n == 0 {
                break;
            }
            done += n as usize;
        }
        if !writable {
            // SAFETY: la région nous appartient.
            unsafe { libc::mprotect(region.ptr.cast(), region.len, libc::PROT_READ) };
        }
        Ok(region)
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Copie `buf.len()` octets depuis `offset` ; `false` si hors bornes.
    pub fn read(&self, offset: usize, buf: &mut [u8]) -> bool {
        match offset.checked_add(buf.len()) {
            Some(end) if end <= self.len => {
                // SAFETY: bornes vérifiées.
                unsafe {
                    std::ptr::copy_nonoverlapping(self.ptr.add(offset), buf.as_mut_ptr(), buf.len())
                };
                true
            }
            _ => false,
        }
    }

    /// Écrit `data` à `offset` ; `false` si hors bornes.
    pub fn write(&self, offset: usize, data: &[u8]) -> bool {
        match offset.checked_add(data.len()) {
            Some(end) if end <= self.len => {
                // SAFETY: bornes vérifiées.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), self.ptr.add(offset), data.len())
                };
                true
            }
            _ => false,
        }
    }

    /// Vue en lecture de la région (aucune écriture concurrente attendue : usage hôte).
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: région valide de `len` octets.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for HostRegion {
    fn drop(&mut self) {
        // SAFETY: région obtenue par mmap, jamais libérée ailleurs.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// RAM de l'invité : adresse physique de base + région hôte.
pub struct GuestMemory {
    base: u64,
    region: HostRegion,
    shared: Option<OwnedFd>,
}

impl GuestMemory {
    pub fn new(base: u64, size: usize) -> io::Result<Self> {
        Ok(Self {
            base,
            region: HostRegion::anonymous(size)?,
            shared: None,
        })
    }

    /// RAM que le processus du moteur OpenGL peut projeter ([`crate::glproc`]).
    pub fn new_shared(base: u64, size: usize) -> io::Result<Self> {
        let (region, fd) = HostRegion::shared(size)?;
        Ok(Self {
            base,
            region,
            shared: Some(fd),
        })
    }

    pub fn shared_fd(&self) -> Option<i32> {
        self.shared.as_ref().map(AsRawFd::as_raw_fd)
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn size(&self) -> u64 {
        self.region.len() as u64
    }

    pub fn host_ptr(&self) -> *mut u8 {
        self.region.as_ptr()
    }

    /// Pointeur hôte de `len` octets à l'adresse physique `gpa` ; `None` si la plage sort de la RAM
    /// (supports de ressources GPU passés au moteur de rendu).
    pub fn host_ptr_at(&self, gpa: u64, len: u64) -> Option<*mut u8> {
        let off = gpa.checked_sub(self.base)?;
        let end = off.checked_add(len)?;
        (end <= self.size()).then(|| {
            // SAFETY: plage vérifiée dans la région.
            unsafe { self.region.as_ptr().add(off as usize) }
        })
    }

    /// Lit à l'adresse physique `gpa` ; `false` si hors de la RAM.
    pub fn read(&self, gpa: u64, buf: &mut [u8]) -> bool {
        gpa.checked_sub(self.base)
            .is_some_and(|off| self.region.read(off as usize, buf))
    }

    /// Écrit à l'adresse physique `gpa` ; `false` si hors de la RAM.
    pub fn write(&self, gpa: u64, data: &[u8]) -> bool {
        gpa.checked_sub(self.base)
            .is_some_and(|off| self.region.write(off as usize, data))
    }

    pub fn read_u16(&self, gpa: u64) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read(gpa, &mut b).then(|| u16::from_le_bytes(b))
    }

    pub fn read_u32(&self, gpa: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read(gpa, &mut b).then(|| u32::from_le_bytes(b))
    }

    pub fn read_u64(&self, gpa: u64) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read(gpa, &mut b).then(|| u64::from_le_bytes(b))
    }

    pub fn write_u16(&self, gpa: u64, v: u16) -> bool {
        self.write(gpa, &v.to_le_bytes())
    }

    pub fn write_u32(&self, gpa: u64, v: u32) -> bool {
        self.write(gpa, &v.to_le_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lecture_ecriture_et_bornes() {
        let m = GuestMemory::new(0x4000_0000, 2 * PAGE).unwrap();
        assert_eq!(m.size() as usize, 2 * PAGE);
        assert!(m.write(0x4000_0010, b"abcd"));
        let mut b = [0u8; 4];
        assert!(m.read(0x4000_0010, &mut b));
        assert_eq!(&b, b"abcd");
        assert_eq!(m.read_u32(0x4000_0010), Some(u32::from_le_bytes(*b"abcd")));
        // Hors bornes : avant la base, après la fin, débordement.
        assert!(!m.write(0x3fff_fffc, b"abcd"));
        assert!(!m.read(0x4000_0000 + 2 * PAGE as u64 - 2, &mut b));
        assert!(!m.read(u64::MAX - 1, &mut b));
    }

    #[test]
    fn region_depuis_fichier() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        std::fs::write(&p, b"bonjour").unwrap();
        let f = std::fs::File::open(&p).unwrap();
        let r = HostRegion::from_file(&f, PAGE, false).unwrap();
        assert_eq!(&r.as_slice()[..7], b"bonjour");
        assert_eq!(r.as_slice()[7], 0);
    }
}
