//! Ed25519 keys. The publisher owns a secret key, a source is trusted through its public key.

use std::fmt;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::str::FromStr;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::error::{At, Error, Result};
use crate::files;

const PUBLIC: &str = "ed25519:";
const SECRET: &str = "rampe-secret-key:ed25519:";

/// The public half, written `ed25519:<64 hex digits>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey(VerifyingKey);

impl PublicKey {
    /// The fingerprint people compare and signatures name: the first 16 bytes of the key's
    /// SHA-256, in hex.
    pub fn id(&self) -> String {
        hex::encode(&Sha256::digest(self.0.as_bytes())[..16])
    }

    pub(crate) fn verifies(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        self.0
            .verify_strict(message, &Signature::from_bytes(signature))
            .is_ok()
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PUBLIC}{}", hex::encode(self.0.as_bytes()))
    }
}

impl FromStr for PublicKey {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self> {
        text.strip_prefix(PUBLIC)
            .and_then(|digits| <[u8; 32]>::try_from(hex::decode(digits).ok()?).ok())
            .and_then(|bytes| VerifyingKey::from_bytes(&bytes).ok())
            .filter(|key| !key.is_weak())
            .map(PublicKey)
            .ok_or_else(|| {
                Error::invalid("not a public key, expected `ed25519:` and 64 hex digits")
            })
    }
}

/// The publishing key. Has no `Debug`, so it can't end up in a log.
pub struct SecretKey(SigningKey);

impl SecretKey {
    pub fn generate() -> Result<Self> {
        let mut seed = [0; 32];
        files::fill_random(&mut seed)?;
        Ok(SecretKey(SigningKey::from_bytes(&seed)))
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(self.0.verifying_key())
    }

    pub(crate) fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.0.sign(message).to_bytes()
    }

    /// Reads a key file. Like ssh, refuses one that other users could have read.
    pub fn read(path: &Path) -> Result<Self> {
        let mode = fs::metadata(path).at(path)?.permissions().mode();
        if mode & 0o077 != 0 {
            let path = path.display();
            return Err(Error::refused(format!(
                "{path} is readable by other users, run `chmod 600 {path}` and consider the key leaked if they aren't trusted"
            )));
        }
        let text = fs::read_to_string(path).at(path)?;
        text.trim()
            .strip_prefix(SECRET)
            .and_then(|digits| <[u8; 32]>::try_from(hex::decode(digits).ok()?).ok())
            .map(|seed| SecretKey(SigningKey::from_bytes(&seed)))
            .ok_or_else(|| Error::refused(format!("{} is not a Rampe key", path.display())))
    }

    pub(crate) fn write(&self, path: &Path) -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .at(path)?;
        writeln!(file, "{SECRET}{}", hex::encode(self.0.as_bytes())).at(path)?;
        file.sync_all().at(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_key_survives_text() {
        let key = SecretKey::generate().unwrap().public();
        assert_eq!(key.to_string().parse::<PublicKey>().unwrap(), key);
        assert_eq!(key.id().len(), 32);
    }

    #[test]
    fn bad_public_keys_are_refused() {
        let weak = format!("ed25519:01{}", "00".repeat(31));
        for text in ["", "ed25519:", "ed25519:abcd", "rsa:00", &weak] {
            assert!(text.parse::<PublicKey>().is_err(), "{text}");
        }
    }

    #[test]
    fn the_key_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let key = SecretKey::generate().unwrap();
        key.write(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(SecretKey::read(&path).unwrap().public(), key.public());

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let error = SecretKey::read(&path).err().unwrap();
        assert!(error.message.contains("chmod 600"), "{error}");
    }

    #[test]
    fn a_signature_that_fits_only_loosely_is_refused() {
        // Made with the secret key, but its first half is the neutral point instead of a random
        // one. The simple check accepts that, and other programs may not.
        let key: PublicKey =
            "ed25519:ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"
                .parse()
                .unwrap();
        let signature = "0100000000000000000000000000000000000000000000000000000000000000\
                         d4c5323131ff9683cfb3d30197c786c9043f1052d6c2d5293f19d6f36b911104";
        let signature: [u8; 64] = hex::decode(signature).unwrap().try_into().unwrap();
        let loose =
            ed25519_dalek::Verifier::verify(&key.0, b"message", &Signature::from_bytes(&signature));
        loose.unwrap();
        assert!(!key.verifies(b"message", &signature));
    }
}
