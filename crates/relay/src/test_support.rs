use std::io::{self, Write};
use std::sync::{Arc, LazyLock, Mutex};

use sabotenic_geoip::CountryCode;
use sabotenic_geoip::compose::{Composer, RecordSize};
use sabotenic_store::{Store, StoreOptions};
use tracing::Dispatch;
use tracing::level_filters::LevelFilter;

pub type TemporaryDir = tempfile::TempDir;

pub fn temporary_dir() -> TemporaryDir {
    let test_binary = std::env::current_exe().unwrap();
    tempfile::tempdir_in(test_binary.parent().unwrap()).unwrap()
}

pub fn temporary_store(map_size: usize) -> (Store, TemporaryDir) {
    let dir = temporary_dir();
    let store = Store::open(dir.path(), &StoreOptions::new(map_size)).unwrap();
    (store, dir)
}

pub fn country(code: &str) -> CountryCode {
    CountryCode::from_letters(code.as_bytes()).unwrap()
}

pub fn country_database(networks: &[(&str, u32, &str)]) -> Vec<u8> {
    networks
        .iter()
        .fold(
            Composer::new(RecordSize::Bits28).with_ipv4_aliases(),
            |composer, (address, prefix_len, code)| {
                composer.country(address.parse().unwrap(), *prefix_len, country(code))
            },
        )
        .compose()
}

#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

static MORE_THAN_ONE_SUBSCRIBER: LazyLock<[Dispatch; 2]> = LazyLock::new(|| {
    [(); 2].map(|()| {
        let silent = tracing_subscriber::fmt().with_max_level(LevelFilter::OFF);
        Dispatch::new(silent.finish())
    })
});

pub fn lines_logged_by(run: impl FnOnce()) -> Vec<String> {
    LazyLock::force(&MORE_THAN_ONE_SUBSCRIBER);
    let written = Written::default();
    let writer = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_target(false)
        .without_time()
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = written.0.lock().unwrap().clone();
    let text = String::from_utf8(bytes).unwrap();
    text.lines().map(|line| line.trim().to_owned()).collect()
}

#[test]
fn 他のスレッドが同じログを先に出力しても_このスレッドのログを収集できる() {
    fn log() {
        tracing::info!("from here");
    }

    let lines = lines_logged_by(|| {
        std::thread::spawn(log).join().unwrap();
        log();
    });
    assert_eq!(lines, ["INFO from here"]);
}
