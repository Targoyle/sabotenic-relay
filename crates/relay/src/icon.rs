use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::config::Web;

pub const ICON_PATH: &str = "/icon.png";
const MAX_FILE_BYTES: u64 = 256 * 1024;
const PNG_SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

#[derive(Debug, thiserror::Error)]
#[error("cannot use the web.icon file ({path}): {reason}")]
pub struct IconError {
    path: PathBuf,
    reason: IconFailure,
}

#[derive(Debug, thiserror::Error)]
enum IconFailure {
    #[error(transparent)]
    Read(#[from] io::Error),
    #[error("not a regular file")]
    NotAFile,
    #[error("too large (the limit is {MAX_FILE_BYTES} bytes)")]
    TooLarge,
    #[error("not a PNG")]
    NotPng,
}

#[derive(Debug)]
pub struct Icon {
    png: Box<[u8]>,
}

impl Icon {
    pub const HEADERS: [(&str, &str); 3] = [
        ("Content-Type", "image/png"),
        ("X-Content-Type-Options", "nosniff"),
        ("Cache-Control", "public, max-age=86400"),
    ];

    pub fn load(web: &Web) -> Result<Option<Self>, IconError> {
        let path = &web.icon;
        if path.as_os_str().is_empty() {
            return Ok(None);
        }
        match read(path) {
            Ok(png) => Ok(Some(Self {
                png: png.into_boxed_slice(),
            })),
            Err(reason) => Err(IconError {
                path: path.clone(),
                reason,
            }),
        }
    }

    pub fn png(&self) -> &[u8] {
        &self.png
    }
}

fn read(path: &Path) -> Result<Vec<u8>, IconFailure> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(IconFailure::NotAFile);
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(IconFailure::TooLarge);
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_FILE_BYTES) {
        return Err(IconFailure::TooLarge);
    }
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err(IconFailure::NotPng);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temporary_dir;

    const LARGEST: usize = 262_144;

    fn png_of(len: usize) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.resize(len, 0);
        bytes
    }

    fn load(path: &Path) -> Result<Option<Icon>, IconError> {
        Icon::load(&Web {
            icon: path.to_owned(),
            ..Web::default()
        })
    }

    #[test]
    fn 上限までの大きさの_png_を_そのまま読む() {
        let dir = temporary_dir();
        let path = dir.path().join("icon.png");
        for len in [PNG_SIGNATURE.len(), LARGEST] {
            std::fs::write(&path, png_of(len)).unwrap();
            assert_eq!(load(&path).unwrap().unwrap().png(), png_of(len));
        }
        assert!(load(Path::new("")).unwrap().is_none());
    }

    #[test]
    fn 読めないもの_大きすぎるもの_png_でないものは_場所と理由を付けて断る() {
        let dir = temporary_dir();
        let path = dir.path().join("icon.png");
        let failure_of = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            load(&path).unwrap_err().reason
        };
        assert!(matches!(
            failure_of(&png_of(LARGEST + 1)),
            IconFailure::TooLarge
        ));
        for bytes in [&b""[..], &PNG_SIGNATURE[..7], b"\xff\xd8\xff\xe0 JFIF"] {
            assert!(matches!(failure_of(bytes), IconFailure::NotPng));
        }
        let missing = dir.path().join("missing.png");
        let error = load(&missing).unwrap_err();
        assert!(matches!(error.reason, IconFailure::Read(_)));
        assert!(error.to_string().contains("missing.png"), "{error}");
        assert!(matches!(
            load(dir.path()).unwrap_err().reason,
            IconFailure::NotAFile
        ));
    }
}
