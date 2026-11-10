package main

import (
	"crypto/sha1"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"time"

	driver "github.com/go-sql-driver/mysql"
	"vitess.io/vitess/go/mysql"
	"vitess.io/vitess/go/mysql/replication"
	"vitess.io/vitess/go/sqltypes"
	querypb "vitess.io/vitess/go/vt/proto/query"
	"vitess.io/vitess/go/vt/vtenv"
)

type handler struct {
	mysql.UnimplementedHandler
	preparedID chan uint32
	longData   chan int
}

func (handler) Env() *vtenv.Environment { return vtenv.NewTestEnv() }
func (handler) ComQuery(c *mysql.Conn, q string, cb func(*sqltypes.Result) error) error {
	if q != "select current_user" {
		return errors.New("only probe query supported")
	}
	return cb(&sqltypes.Result{Fields: []*querypb.Field{{Name: "current_user", Type: querypb.Type_VARCHAR, Charset: 33}}, Rows: [][]sqltypes.Value{{sqltypes.NewVarChar(c.User)}}})
}
func (handler) ComQueryMulti(*mysql.Conn, string, func(sqltypes.QueryResponse, bool, bool) error) error {
	return errors.New("not implemented")
}
func (h handler) ComPrepare(c *mysql.Conn, query string) ([]*querypb.Field, uint16, error) {
	if query != "select ?" {
		return nil, 0, errors.New("only probe statement supported")
	}
	h.preparedID <- c.StatementID + 1
	return nil, 1, nil
}
func (h handler) ComStmtExecute(_ *mysql.Conn, prepare *mysql.PrepareData, callback func(*sqltypes.Result) error) error {
	if prepare.PrepareStmt != "select ?" || prepare.BindVars["v1"] == nil {
		return errors.New("invalid probe parameter")
	}
	h.longData <- len(prepare.BindVars["v1"].Value)
	return callback(&sqltypes.Result{})
}
func (handler) ComRegisterReplica(*mysql.Conn, string, uint16, string, string) error {
	return errors.New("not implemented")
}
func (handler) ComBinlogDump(*mysql.Conn, string, uint32) error { return errors.New("not implemented") }
func (handler) ComBinlogDumpGTID(*mysql.Conn, string, uint64, replication.GTIDSet) error {
	return errors.New("not implemented")
}
func (handler) WarningCount(*mysql.Conn) uint16 { return 0 }

func main() {
	// Synthetic credentials exist only in this process; config contains only their double SHA-1.
	first := sha1.Sum([]byte("synthetic-a"))
	second := sha1.Sum(first[:])
	entries := map[string][]map[string]string{
		"alpha:admin": {{"MysqlNativePassword": "*" + hex.EncodeToString(second[:])}},
		"beta:admin":  {{"MysqlNativePassword": "*" + hex.EncodeToString(second[:])}},
	}
	config, err := json.Marshal(entries)
	if err != nil {
		log.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		log.Fatal(err)
	}
	static := mysql.NewAuthServerStatic("", string(config), 0)
	var auth mysql.AuthServer = checkedAuth{static}
	characterize := len(os.Args) == 2 && os.Args[1] == "--characterize-static"
	if len(os.Args) > 1 && !characterize {
		log.Fatal("usage: mysql-auth-probe [--characterize-static]")
	}
	if characterize {
		auth = static
	}
	probeHandler := handler{preparedID: make(chan uint32, 1), longData: make(chan int, 1)}
	server, err := mysql.NewFromListener(listener, auth, probeHandler, time.Second*5, time.Second*5, false, 0, 0, false)
	if err != nil {
		log.Fatal(err)
	}
	go server.Accept()
	defer server.Close()
	probe := func(user, password string, want bool) {
		cfg := driver.NewConfig()
		cfg.User = user
		cfg.Passwd = password
		cfg.Net = "tcp"
		cfg.Addr = listener.Addr().String()
		cfg.Timeout = 5 * time.Second
		connector, err := driver.NewConnector(cfg)
		if err != nil {
			log.Fatal(err)
		}
		db := sql.OpenDB(connector)
		defer db.Close()
		err = db.Ping()
		if (err == nil) != want {
			log.Fatalf("login %s success=%v want=%v: %v", user, err == nil, want, err)
		}
		if !want {
			fmt.Printf("%s rejected\n", user)
			return
		}
		var got string
		if err := db.QueryRow("select current_user").Scan(&got); err != nil || got != user {
			log.Fatalf("identity got=%q err=%v", got, err)
		}
		fmt.Printf("%s authenticated and identity bound\n", user)
	}
	probe("alpha:admin", "synthetic-a", true)
	probe("beta:admin", "synthetic-a", true)
	probe("alpha:admin", "wrong", false)
	probe("missing:admin", "synthetic-a", false)
	if characterize {
		if err := characterizeStatic(listener.Addr().String()); err != nil {
			log.Fatal(err)
		}
		return
	}
	if err := probeLengths(listener.Addr().String()); err != nil {
		log.Fatal(err)
	}
	if err := probeLongData(listener.Addr().String(), probeHandler); err != nil {
		log.Fatal(err)
	}
	if err := probePacketAllocation(auth); err != nil {
		log.Fatal(err)
	}
	probe("alpha:admin", "synthetic-a", true)
}
