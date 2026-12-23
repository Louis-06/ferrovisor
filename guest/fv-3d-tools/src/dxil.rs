//! Shaders au format DXIL (modèle 6) pour les sondes : conversion par `dxilconv.dll`, livrée avec Windows, puis
//! empreinte du conteneur, que Direct3D 12 exige.

/// Pose l'empreinte (16 octets à la position 4) d'un conteneur DXBC ou DXIL : MD5 au remplissage particulier.
pub fn sign(container: &mut [u8]) {
    if container.len() > 20 {
        let sum = checksum(&container[20..]);
        container[4..20].copy_from_slice(&sum);
    }
}

fn checksum(data: &[u8]) -> [u8; 16] {
    let mut st = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let full = data.len() / 64 * 64;
    for b in data[..full].chunks_exact(64) {
        block(&mut st, b);
    }
    let left = &data[full..];
    let bits = (data.len() as u32).wrapping_mul(8);
    let mut last = [0u8; 64];
    if left.len() >= 56 {
        let mut b = [0u8; 64];
        b[..left.len()].copy_from_slice(left);
        b[left.len()] = 0x80;
        block(&mut st, &b);
    } else {
        last[4..4 + left.len()].copy_from_slice(left);
        last[4 + left.len()] = 0x80;
    }
    last[..4].copy_from_slice(&bits.to_le_bytes());
    last[60..].copy_from_slice(&(bits >> 2 | 1).to_le_bytes());
    block(&mut st, &last);
    let mut out = [0; 16];
    for (o, s) in out.chunks_exact_mut(4).zip(st) {
        o.copy_from_slice(&s.to_le_bytes());
    }
    out
}

fn block(st: &mut [u32; 4], b: &[u8]) {
    const R: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let m = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
    let [mut a, mut b1, mut c, mut d] = *st;
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => ((b1 & c) | (!b1 & d), i),
            1 => ((d & b1) | (!d & c), (5 * i + 1) % 16),
            2 => (b1 ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b1 | !d), 7 * i % 16),
        };
        let k = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
        let t = a.wrapping_add(f).wrapping_add(k).wrapping_add(m(g));
        (a, d, c) = (d, c, b1);
        b1 = b1.wrapping_add(t.rotate_left(R[i / 16][i % 4]));
    }
    for (s, v) in st.iter_mut().zip([a, b1, c, d]) {
        *s = s.wrapping_add(v);
    }
}

/// Convertit un shader DXBC (modèle 5) en DXIL (modèle 6.0) signé.
#[cfg(windows)]
pub fn from_dxbc(dxbc: &[u8]) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use windows::core::{s, GUID, HRESULT};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

    type Create = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    type Convert = unsafe extern "system" fn(
        *mut c_void,
        *const u8,
        u32,
        *const u16,
        *mut *mut u8,
        *mut u32,
        *mut *mut u16,
    ) -> HRESULT;
    const CLASS: GUID = GUID::from_u128(0x4900391e_b752_4edd_a885_6fb76e25addb);
    const IFACE: GUID = GUID::from_u128(0x5f956ed5_78d1_4b15_8247_f7187614a041);

    // SAFETY : interface COM `IDxbcConverter` de Microsoft : `Convert` suit les trois fonctions d'`IUnknown` ; tous
    // les pointeurs sont valides pour l'appel, et la sortie est copiée. L'objet n'est pas libéré : la sonde se termine.
    unsafe {
        let lib = LoadLibraryA(s!("dxilconv.dll")).map_err(|e| format!("dxilconv.dll : {e}"))?;
        let f = GetProcAddress(lib, s!("DxcCreateInstance")).ok_or("DxcCreateInstance absent")?;
        let create: Create = std::mem::transmute(f);
        let mut obj = std::ptr::null_mut();
        create(&CLASS, &IFACE, &mut obj)
            .ok()
            .map_err(|e| format!("IDxbcConverter : {e}"))?;
        let convert: Convert = *(*obj.cast::<*const Convert>()).add(3);
        let (mut out, mut len, mut diag) = (std::ptr::null_mut(), 0, std::ptr::null_mut());
        convert(
            obj,
            dxbc.as_ptr(),
            dxbc.len() as u32,
            std::ptr::null(),
            &mut out,
            &mut len,
            &mut diag,
        )
        .ok()
        .map_err(|e| format!("conversion en DXIL : {e}"))?;
        let mut v = std::slice::from_raw_parts(out, len as usize).to_vec();
        sign(&mut v);
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le cœur est bien MD5 : avec le remplissage normal, on retrouve l'empreinte connue de « abc ».
    #[test]
    fn md5() {
        let mut b = [0u8; 64];
        b[..4].copy_from_slice(b"abc\x80");
        b[56] = 24;
        let mut st = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        block(&mut st, &b);
        assert_eq!(st[0].to_le_bytes(), [0x90, 0x01, 0x50, 0x98]);
        assert_eq!(st[3].to_le_bytes(), [0x28, 0xe1, 0x7f, 0x72]);
    }

    #[test]
    fn tailles_limites() {
        for n in [0, 55, 56, 63, 64, 119, 120] {
            let mut c = vec![0x5a; 20 + n];
            sign(&mut c);
            assert_eq!(c.len(), 20 + n);
        }
        assert_ne!(checksum(&[1; 55]), checksum(&[1; 56]));
    }
}
