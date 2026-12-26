use std::fs::{self, Metadata, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use crate::config::SocketMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl From<Metadata> for FileIdentity {
    fn from(metadata: Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Debug)]
pub struct SocketFile {
    path: PathBuf,
    identity: FileIdentity,
}

impl SocketFile {
    fn just_created_at(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            identity: fs::symlink_metadata(path)?.into(),
        })
    }

    fn is_still_in_place(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| FileIdentity::from(metadata) == self.identity)
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if self.is_still_in_place()
            && let Err(error) = fs::remove_file(&self.path)
        {
            tracing::warn!(%error, path = %self.path.display(), "cannot remove the socket file used for notices");
        }
    }
}

pub fn bind(path: &Path, mode: SocketMode) -> io::Result<(SocketFile, UnixDatagram)> {
    remove_socket_nobody_reads_from(path)?;
    let socket = UnixDatagram::bind(path)?;
    let file = SocketFile::just_created_at(path)?;
    fs::set_permissions(path, Permissions::from_mode(mode.bits()))?;
    Ok((file, socket))
}

fn remove_socket_nobody_reads_from(path: &Path) -> io::Result<()> {
    let existing = match fs::symlink_metadata(path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !existing.file_type().is_socket() {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "a file with the same name exists and is not a socket",
        ));
    }
    match UnixDatagram::unbound()?.connect(path) {
        Ok(()) => Err(io::Error::new(
            ErrorKind::AddrInUse,
            "another process is using the socket",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            fs::remove_file(path)?;
            tracing::info!(path = %path.display(), "removed a socket file that nobody was reading from");
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    fn mode(text: &str) -> SocketMode {
        SocketMode::try_from(text.to_owned()).unwrap()
    }

    fn directory() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn can_send_to(path: &Path) -> bool {
        let sender = UnixDatagram::unbound().unwrap();
        sender.send_to(b"x", path).is_ok()
    }

    #[test]
    fn 決めたアクセス権でソケットのファイルを作り_捨てれば消える() {
        let dir = directory();
        let path = dir.path().join("wanted.sock");
        for bits in ["660", "600", "666", "777"] {
            let (file, socket) = bind(&path, mode(bits)).unwrap();
            let permissions = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(format!("{:o}", permissions & 0o7777), bits);
            assert!(can_send_to(&path));
            drop(file);
            assert!(!path.exists());
            drop(socket);
        }
    }

    #[test]
    fn 誰も読んでいないソケットは消して作り直す() {
        let dir = directory();
        let path = dir.path().join("wanted.sock");
        drop(UnixDatagram::bind(&path).unwrap());
        assert!(path.exists() && !can_send_to(&path));
        let _bound = bind(&path, mode("660")).unwrap();
        assert!(can_send_to(&path));
    }

    #[test]
    fn 使われているソケットは_種類によらず奪わない() {
        let dir = directory();
        let path = dir.path().join("wanted.sock");
        let _bound = bind(&path, mode("660")).unwrap();
        let error = bind(&path, mode("660")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AddrInUse, "{error}");
        assert!(can_send_to(&path));

        let path = dir.path().join("relay.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        assert!(bind(&path, mode("660")).is_err());
        assert!(std::os::unix::net::UnixStream::connect(&path).is_ok());
    }

    #[test]
    fn ソケット以外のファイルは削除せず拒否する() {
        let dir = directory();
        let file = dir.path().join("file");
        fs::write(&file, "大事な中身").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        for path in [&file, &link, &dir.path().to_owned()] {
            let error = bind(path, mode("660")).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{error}");
        }
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&file).unwrap(), "大事な中身");
    }

    #[test]
    fn 別のものに置き換わったファイルは_捨てても消さない() {
        let dir = directory();
        let path = dir.path().join("wanted.sock");
        let (file, _socket) = bind(&path, mode("660")).unwrap();
        fs::remove_file(&path).unwrap();
        let (_successor, _its_socket) = bind(&path, mode("660")).unwrap();
        drop(file);
        assert!(can_send_to(&path));
    }
}
