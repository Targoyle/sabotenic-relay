use std::fs::{self, Metadata, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use socket2::{Domain, SockAddr, Socket, Type};

use crate::config::SocketMode;

const BACKLOG: i32 = 4096;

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
            tracing::warn!(%error, path = %self.path.display(), "cannot remove the socket file used for listening");
        }
    }
}

pub fn bind(path: &Path, mode: SocketMode) -> io::Result<(SocketFile, UnixListener)> {
    let address = SockAddr::unix(path)?;
    remove_socket_nobody_listens_on(path, &address)?;
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    socket.bind(&address)?;
    let file = SocketFile::just_created_at(path)?;
    fs::set_permissions(path, Permissions::from_mode(mode.bits()))?;
    socket.listen(BACKLOG)?;
    Ok((file, socket.into()))
}

fn remove_socket_nobody_listens_on(path: &Path, address: &SockAddr) -> io::Result<()> {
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
    let probe = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    probe.set_nonblocking(true)?;
    let in_use = || io::Error::new(ErrorKind::AddrInUse, "another process is listening");
    match probe.connect(address) {
        Ok(()) => Err(in_use()),
        Err(error) => match error.kind() {
            ErrorKind::WouldBlock => Err(in_use()),
            ErrorKind::NotFound => Ok(()),
            ErrorKind::ConnectionRefused => {
                fs::remove_file(path)?;
                tracing::info!(path = %path.display(), "removed a socket file that nobody was listening on");
                Ok(())
            }
            _ => Err(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    fn mode(text: &str) -> SocketMode {
        SocketMode::try_from(text.to_owned()).unwrap()
    }

    fn directory() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn 決めたアクセス権でソケットのファイルを作り_捨てれば消える() {
        let dir = directory();
        let path = dir.path().join("relay.sock");
        for bits in ["660", "600", "666", "777"] {
            let (file, listener) = bind(&path, mode(bits)).unwrap();
            let permissions = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(format!("{:o}", permissions & 0o7777), bits);
            UnixStream::connect(&path).unwrap();
            drop(file);
            assert!(!path.exists());
            drop(listener);
        }
    }

    #[test]
    fn 誰も待ち受けていないソケットは消して_待ち受け直す() {
        let dir = directory();
        let path = dir.path().join("relay.sock");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let _listening = bind(&path, mode("660")).unwrap();
        UnixStream::connect(&path).unwrap();
    }

    #[test]
    fn 待ち受けているソケットは_受け付けの待ちが埋まっていても奪わない() {
        let dir = directory();
        let path = dir.path().join("relay.sock");
        let busy = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        let address = SockAddr::unix(&path).unwrap();
        busy.bind(&address).unwrap();
        busy.listen(0).unwrap();
        let mut waiting = Vec::new();
        for _ in 0..5 {
            let error = bind(&path, mode("660")).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AddrInUse, "{error}");
            let client = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
            client.set_nonblocking(true).unwrap();
            let _ = client.connect(&address);
            waiting.push(client);
        }
        assert!(path.exists());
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
        let path = dir.path().join("relay.sock");
        let (file, _listener) = bind(&path, mode("660")).unwrap();
        fs::remove_file(&path).unwrap();
        let (_successor, _its_listener) = bind(&path, mode("660")).unwrap();
        drop(file);
        UnixStream::connect(&path).unwrap();
    }
}
