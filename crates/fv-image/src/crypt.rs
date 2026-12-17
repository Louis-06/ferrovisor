//! SHA-512 crypt (`$6$sel$empreinte`, algorithme de Ulrich Drepper), format de `/etc/shadow` que
//! cloud-init accepte dans `passwd:`. 5000 tours (valeur par défaut, donc absente du préfixe).

use sha2::{Digest, Sha512};

const B64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ROUNDS: usize = 5000;

fn b64_from_24(out: &mut String, b2: u8, b1: u8, b0: u8, n: usize) {
    let mut w = (u32::from(b2) << 16) | (u32::from(b1) << 8) | u32::from(b0);
    for _ in 0..n {
        out.push(B64[(w & 0x3f) as usize] as char);
        w >>= 6;
    }
}

/// Hache `password` avec `salt` (16 caractères `[./0-9A-Za-z]` au plus).
pub fn sha512_crypt(password: &str, salt: &str) -> String {
    let pw = password.as_bytes();
    let salt = &salt.as_bytes()[..salt.len().min(16)];

    let mut b = Sha512::new();
    b.update(pw);
    b.update(salt);
    b.update(pw);
    let digest_b = b.finalize();

    let mut a = Sha512::new();
    a.update(pw);
    a.update(salt);
    let mut n = pw.len();
    while n > 64 {
        a.update(digest_b);
        n -= 64;
    }
    a.update(&digest_b[..n]);
    let mut n = pw.len();
    while n > 0 {
        if n & 1 == 1 {
            a.update(digest_b);
        } else {
            a.update(pw);
        }
        n >>= 1;
    }
    let mut digest_a = a.finalize();

    let mut dp = Sha512::new();
    for _ in 0..pw.len() {
        dp.update(pw);
    }
    let digest_dp = dp.finalize();
    let p_bytes: Vec<u8> = (0..pw.len()).map(|i| digest_dp[i % 64]).collect();

    let mut ds = Sha512::new();
    for _ in 0..(16 + usize::from(digest_a[0])) {
        ds.update(salt);
    }
    let digest_ds = ds.finalize();
    let s_bytes: Vec<u8> = (0..salt.len()).map(|i| digest_ds[i % 64]).collect();

    for i in 0..ROUNDS {
        let mut c = Sha512::new();
        if i & 1 == 1 {
            c.update(&p_bytes);
        } else {
            c.update(digest_a);
        }
        if i % 3 != 0 {
            c.update(&s_bytes);
        }
        if i % 7 != 0 {
            c.update(&p_bytes);
        }
        if i & 1 == 1 {
            c.update(digest_a);
        } else {
            c.update(&p_bytes);
        }
        digest_a = c.finalize();
    }

    let d = &digest_a;
    let mut out = format!("$6${}$", String::from_utf8_lossy(salt));
    for (a, b, c) in [
        (0, 21, 42),
        (22, 43, 1),
        (44, 2, 23),
        (3, 24, 45),
        (25, 46, 4),
        (47, 5, 26),
        (6, 27, 48),
        (28, 49, 7),
        (50, 8, 29),
        (9, 30, 51),
        (31, 52, 10),
        (53, 11, 32),
        (12, 33, 54),
        (34, 55, 13),
        (56, 14, 35),
        (15, 36, 57),
        (37, 58, 16),
        (59, 17, 38),
        (18, 39, 60),
        (40, 61, 19),
        (62, 20, 41),
    ] {
        b64_from_24(&mut out, d[a], d[b], d[c], 4);
    }
    b64_from_24(&mut out, 0, 0, d[63], 2);
    out
}

/// Sel aléatoire de 16 caractères (`getentropy`).
pub fn random_salt() -> String {
    let mut raw = [0u8; 16];
    // SAFETY: tampon valide de 16 octets (limite de getentropy : 256).
    let r = unsafe { libc::getentropy(raw.as_mut_ptr().cast(), raw.len()) };
    assert_eq!(r, 0, "getentropy");
    raw.iter()
        .map(|b| B64[(b & 0x3f) as usize] as char)
        .collect()
}

/// Hache un mot de passe avec un sel aléatoire.
pub fn hash_password(password: &str) -> String {
    sha512_crypt(password, &random_salt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vecteur_de_reference_de_drepper() {
        // Vecteurs officiels de la spécification SHA-crypt.
        assert_eq!(
            sha512_crypt("Hello world!", "saltstring"),
            "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"
        );
    }

    #[test]
    fn sel_aleatoire_et_format() {
        let h = hash_password("secret");
        assert!(h.starts_with("$6$") && h.len() == 3 + 16 + 1 + 86, "{h}");
        assert_ne!(h, hash_password("secret"));
        let salt = h.split('$').nth(2).unwrap();
        assert_eq!(sha512_crypt("secret", salt), h);
    }
}
