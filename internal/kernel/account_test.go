package kernel

import (
	"context"
	"sync"
	"testing"

	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestAccountLookupNativeLifecycle(t *testing.T) {
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(context.Background(), "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'"); err != nil {
		t.Fatal(err)
	}
	identity, err := engine.LookupAccountAdmin("alpha", "admin")
	if err != nil || identity == nil || identity.Tenant == 0 {
		t.Fatalf("missing account identity: %v", err)
	}
	var expected [20]byte
	copy(expected[:], mysql.NativePasswordHash([]byte("synthetic")))
	if identity.Verifier != expected {
		t.Fatal("native verifier mismatch")
	}
	if unknown, err := engine.LookupAccountAdmin("alpha", "missing"); err != nil || unknown != nil {
		t.Fatalf("unknown account lookup: %v", err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 4; i++ {
		wg.Go(func() {
			for j := 0; j < 20; j++ {
				_, _ = engine.LookupAccountAdmin("alpha", "admin")
			}
		})
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	wg.Wait()
	if _, err := engine.LookupAccountAdmin("alpha", "admin"); err == nil {
		t.Fatal("lookup on closed engine succeeded")
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
}
