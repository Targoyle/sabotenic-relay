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
