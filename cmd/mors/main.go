package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"net"
	"os"
	"os/signal"
	"strings"
	"syscall"

	"database/sql"

	"github.com/fangyuan468/matrixone-rs/internal/gateway"
	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run() error {
	if len(os.Args) == 2 && os.Args[1] == "version" {
		info, err := kernel.Info()
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(info)
	}
	if len(os.Args) >= 2 && os.Args[1] == "ping" {
		return runPing(os.Args[2:])
	}
	if len(os.Args) >= 2 && os.Args[1] == "verify" {
		return runVerify(os.Args[2:])
	}
	if len(os.Args) < 2 || os.Args[1] != "serve" {
		return errors.New("usage: mors version | mors ping [--listen 127.0.0.1:16001] [--user local] | mors verify --data DIR | mors serve --data DIR [--listen 127.0.0.1:16001] [--user local] [--allow-non-loopback] [--max-connections 64] [--transaction-isolation REPEATABLE-READ|READ-COMMITTED]; set MORS_PASSWORD")
	}
	flags := flag.NewFlagSet("serve", flag.ContinueOnError)
	data := flags.String("data", "", "required, independent data directory")
	listen := flags.String("listen", "127.0.0.1:16001", "TCP listen address")
	user := flags.String("user", "local", "single local principal")
	allowNonLoopback := flags.Bool("allow-non-loopback", false, "explicitly permit container or other non-loopback listeners")
	disableLocalInfile := flags.Bool("disable-local-infile", false, "reject client LOCAL INFILE uploads")
	maxConnections := flags.Int("max-connections", gateway.DefaultMaxConnections, "maximum concurrent connections (1–1024)")
	transactionIsolation := flags.String("transaction-isolation", "READ-COMMITTED", "default transaction isolation (REPEATABLE-READ or READ-COMMITTED)")
	if err := flags.Parse(os.Args[2:]); err != nil {
		return err
	}
	if flags.NArg() != 0 || *data == "" {
		return errors.New("--data is required; positional arguments are not supported")
	}
	if *maxConnections < 1 || *maxConnections > gateway.MaxConnections {
		return fmt.Errorf("--max-connections must be between 1 and %d", gateway.MaxConnections)
	}
	password := os.Getenv("MORS_PASSWORD")
	if password == "" || *user == "" {
		return errors.New("MORS_PASSWORD and --user must be non-empty")
	}
	addr, err := net.ResolveTCPAddr("tcp", *listen)
	if err != nil {
		return err
	}
	if !addr.IP.IsLoopback() && !*allowNonLoopback {
		return errors.New("non-loopback listen requires --allow-non-loopback")
	}
	engine, err := openService(*data, *transactionIsolation, *user, password)
	if err != nil {
		return err
	}
	defer engine.Close()
	listener, err := net.ListenTCP("tcp", addr)
	if err != nil {
		return err
	}
	defer listener.Close()
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	return gateway.ServeWithOptions(ctx, listener, engine, *user, password, gateway.ServeOptions{
		MaxConnections:     *maxConnections,
		AllowNonLoopback:   *allowNonLoopback,
		DisableLocalInfile: *disableLocalInfile,
	})
}

// Initialize authorization before the listener can be opened. A failed
// bootstrap is retried by the same owner when the service is restarted.
func openService(path, isolation, user, password string) (*kernel.Engine, error) {
	if strings.ContainsAny(user, ":#\x00") {
		return nil, errors.New("invalid bootstrap user")
	}
	if err := os.MkdirAll(path, 0700); err != nil {
		return nil, err
	}
	engine, err := kernel.OpenService(path, isolation, false)
	if err != nil {
		return nil, err
	}
	var verifier [20]byte
	copy(verifier[:], mysql.NativePasswordHash([]byte(password)))
	if err := engine.InitializeBootstrap(user, verifier); err != nil {
		return nil, errors.Join(err, engine.Close())
	}
	return engine, nil
}

func runPing(args []string) error {
	flags := flag.NewFlagSet("ping", flag.ContinueOnError)
	listen := flags.String("listen", "127.0.0.1:16001", "server TCP address")
	user := flags.String("user", "local", "bootstrap principal")
	if err := flags.Parse(args); err != nil {
		return err
	}
	password := os.Getenv("MORS_PASSWORD")
	if flags.NArg() != 0 || *listen == "" || *user == "" || password == "" {
		return errors.New("ping requires --listen, --user and MORS_PASSWORD; positional arguments are not supported")
	}
	cfg := driver.NewConfig()
	cfg.User = *user
	cfg.Passwd = password
	cfg.Net = "tcp"
	cfg.Addr = *listen
	cfg.AllowNativePasswords = true
	db, err := sql.Open("mysql", cfg.FormatDSN())
	if err != nil {
		return err
	}
	defer db.Close()
	return db.Ping()
}

func runVerify(args []string) error {
	flags := flag.NewFlagSet("verify", flag.ContinueOnError)
	data := flags.String("data", "", "required data directory")
	if err := flags.Parse(args); err != nil {
		return err
	}
	if flags.NArg() != 0 || *data == "" {
		return errors.New("verify requires --data DIR; positional arguments are not supported")
	}
	report, err := kernel.Verify(*data)
	if err != nil {
		return err
	}
	return json.NewEncoder(os.Stdout).Encode(report)
}
