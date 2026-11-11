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
	execSQL(t, db, "CREATE ROLE catalog_reader")
	execSQL(t, db, "GRANT SELECT ON TABLE mo_catalog.mo_user TO catalog_reader")
	execSQL(t, db, "GRANT SELECT ON TABLE mo_catalog.mo_account TO catalog_reader")
	execSQL(t, db, "GRANT SELECT ON TABLE mo_catalog.* TO catalog_reader")
	checkStatus("durable_user", "forbid")
	stop()
	db, stop = startTestServer(t, path)
	checkStatus("durable_user", "forbid")
	execSQL(t, db, "ALTER USER durable_user UNLOCK")
	checkStatus("durable_user", "unlock")
	execSQL(t, db, "REVOKE SELECT ON TABLE mo_catalog.mo_account FROM catalog_reader")
	execSQL(t, db, "REVOKE SELECT ON TABLE mo_catalog.* FROM catalog_reader")
	execSQL(t, db, "REVOKE SELECT ON TABLE mo_catalog.mo_user FROM catalog_reader")
	execSQL(t, db, "GRANT SELECT ON TABLE mo_catalog.mo_role TO catalog_reader")
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	var role string
	if err := db.QueryRow("SELECT role_name FROM mo_catalog.mo_role WHERE role_name='catalog_reader'").Scan(&role); err != nil || role != "catalog_reader" {
		t.Fatalf("role after grant and restart: %s %v", role, err)
	}
}
