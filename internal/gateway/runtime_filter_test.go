package gateway

import "testing"

func TestRuntimeFilterJoinThroughMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, statement := range []string{
		"CREATE TABLE rf_probe(k INT, payload INT)",
		"INSERT INTO rf_probe SELECT result,result FROM generate_series(0,999,1) g",
		"INSERT INTO rf_probe VALUES(NULL,0)",
		"CREATE TABLE rf_build(k INT, flag INT)",
		"INSERT INTO rf_build VALUES(1,1),(1,1),(2,1),(NULL,1)",
	} {
		execSQL(t, db, statement)
	}
	for _, test := range []struct {
		query string
		want  int
	}{
		{"SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=0", 0},
		{"SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1", 3},
		{"SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1", 1},
		{"SELECT COUNT(*) FROM rf_probe p LEFT JOIN rf_build b ON p.k=b.k AND b.flag=0", 1001},
	} {
		var got int
		if err := db.QueryRow(test.query).Scan(&got); err != nil || got != test.want {
			t.Fatalf("%s: got %d, want %d: %v", test.query, got, test.want, err)
		}
	}
}

func TestBatchHashProbeThroughMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, statement := range []string{
		"CREATE TABLE bp_probe(k INT, payload INT)",
		"INSERT INTO bp_probe SELECT result,result FROM generate_series(0,2499,1) g",
		"INSERT INTO bp_probe VALUES(NULL,9)",
		"CREATE TABLE bp_build(k INT, flag INT)",
		"INSERT INTO bp_build VALUES(1,1),(1,1),(2,1),(NULL,1)",
	} {
		execSQL(t, db, statement)
	}
	for _, test := range []struct {
		query string
		want  int
	}{
		{"SELECT COUNT(*) FROM bp_probe p JOIN bp_build b ON p.k=b.k WHERE b.flag=1", 3},
		{"SELECT COUNT(*) FROM bp_probe p JOIN bp_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1", 1},
		{"SELECT COUNT(*) FROM bp_probe p LEFT JOIN bp_build b ON p.k=b.k", 2502},
	} {
		var got int
		if err := db.QueryRow(test.query).Scan(&got); err != nil || got != test.want {
			t.Fatalf("%s: got %d, want %d: %v", test.query, got, test.want, err)
		}
	}
}
