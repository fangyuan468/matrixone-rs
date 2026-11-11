package gateway

import (
	"math"
	"testing"
)

func TestUnsignedBigintPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	execSQL(t, db, "CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY, n BIGINT UNSIGNED)")
	if _, err := db.Exec("INSERT INTO u VALUES(?,?)", uint64(math.MaxUint64), uint64(1)<<63); err != nil {
		t.Fatal(err)
	}
	check := func() {
		t.Helper()
		var id, n uint64
		if err := db.QueryRow("SELECT id,n FROM u WHERE id=?", uint64(math.MaxUint64)).Scan(&id, &n); err != nil || id != math.MaxUint64 || n != 1<<63 {
			t.Fatalf("unsigned parameters and binary results: %d %d %v", id, n, err)
		}
		if err := db.QueryRow("SELECT n FROM u WHERE id=18446744073709551615").Scan(&n); err != nil || n != 1<<63 {
			t.Fatalf("text result: %d %v", n, err)
		}
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	check()
}
