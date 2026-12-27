//! Passwords. They are optional: a radio user is recognised by their key, and
//! a password only links a second device or a web login to the account.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

/// OWASP's low-memory Argon2id setting: 7 MiB, 5 passes. The usual 19 MiB is a
/// lot to take at once on a 512 MB Pi.
fn argon() -> Argon2<'static> {
    let params = Params::new(7 * 1024, 5, 1, None).expect("valid argon2 settings");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::getrandom(&mut b).expect("the system random number source works");
    b
}

pub fn hash(password: &str) -> String {
    let salt = SaltString::encode_b64(&random::<16>()).expect("16 bytes is a valid salt");
    argon().hash_password(password.as_bytes(), &salt).expect("hashing succeeds").to_string()
}

pub fn verify(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .is_ok_and(|h| argon().verify_password(password.as_bytes(), &h).is_ok())
}

/// A one-time password that is easy to read aloud: no 0/O or 1/I/L.
pub fn temporary() -> String {
    const SET: &[u8; 32] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ+";
    random::<12>()
        .iter()
        .map(|b| match SET[(b % 32) as usize] {
            b'+' => '7',
            c => c as char,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_verify_and_differ() {
        let (a, b) = (hash("correct horse"), hash("correct horse"));
        assert_ne!(a, b);
        assert!(verify("correct horse", &a) && !verify("wrong", &a) && !verify("x", "junk"));
        assert_eq!(temporary().len(), 12);
    }
}
