use std::fs::File;
use std::io::{self, Read};

use sha_crypt::{PasswordHasher, ShaCrypt};

pub fn hash_with_salt(password: &str, salt: &[u8]) -> String {
    ShaCrypt::SHA512
        .hash_password_with_salt(password.as_bytes(), salt)
        .expect("sha512-crypt accepts any password and a 12 byte salt")
        .to_string()
}

/// a `$6$` string for /etc/shadow, with a fresh salt
pub fn hash(password: &str) -> io::Result<String> {
    // 12 bytes become the 16 salt characters crypt(3) allows
    let mut salt = [0u8; 12];
    File::open("/dev/urandom")?.read_exact(&mut salt)?;
    Ok(hash_with_salt(password, &salt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha_crypt::PasswordVerifier;

    #[test]
    fn shape_and_verify() {
        let hash = hash("correct horse").unwrap();
        assert!(hash.starts_with("$6$"), "{hash}");
        let parsed = sha_crypt::PasswordHash::new(&hash).unwrap();
        assert!(
            ShaCrypt::SHA512
                .verify_password(b"correct horse", &parsed)
                .is_ok()
        );
        assert!(ShaCrypt::SHA512.verify_password(b"wrong", &parsed).is_err());
    }

    #[test]
    fn salts_differ() {
        assert_ne!(hash("a").unwrap(), hash("a").unwrap());
    }

    #[test]
    fn matches_crypt3() {
        // from `openssl passwd -6 -salt ................ hunter2`, which is what twelve
        // zero bytes come to in crypt's base64. glibc's crypt gives the same.
        let ours = hash_with_salt("hunter2", &[0u8; 12]);
        assert_eq!(
            ours.rsplit('$').next().unwrap(),
            include_str!("crypt-vector.txt").trim()
        );
    }
}
