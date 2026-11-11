package server

import (
	"crypto/sha1"
	"database/sql"
	"fmt"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

type nativeFixtureCredentials map[string][20]byte

func (c nativeFixtureCredentials) GetCredential(user string) (Credential, bool, error) {
	digest, ok := c[user]
	return Credential{NativeHashes: [][20]byte{digest}, AuthPluginName: mysql.AUTH_NATIVE_PASSWORD}, ok, nil
}
func (nativeFixtureCredentials) OnAuthSuccess(*Conn) error        { return nil }
func (nativeFixtureCredentials) OnAuthFailure(*Conn, error) error { return nil }

type nativeFixtureHandler struct{ EmptyHandler }

func (nativeFixtureHandler) HandleStmtPrepare(string) (int, int, any, error) {
	return 1, 0, nil, nil
}
func (nativeFixtureHandler) HandleStmtExecute(_ any, _ string, args []any) (*mysql.Result, error) {
	if len(args) != 1 {
		return nil, fmt.Errorf("wrong argument count")
	}
	return &mysql.Result{AffectedRows: 1}, nil
}

func TestNativeVerifiersSupportMultipleIdentities(t *testing.T) {
	digest := func(password string) [20]byte {
		first := sha1.Sum([]byte(password))
		return sha1.Sum(first[:])
	}
	creds := nativeFixtureCredentials{"alpha:admin": digest("synthetic-a"), "beta:admin": digest("synthetic-b")}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	server := NewServer("8.0.30-probe", 46, mysql.AUTH_NATIVE_PASSWORD, nil, nil)
	var handlers sync.WaitGroup
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		for {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			handlers.Add(1)
			go func() {
				defer handlers.Done()
				defer conn.Close()
				_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
				wire, err := server.NewCustomizedConn(conn, creds, nativeFixtureHandler{})
				if err != nil {
					return
				}
				defer func() {
					if wire.Conn != nil {
						wire.Close()
					}
				}()
				for wire.HandleCommand() == nil {
				}
			}()
		}
	}()
	defer func() {
		listener.Close()
		<-stopped
		handlers.Wait()
	}()

	for _, tc := range []struct {
		user, password string
		allow          bool
	}{
		{"alpha:admin", "synthetic-a", true},
		{"beta:admin", "synthetic-b", true},
		{"alpha:admin", "synthetic-b", false},
		{"missing:admin", "synthetic-a", false},
	} {
		config := driver.NewConfig()
		config.Net, config.Addr = "tcp", listener.Addr().String()
		config.User, config.Passwd = tc.user, tc.password
		config.Timeout = 3 * time.Second
		connector, err := driver.NewConnector(config)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		err = db.Ping()
		if (err == nil) != tc.allow {
			db.Close()
			t.Fatalf("login %q: %v", tc.user, err)
		}
		if tc.allow {
			stmt, err := db.Prepare("SELECT ?")
			if err != nil {
				db.Close()
				t.Fatal(err)
			}
			result, err := stmt.Exec(42)
			if err != nil {
				stmt.Close()
				db.Close()
				t.Fatal(err)
			}
			if count, err := result.RowsAffected(); err != nil || count != 1 {
				t.Fatalf("statement result %d: %v", count, err)
			}
			stmt.Close()
		}
		db.Close()
	}
}
