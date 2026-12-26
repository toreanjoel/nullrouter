//! Seals a secret with a password, as the Go nr did: argon2id derives the key,
//! XChaCha20-Poly1305 encrypts and authenticates.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};

pub const PREFIX: &str = "nrv1$";
const SALT: usize = 16;
const NONCE: usize = 24;
const TAG: usize = 16;

#[derive(Debug, PartialEq)]
pub enum Error {
    WrongPassword,
    Damaged(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Error::WrongPassword => "wrong password",
            Error::Damaged(why) => why,
        })
    }
}

fn key(pass: &str, salt: &[u8]) -> Result<[u8; 32], Error> {
    let mut key = [0u8; 32];
    let params = Params::new(64 * 1024, 3, 4, Some(32)).map_err(|_| Error::Damaged("argon2 settings"))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(pass.as_bytes(), salt, &mut key)
        .map_err(|_| Error::Damaged("argon2 failed"))?;
    Ok(key)
}

/// Encrypts plain with pass; the result is printable text.
pub fn seal(plain: &[u8], pass: &str) -> Result<String, Error> {
    let mut b = crate::wg::random::<{ SALT + NONCE }>().to_vec();
    let sealed = XChaCha20Poly1305::new(&key(pass, &b[..SALT])?.into())
        .encrypt(XNonce::from_slice(&b[SALT..]), Payload { msg: plain, aad: PREFIX.as_bytes() })
        .map_err(|_| Error::Damaged("could not encrypt"))?;
    b.extend(sealed);
    Ok(format!("{PREFIX}{}", STANDARD.encode(b)))
}

pub fn open(text: &str, pass: &str) -> Result<Vec<u8>, Error> {
    let b64 = text.strip_prefix(PREFIX).ok_or(Error::Damaged("not sealed by this version of nr"))?;
    let b = STANDARD.decode(b64).map_err(|_| Error::Damaged("sealed text is damaged"))?;
    if b.len() < SALT + NONCE + TAG {
        return Err(Error::Damaged("sealed text is damaged"));
    }
    XChaCha20Poly1305::new(&key(pass, &b[..SALT])?.into())
        .decrypt(
            XNonce::from_slice(&b[SALT..SALT + NONCE]),
            Payload { msg: &b[SALT + NONCE..], aad: PREFIX.as_bytes() },
        )
        .map_err(|_| Error::WrongPassword)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sealed by the Go nr with "correct horse".
    const FROM_GO: &str = "nrv1$IXtrWNXmPKPBz8xFOl7Rb+XzKK0P4m0lWr9q7JoL5ib9D+wyWsHyRzonYuJq8a7/2Nxf8OZy3gfWnxey3XGzfV23rPm07sOHKQ==";

    #[test]
    fn opens_what_the_go_nr_sealed() {
        assert_eq!(open(FROM_GO, "correct horse").unwrap(), b"made by the Go nr");
        let ours = seal(b"ours", "pw").unwrap();
        assert_eq!(open(&ours, "pw").unwrap(), b"ours");
        assert_eq!(open(FROM_GO, "wrong"), Err(Error::WrongPassword));
        assert!(matches!(open("plain text", "x"), Err(Error::Damaged(_))));
        assert!(matches!(open("nrv1$AAAA", "x"), Err(Error::Damaged(_))));
    }
}
