//! Lecture et écriture d'octets (petit-boutiste), sans panique : toute lecture hors bornes est une erreur.

/// Entrée trop courte ou incohérente.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Short;

pub type WResult<T> = Result<T, Short>;

/// Lecteur borné.
#[derive(Clone)]
pub struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    pub fn pos(&self) -> usize {
        self.p
    }
    pub fn remaining(&self) -> usize {
        self.b.len() - self.p
    }
    pub fn bytes(&mut self, n: usize) -> WResult<&'a [u8]> {
        let end = self.p.checked_add(n).ok_or(Short)?;
        let s = self.b.get(self.p..end).ok_or(Short)?;
        self.p = end;
        Ok(s)
    }
    pub fn skip(&mut self, n: usize) -> WResult<()> {
        self.bytes(n).map(|_| ())
    }
    pub fn u8(&mut self) -> WResult<u8> {
        Ok(self.bytes(1)?[0])
    }
    pub fn u16(&mut self) -> WResult<u16> {
        Ok(u16::from_le_bytes(
            self.bytes(2)?.try_into().map_err(|_| Short)?,
        ))
    }
    pub fn u32(&mut self) -> WResult<u32> {
        Ok(u32::from_le_bytes(
            self.bytes(4)?.try_into().map_err(|_| Short)?,
        ))
    }
    pub fn u64(&mut self) -> WResult<u64> {
        Ok(u64::from_le_bytes(
            self.bytes(8)?.try_into().map_err(|_| Short)?,
        ))
    }
    pub fn arr<const N: usize>(&mut self) -> WResult<[u8; N]> {
        self.bytes(N)?.try_into().map_err(|_| Short)
    }
}

/// Sous-tampon `[off, off+len)` d'un message (décalages annoncés par le pair : toujours vérifiés).
pub fn slice(b: &[u8], off: usize, len: usize) -> WResult<&[u8]> {
    let end = off.checked_add(len).ok_or(Short)?;
    b.get(off..end).ok_or(Short)
}

/// Écrivain.
#[derive(Default, Debug, Clone)]
pub struct Wr(pub Vec<u8>);

impl Wr {
    pub fn new() -> Self {
        Self(Vec::new())
    }
    pub fn with_capacity(n: usize) -> Self {
        Self(Vec::with_capacity(n))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    pub fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    /// Complète avec des zéros jusqu'à un multiple de `n` (relatif au début du tampon).
    pub fn align(&mut self, n: usize) -> &mut Self {
        while self.0.len() % n != 0 {
            self.0.push(0);
        }
        self
    }
    pub fn put_u16_at(&mut self, at: usize, v: u16) {
        if let Some(s) = self.0.get_mut(at..at + 2) {
            s.copy_from_slice(&v.to_le_bytes());
        }
    }
    pub fn put_u32_at(&mut self, at: usize, v: u32) {
        if let Some(s) = self.0.get_mut(at..at + 4) {
            s.copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// UTF-16LE → texte (refuse les longueurs impaires et les surrogates mal formés).
pub fn utf16le_to_string(b: &[u8]) -> Option<String> {
    if b.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = b
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

/// Texte → UTF-16LE.
pub fn string_to_utf16le(s: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v
}

impl From<Short> for u32 {
    /// Corps de requête tronqué ou incohérent : `STATUS_INVALID_PARAMETER`.
    fn from(_: Short) -> u32 {
        0xC000_000D
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lecture_bornee() {
        let mut r = Rd::new(&[1, 2, 3]);
        assert_eq!(r.u16().unwrap(), 0x0201);
        assert!(r.u16().is_err());
        assert_eq!(r.u8().unwrap(), 3);
        assert!(r.u8().is_err());
        assert!(slice(&[1, 2], usize::MAX, 2).is_err());
        assert!(slice(&[1, 2], 1, usize::MAX).is_err());
    }

    #[test]
    fn utf16() {
        let b = string_to_utf16le("é𝄞x");
        assert_eq!(utf16le_to_string(&b).unwrap(), "é𝄞x");
        assert!(utf16le_to_string(&[0x00, 0xD8]).is_none()); // surrogate seul
        assert!(utf16le_to_string(&[1]).is_none());
    }
}
