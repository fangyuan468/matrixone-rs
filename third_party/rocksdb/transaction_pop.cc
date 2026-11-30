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

// TransactionDB GetNumKeys counts currently locked keys, including keys
// acquired by GetForUpdate without a corresponding write-batch entry.
extern "C" __attribute__((visibility("hidden"))) uint64_t
mors_rocks_transaction_locked_keys(rocksdb_transaction_t* txn) {
  return txn->rep->GetNumKeys();
}

extern "C" __attribute__((visibility("hidden"))) void
mors_rocks_transaction_no_lock_wait(rocksdb_transaction_t* txn) {
  txn->rep->SetLockTimeout(0);
}

// Only called for a Rust TransactionDB transaction, whose exposed options
// use WRITE_COMMITTED. Reject 2PC and terminal states before changing options.
// 0 means native Commit was called, 1 means WAL disabled, 2 means wrong state.
// errptr follows rocksdb_transaction_commit's allocation and error contract.
extern "C" __attribute__((visibility("hidden"))) int
mors_rocks_transaction_commit_without_sync(rocksdb_transaction_t* txn,
                                          char** errptr) {
  auto* rep = txn->rep;
  if (rep->GetState() != rocksdb::Transaction::STARTED) return 2;
  auto options = *rep->GetWriteOptions();
  if (options.disableWAL) return 1;
  options.sync = false;
  rep->SetWriteOptions(options);
  rocksdb_transaction_commit(txn, errptr);
  return 0;
}
