//! Disposable synthetic v8 fixtures for measuring account-directory startup.
use mors_kernel::engine::Engine;
use redb::{Database, TableDefinition};
use std::{env, path::Path, time::Instant};

const ACCOUNTS: TableDefinition<&str, &[u8]> = TableDefinition::new("accounts_v1");
const ADMINS: TableDefinition<&str, &[u8]> = TableDefinition::new("account_admins_v1");
const TENANTS: TableDefinition<u64, u8> = TableDefinition::new("tenants_v1");
const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
const MARKER: &str = "synthetic account-open fixture v1\n";

fn seed(path: &Path, count: u64) {
    assert!(count > 0);
    // Never seed into an existing directory or database.
    std::fs::create_dir(path).unwrap();
    drop(Engine::open(path).unwrap());
    let db = Database::open(path.join("mors.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut accounts = tx.open_table(ACCOUNTS).unwrap();
        let mut admins = tx.open_table(ADMINS).unwrap();
        let mut tenants = tx.open_table(TENANTS).unwrap();
        let mut databases = tx.open_table(DATABASES).unwrap();
        for id in 1..=count {
            let name = format!("acct{id:016x}");
            let body = format!("{{\"tenant\":{id},\"admin\":\"admin\"}}");
            let prefix = format!("\x01{id:016x}/");
            accounts.insert(name.as_str(), body.as_bytes()).unwrap();
            admins
                .insert(format!("{prefix}admin").as_str(), &[7u8; 20][..])
                .unwrap();
            tenants.insert(id, 1).unwrap();
            databases
                .insert(format!("{prefix}default").as_str(), 1)
                .unwrap();
        }
        let mut format = tx.open_table(FORMAT).unwrap();
        format.insert("version", 8).unwrap();
        format.insert("last_account_id", count).unwrap();
    }
    tx.commit().unwrap();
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
