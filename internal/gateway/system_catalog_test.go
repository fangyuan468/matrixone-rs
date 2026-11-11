package gateway

import "testing"

func TestUserCatalogLockStatusAfterRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	checkStatus := func(user, want string) {
		t.Helper()
		var status string
		if err := db.QueryRow("SELECT status FROM mo_catalog.mo_user WHERE user_name=?", user).Scan(&status); err != nil || status != want {
			t.Fatalf("catalog status for %s: got %q, error %v", user, status, err)
		}
	}
	checkStatus("fixture", "unlock")
	execSQL(t, db, "CREATE USER durable_user IDENTIFIED BY 'synthetic-user'")
	execSQL(t, db, "ALTER USER durable_user LOCK")
	checkStatus("durable_user", "forbid")
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	checkStatus("durable_user", "forbid")
	execSQL(t, db, "ALTER USER durable_user UNLOCK")
	checkStatus("durable_user", "unlock")
}
