package kernel

import (
	"context"
	"strings"
	"sync"
	"testing"
)

func TestCurrentDatabaseNativeLifecycle(t *testing.T) {
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewAuthenticatedSession(0, nil, false)
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	assertSelection := func(want bool) {
		t.Helper()
		got, err := session.HasCurrentDatabase()
		if err != nil || got != want {
			t.Fatalf("selection: got %t, want %t, error %v", got, want, err)
		}
	}
	assertSelection(false)
	if _, err := session.Execute(context.Background(), "CREATE DATABASE flist_native"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.UseDatabase("flist_native"); err != nil {
		t.Fatal(err)
	}
	assertSelection(true)
	if _, err := session.Execute(context.Background(), "DROP DATABASE flist_native"); err != nil {
		t.Fatal(err)
	}
	assertSelection(false)

	var group sync.WaitGroup
	for range 4 {
		group.Go(func() {
			for range 16 {
				selected, err := session.HasCurrentDatabase()
				if selected || (err != nil && !strings.Contains(err.Error(), "session is closed")) {
					t.Errorf("selection during close: got %t, error %v", selected, err)
				}
			}
		})
	}
	group.Go(func() {
		if err := session.Close(); err != nil {
			t.Error(err)
		}
	})
	group.Wait()
	if _, err := session.HasCurrentDatabase(); err == nil {
		t.Fatal("closed session served a database selection")
	}
}
