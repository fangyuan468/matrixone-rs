package kernel

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

// The fixture creates namespaces through Rust's internal API, not a release
// ABI or SQL operation. Account creation must eventually own that transaction.
func seedTenantFixture(t *testing.T, path string) {
	t.Helper()
	engine, err := Open(path)
	if err != nil {
		t.Fatal(err)
	}
	if err = engine.Close(); err != nil {
		t.Fatal(err)
	}
	args := []string{"test", "--locked", "-q", "-p", "mors-bridge", "--lib"}
	if _, err = os.Stat(filepath.Join(path, "mors.rocks", "CURRENT")); err == nil {
		args = append(args, "--features", "rocks-sql")
	} else if !os.IsNotExist(err) {
		t.Fatal(err)
	}
	cmd := exec.Command("cargo", append(args, "database::tests::seed_tenant_fixture", "--", "--exact", "--ignored")...)
	cmd.Dir = "../.."
	cmd.Env = append(os.Environ(), "MORS_TEST_TENANT_FIXTURE="+path)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("seed Rust tenant fixture: %v\n%s", err, output)
	}
}

func TestTenantSessionsAcrossNativeBoundary(t *testing.T) {
	path := t.TempDir()
	seedTenantFixture(t, path)
	engine, err := Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	if _, err := engine.NewTenantSession(0); err == nil {
		t.Fatal("tenant path opened system namespace")
	}
	if _, err := engine.NewTenantSession(13); err == nil {
		t.Fatal("unknown tenant namespace accepted")
	} else {
		var native *Error
		if !errors.As(err, &native) || native.Code != 1045 {
			t.Fatalf("unknown namespace: %v", err)
		}
	}
	system, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer system.Close()
	a, err := engine.NewTenantSession(11)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Close()
	b, err := engine.NewTenantSession(12)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	ctx := context.Background()
	run := func(session *Session, query string) Reply {
		t.Helper()
		reply, err := session.Execute(ctx, query)
		if err != nil {
			t.Fatalf("%s: %v", query, err)
		}
		return reply
	}
	for _, item := range []struct {
		session *Session
		value   string
	}{{system, "10"}, {a, "20"}, {b, "30"}} {
		run(item.session, "CREATE TABLE same_name(id INT PRIMARY KEY, n INT)")
		run(item.session, "INSERT INTO same_name VALUES(1,"+item.value+")")
		if got := run(item.session, "SELECT n FROM same_name").Rows; len(got) != 1 || string(got[0][0].Value) != item.value {
			t.Fatalf("unexpected tenant result: %+v", got)
		}
	}
	run(a, "CREATE DATABASE tenant_a_private")
	if _, err := b.UseDatabase("tenant_a_private"); err == nil {
		t.Fatal("other tenant accessed private database")
	}
	run(a, "BEGIN")
	run(a, "UPDATE same_name SET n=99 WHERE id=1")
	if err := a.Close(); err != nil {
		t.Fatal(err)
	}
	again, err := engine.NewTenantSession(11)
	if err != nil {
		t.Fatal(err)
	}
	defer again.Close()
	if got := run(again, "SELECT n FROM same_name").Rows; len(got) != 1 || string(got[0][0].Value) != "20" {
		t.Fatalf("closing tenant did not roll back: %+v", got)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := engine.NewTenantSession(11); err == nil {
		t.Fatal("closed engine opened tenant session")
	}
	run(again, "SELECT n FROM same_name") // child keeps the engine alive
	for _, session := range []*Session{system, b, again} {
		if err := session.Close(); err != nil {
			t.Fatal(err)
		}
	}
	reopened, err := Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer reopened.Close()
	for _, item := range []struct {
		id    uint64
		value string
	}{{11, "20"}, {12, "30"}} {
		session, err := reopened.NewTenantSession(item.id)
		if err != nil {
			t.Fatal(err)
		}
		got := run(session, "SELECT n FROM same_name").Rows
		if len(got) != 1 || string(got[0][0].Value) != item.value {
			t.Fatalf("tenant %d after restart: %+v", item.id, got)
		}
		if err := session.Close(); err != nil {
			t.Fatal(err)
		}
	}
}
