use std::{
    io::{Error, ErrorKind, Result, Write as _},
    path::Path,
};

pub const SECRET_LEN: usize = 64;

pub type Secret = [u8; SECRET_LEN];

/// Reads a secret, creating a random one, accessible only by the current user, if it does not exist.
pub fn load_or_create_secret(path: &Path) -> Result<Secret> {
    if !path.try_exists()? {
        create_secret(path)?;
    }
    std::fs::read(path)?.try_into().map_err(|data: Vec<u8>| {
        Error::new(
            ErrorKind::InvalidData,
            format!(
                "Secret file {} has {} bytes instead of {SECRET_LEN}",
                path.display(),
                data.len()
            ),
        )
    })
}

fn create_secret(path: &Path) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    // Server and CLI can both get here, neither may see a partial secret or replace the other's
    // NamedTempFile is created with mode 0600 on unix and keeps it when persisted
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&rand::random::<Secret>())?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Err(e) if e.error.kind() != ErrorKind::AlreadyExists => Err(e.error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_secret_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        let secret = load_or_create_secret(&path).unwrap();
        assert_ne!(secret, [0; SECRET_LEN]);
        assert_eq!(load_or_create_secret(&path).unwrap(), secret);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn test_concurrent_creation_gives_same_secret() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        let secrets: Vec<Secret> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| s.spawn(|| load_or_create_secret(&path).unwrap()))
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(secrets.iter().all(|s| s == &secrets[0]));
    }

    #[cfg(unix)]
    #[test]
    fn test_secret_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        load_or_create_secret(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn test_secret_with_wrong_length_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        std::fs::write(&path, b"short").unwrap();
        let err = load_or_create_secret(&path).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&path).unwrap(), b"short");
    }
}
