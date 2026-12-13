//! The Screen Sharing login: one user name and an Argon2id password hash in
//! `~/.config/ennyn-vnc/passwd`, as a single `name:hash` line.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use subtle::ConstantTimeEq;

use crate::auth::Authenticator;

/// Security type 30 carries the name and the password in 64-byte NUL-terminated fields.
pub const MAX_FIELD: usize = 63;

pub struct PasswordFile {
    username: String,
    hash: String,
}

impl PasswordFile {
    pub fn create(username: &str, password: &[u8]) -> Result<Self> {
        ensure!(!username.is_empty(), "the user name is empty");
        ensure!(
            username.len() <= MAX_FIELD && !username.contains([':', '\n', '\0']),
            "the user name must be at most {MAX_FIELD} bytes, without ':'"
        );
        ensure!(!password.is_empty(), "the password is empty");
        ensure!(
            password.len() <= MAX_FIELD && !password.contains(&0),
            "the password must be at most {MAX_FIELD} bytes (a Screen Sharing limit)"
        );
        let mut raw = [0u8; 16];
        rand::fill(&mut raw[..]);
        let salt =
            SaltString::encode_b64(&raw).map_err(|e| anyhow::anyhow!("encoding the salt: {e}"))?;
        let hash = Argon2::default()
            .hash_password(password, &salt)
            .map_err(|e| anyhow::anyhow!("hashing the password: {e}"))?
            .to_string();
        Ok(Self {
            username: username.into(),
            hash,
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let Some((username, hash)) = text.trim_end().split_once(':') else {
            bail!("{} is not a name:hash line", path.display());
        };
        PasswordHash::new(hash)
            .map_err(|e| anyhow::anyhow!("{}: bad password hash: {e}", path.display()))?;
        Ok(Self {
            username: username.into(),
            hash: hash.into(),
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::config::write_private(
            path,
            format!("{}:{}\n", self.username, self.hash).as_bytes(),
        )
    }

    pub fn username(&self) -> &str {
        &self.username
    }
}

impl Authenticator for PasswordFile {
    fn verify(&self, username: &str, password: &[u8]) -> bool {
        // Hash even for a wrong name, so the two failures take the same time.
        let user_ok: bool = username.as_bytes().ct_eq(self.username.as_bytes()).into();
        let pass_ok = PasswordHash::new(&self.hash)
            .is_ok_and(|h| Argon2::default().verify_password(password, &h).is_ok());
        user_ok & pass_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_the_file() {
        let dir = std::env::temp_dir().join(format!("ennyn-passwd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("passwd");
        PasswordFile::create("ana", b"correct horse")
            .unwrap()
            .save(&path)
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("ana:$argon2id$"), "{text}");
        assert!(!text.contains("correct horse"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let p = PasswordFile::load(&path).unwrap();
        assert!(p.verify("ana", b"correct horse"));
        assert!(!p.verify("ana", b"correct horse "));
        assert!(!p.verify("bob", b"correct horse"));
        assert!(!p.verify("ana", b""));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_what_type_30_cannot_carry() {
        assert!(PasswordFile::create("ana", &[b'x'; 64]).is_err());
        assert!(PasswordFile::create("ana", &[b'x'; 63]).is_ok());
        assert!(PasswordFile::create("", b"pw").is_err());
        assert!(PasswordFile::create("a:b", b"pw").is_err());
        assert!(PasswordFile::create("ana", b"").is_err());
    }
}
