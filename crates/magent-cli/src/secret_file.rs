//! Files that hold a secret, written so that only their owner reads them.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;

/// A file that holds a secret: the admin token `--admin-token-file` names,
/// or the token `board worker join` writes. Written whole or not at all (a
/// temporary file renamed over it), readable by its owner only on Unix; on
/// Windows it takes the access of its folder, which under the user's
/// profile is the user's own.
pub struct SecretFile {
    pub path: PathBuf,
    temp: PathBuf,
}

impl SecretFile {
    pub fn new(path: &Path) -> SecretFile {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".tmp");
        SecretFile {
            path: path.to_path_buf(),
            temp: path.with_file_name(name),
        }
    }

    /// A new, empty temporary file. A leftover one is removed first, so the
    /// mode below always applies and a symlink there is not followed.
    fn create_temp(&self) -> anyhow::Result<File> {
        match fs::remove_file(&self.temp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("could not remove {}", self.temp.display()));
            }
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&self.temp)
            .with_context(|| format!("could not write {}", self.temp.display()))
    }

    /// Fail before the token is issued if it could not be written.
    pub fn check_writable(&self) -> anyhow::Result<()> {
        drop(self.create_temp()?);
        fs::remove_file(&self.temp)
            .with_context(|| format!("could not remove {}", self.temp.display()))
    }

    pub fn write(&self, token: &str) -> anyhow::Result<()> {
        let mut file = self.create_temp()?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&self.temp, &self.path)
            .with_context(|| format!("could not write {}", self.path.display()))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::SecretFile;

    #[test]
    fn a_leftover_temp_file_does_not_keep_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = SecretFile::new(&dir.path().join("admin.token"));
        fs::write(&file.temp, "stale").unwrap();
        fs::set_permissions(&file.temp, fs::Permissions::from_mode(0o644)).unwrap();

        file.write("mgt_new").unwrap();

        let mode = fs::metadata(&file.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&file.path).unwrap(), "mgt_new");
        assert!(!file.temp.exists());
    }

    #[test]
    fn a_symlink_at_the_temp_path_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        fs::write(&target, "untouched").unwrap();
        let file = SecretFile::new(&dir.path().join("admin.token"));
        symlink(&target, &file.temp).unwrap();

        file.write("mgt_new").unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
        assert_eq!(fs::read_to_string(&file.path).unwrap(), "mgt_new");
    }
}
