use sabotenic_geoip::CountryCode;
use sabotenic_geoip::compose::{Composer, RecordSize};
use sabotenic_store::{Store, StoreOptions};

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
