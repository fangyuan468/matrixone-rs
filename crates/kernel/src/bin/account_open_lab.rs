//! Disposable synthetic v8 fixtures for measuring account-directory startup.
use mors_kernel::engine::Engine;
use rocksdb::{DB, Options, WriteBatch, WriteOptions};
use std::{env, path::Path, time::Instant};

const MARKER: &str = "synthetic account-open fixture v1\n";

fn seed(path: &Path, count: u64) {
    assert!(count > 0);
    // Never seed into an existing directory or database.
    std::fs::create_dir(path).unwrap();
    drop(Engine::open(path).unwrap());
    let db = DB::open(&Options::default(), path.join("mors.rocks")).unwrap();
    let mut batch = WriteBatch::default();
    // Reproduce the native ordered-table layout for this disposable v8 fixture.
    for (table, types) in [
        ("accounts_v1", "&str:&[u8]"),
        ("account_admins_v1", "&str:&[u8]"),
        ("tenants_v1", "u64:u8"),
        ("databases_v1", "&str:u8"),
        ("format", "&str:u64"),
    ] {
        let marker = [b"\0", table.as_bytes()].concat();
        if let Some(existing) = db.get(&marker).unwrap() {
            assert_eq!(existing, types.as_bytes());
        } else {
            batch.put(marker, types);
        }
    }
    let key = |table: &str, suffix: &[u8]| [b"\x01", table.as_bytes(), b"\0", suffix].concat();
    for id in 1..=count {
        let name = format!("acct{id:016x}");
        let body = format!("{{\"tenant\":{id},\"admin\":\"admin\"}}");
        let prefix = format!("\x01{id:016x}/");
        batch.put(key("accounts_v1", name.as_bytes()), body);
        batch.put(
            key("account_admins_v1", format!("{prefix}admin").as_bytes()),
            [7u8; 20],
        );
        batch.put(key("tenants_v1", &id.to_be_bytes()), [1]);
        batch.put(
            key("databases_v1", format!("{prefix}default").as_bytes()),
            [1],
        );
    }
    batch.put(key("format", b"version"), 8u64.to_le_bytes());
    batch.put(key("format", b"last_account_id"), count.to_le_bytes());
    let mut writes = WriteOptions::default();
    writes.set_sync(true);
    db.write_opt(batch, &writes).unwrap();
    std::fs::write(path.join(".synthetic-account-open"), MARKER).unwrap();
    println!("seeded={count}");
}

fn open(path: &Path) {
    assert_eq!(
        std::fs::read_to_string(path.join(".synthetic-account-open")).unwrap(),
        MARKER
    );
    let start = Instant::now();
    let engine = Engine::open(path).unwrap();
    println!("open_ms={}", start.elapsed().as_millis());
    assert!(
        engine
            .internal_account_admin("acct0000000000000001", "admin")
            .unwrap()
            .is_some()
    );
}

fn main() {
    let args: Vec<String> = env::args().collect();
    match args.as_slice() {
        [_, command, path, count] if command == "seed" => {
            seed(Path::new(path), count.parse().unwrap())
        }
        [_, command, path] if command == "open" => open(Path::new(path)),
        _ => panic!("usage: account-open-lab seed NEW_SYNTHETIC_DIR COUNT | open SYNTHETIC_DIR"),
    }
}
