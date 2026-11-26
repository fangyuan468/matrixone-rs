use std::{env, path::PathBuf};

fn main() {
    // The shim mirrors the bundled db/c.cc wrapper, so an externally supplied
    // library or headers cannot be assumed to have the same private ABI.
    for key in ["ROCKSDB_LIB_DIR", "ROCKSDB_INCLUDE_DIR"] {
        println!("cargo:rerun-if-env-changed={key}");
        assert!(env::var_os(key).is_none(), "{key} is incompatible with the bundled transaction savepoint shim");
    }
    let sys = PathBuf::from(env::var_os("DEP_ROCKSDB_CARGO_MANIFEST_DIR")
        .expect("librocksdb-sys source directory"));
    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .include(sys.join("rocksdb/include"))
        .file("transaction_pop.cc")
        .compile("mors_rocks_transaction_pop");
    println!("cargo:rerun-if-changed=transaction_pop.cc");
}
