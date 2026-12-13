// Mirrors the private C wrapper in the pinned RocksDB 11.8.1 db/c.cc.
// The Rust transaction owns the wrapper and remains alive throughout the call.
#include "rocksdb/utilities/transaction.h"
#include "rocksdb/c.h"
#include "rocksdb/version.h"

static_assert(ROCKSDB_MAJOR == 11 && ROCKSDB_MINOR == 8 && ROCKSDB_PATCH == 1,
              "revalidate transaction wrapper layout before updating RocksDB");

struct rocksdb_transaction_t {
  rocksdb::Transaction* rep;
};

extern "C" __attribute__((visibility("hidden"))) bool
mors_rocks_transaction_pop_savepoint(rocksdb_transaction_t* txn) {
  return txn->rep->PopSavePoint().ok();
}
