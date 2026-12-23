use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use sabotenic_proto::signing::{InvalidSecretKey, SigningKey, erase};
use sabotenic_proto::{Pubkey, hex};

use crate::config::Server;

const MAX_FILE_BYTES: usize = 1024;
#[cfg(unix)]
const ONLY_THE_OWNER: u32 = 0o600;
#[cfg(unix)]
const READ_OR_WRITE_BY_OTHERS: u32 = 0o066;

#[derive(Debug, thiserror::Error)]
#[error("cannot use the secret key file ({path}): {reason}")]
pub struct KeyFileError {
    path: PathBuf,
    reason: KeyFileFailure,
}

#[derive(Debug, thiserror::Error)]
enum KeyFileFailure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("not a regular file")]
    NotAFile,
    #[error("too large (the limit is {MAX_FILE_BYTES} bytes)")]
    TooLarge,
    #[error(transparent)]
    Key(#[from] InvalidSecretKey),
    #[error("it already exists, and was not changed")]
    AlreadyExists,
    #[error("no random numbers: {0}")]
    Random(#[from] getrandom::Error),
}

struct Secret<const N: usize>([u8; N]);

impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        erase(&mut self.0);
    }
}

pub fn load(server: &Server) -> Result<Option<SigningKey>, KeyFileError> {
    let path = &server.secret_key_file;
    if path.as_os_str().is_empty() {
        return Ok(None);
    }
    read(path).map(Some).map_err(|reason| failed(path, reason))
}

pub fn generate(path: &Path) -> Result<Pubkey, KeyFileError> {
    create(path).map_err(|reason| failed(path, reason))
}

#[cfg(unix)]
pub fn is_open_to_others(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.permissions().mode() & READ_OR_WRITE_BY_OTHERS != 0)
}

#[cfg(not(unix))]
pub fn is_open_to_others(_: &Path) -> bool {
    false
}

fn failed(path: &Path, reason: KeyFileFailure) -> KeyFileError {
    KeyFileError {
        path: path.to_owned(),
        reason,
    }
}

fn read(path: &Path) -> Result<SigningKey, KeyFileFailure> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(KeyFileFailure::NotAFile);
    }
    let mut text = Secret([0; MAX_FILE_BYTES + 1]);
    let len = read_up_to(File::open(path)?, &mut text.0)?;
    if len > MAX_FILE_BYTES {
        return Err(KeyFileFailure::TooLarge);
    }
    let written = text.0.get(..len).unwrap_or_default();
    Ok(SigningKey::from_text(written.trim_ascii())?)
}

fn read_up_to(mut file: impl Read, mut room: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while !room.is_empty() {
        match file.read(room) {
            Ok(0) => break,
            Ok(len) => {
                total += len;
                room = room.get_mut(len..).unwrap_or_default();
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

fn create(path: &Path) -> Result<Pubkey, KeyFileFailure> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, ONLY_THE_OWNER);
    let file = options.open(path).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => KeyFileFailure::AlreadyExists,
        _ => error.into(),
    })?;
    write_new_key(file).inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })
}

fn write_new_key(mut file: File) -> Result<Pubkey, KeyFileFailure> {
    let mut secret = Secret([0; 32]);
    let key = loop {
        getrandom::fill(&mut secret.0)?;
        if let Ok(key) = SigningKey::from_bytes(secret.0) {
            break key;
        }
    };
    let mut line = Vec::with_capacity(secret.0.len() * 2 + 1);
    hex::write(&secret.0, &mut line);
    line.push(b'\n');
    let written = file.write_all(&line).and_then(|()| file.sync_all());
    erase(&mut line);
    written?;
    Ok(key.pubkey())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temporary_dir;

    fn load_from(path: &Path) -> Result<Option<Pubkey>, KeyFileError> {
        let server = Server {
            secret_key_file: path.to_owned(),
            ..Server::default()
        };
        load(&server).map(|key| key.map(|key| key.pubkey()))
    }

    #[test]
    fn 作った鍵のファイルを読むと_表示した公開鍵と一致し_2_回目は上書きしない() {
        let dir = temporary_dir();
        let path = dir.path().join("relay.key");
        let pubkey = generate(&path).unwrap();
        assert_eq!(load_from(&path).unwrap(), Some(pubkey));
        let written = std::fs::read(&path).unwrap();
        assert_eq!(written.len(), 65);

        let error = generate(&path).unwrap_err().to_string();
        assert!(
            error.ends_with("already exists, and was not changed"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), written);
        let other = generate(&dir.path().join("other.key")).unwrap();
        assert_ne!(other, pubkey);
    }

    #[test]
    fn パスが空なら鍵を使わない() {
        assert_eq!(load_from(Path::new("")).unwrap(), None);
    }

    #[test]
    fn 前後の空白を除いて読み_形式と範囲と大きさの誤りは値を示さずにエラーにする() {
        let dir = temporary_dir();
        let path = dir.path().join("relay.key");
        let secret = "0b".repeat(32);
        let load_text = |text: &str| {
            std::fs::write(&path, text).unwrap();
            load_from(&path)
        };
        assert!(load_text(&format!(" {secret}\r\n\n")).unwrap().is_some());
        for (text, expected) in [
            (String::new(), "nsec1"),
            (format!("{secret}0b"), "nsec1"),
            (format!("{secret} {secret}"), "nsec1"),
            (format!("key = {secret}"), "nsec1"),
            ("00".repeat(32), "out of range"),
            ("ff".repeat(32), "out of range"),
            (format!("{secret}{}", " ".repeat(961)), "too large"),
        ] {
            let error = load_text(&text).unwrap_err();
            let shown = format!("{error} {error:?}");
            assert!(shown.contains(expected), "{shown}");
            assert!(
                !shown.contains("0b0b") && !shown.contains("ffff"),
                "{shown}"
            );
        }
        assert!(load_text(&format!("{secret}{}", " ".repeat(960))).is_ok());
    }

    #[test]
    fn 無いファイルとディレクトリは読まず_ディレクトリが無ければ作らない() {
        let dir = temporary_dir();
        assert!(load_from(&dir.path().join("none")).is_err());
        let error = load_from(dir.path()).unwrap_err().to_string();
        assert!(error.ends_with("not a regular file"), "{error}");
        assert!(generate(&dir.path().join("none").join("relay.key")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn 作ったファイルは所有者だけが読み書きでき_ほかの人が読めるかを判定する() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temporary_dir();
        let path = dir.path().join("relay.key");
        generate(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        for (mode, is_open) in [
            (0o400, false),
            (0o600, false),
            (0o700, false),
            (0o640, true),
            (0o604, true),
            (0o620, true),
            (0o644, true),
        ] {
            std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
            assert_eq!(is_open_to_others(&path), is_open, "{mode:o}");
        }
        assert!(!is_open_to_others(&dir.path().join("none")));
    }
}
