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
	"path/filepath"
	"strings"
	"syscall"

	"github.com/fangyuan468/matrixone-rs/internal/gateway"
	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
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
	if len(os.Args) < 2 || os.Args[1] != "serve" {
		return errors.New("usage: mors version | mors ping [--listen 127.0.0.1:16001] [--user local] | mors serve --data DIR [--listen 127.0.0.1:16001] [--user local] [--allow-non-loopback] [--max-connections 32] [--transaction-isolation REPEATABLE-READ|READ-COMMITTED]; set MORS_PASSWORD")
	}
	flags := flag.NewFlagSet("serve", flag.ContinueOnError)
	data := flags.String("data", "", "required, independent data directory")
	listen := flags.String("listen", "127.0.0.1:16001", "TCP listen address")
	user := flags.String("user", "local", "single local principal")
	allowNonLoopback := flags.Bool("allow-non-loopback", false, "explicitly permit container or other non-loopback listeners")
	disableLocalInfile := flags.Bool("disable-local-infile", false, "reject client LOCAL INFILE uploads")
	maxConnections := flags.Int("max-connections", gateway.DefaultMaxConnections, "maximum concurrent connections (1–64)")
	transactionIsolation := flags.String("transaction-isolation", "REPEATABLE-READ", "default transaction isolation (REPEATABLE-READ or READ-COMMITTED)")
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

// Publish a new database only after its existing bootstrap owner has committed.
// A crash before rename leaves the destination untouched; a crash after rename
// leaves a fully initialized database that can be opened normally.
func openService(path, isolation, user, password string) (*kernel.Engine, error) {
	if strings.ContainsAny(user, ":#\x00") {
		return nil, errors.New("invalid bootstrap user")
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		return nil, err
	}
	info, err := os.Lstat(abs)
	newDatabase := os.IsNotExist(err)
	if err != nil && !newDatabase {
		return nil, err
	}
	if err == nil && info.Mode()&os.ModeSymlink != 0 {
		abs, err = filepath.EvalSymlinks(abs)
		if err != nil {
			return nil, err
		}
		info, err = os.Stat(abs)
		if err != nil {
			return nil, err
		}
	}
	if err == nil && info.IsDir() {
		entries, err := os.ReadDir(abs)
		if err != nil {
			return nil, err
		}
		newDatabase = len(entries) == 0
	}
	if !newDatabase {
		return kernel.OpenService(path, isolation, false)
	}
	parent := filepath.Dir(abs)
	if err := os.MkdirAll(parent, 0700); err != nil {
		return nil, err
	}
	stage, err := os.MkdirTemp(parent, ".mors-init-")
	if err != nil {
		return nil, err
	}
	published := false
	defer func() {
		if !published {
			_ = os.RemoveAll(stage) // private directory created by this invocation
		}
	}()
	engine, err := kernel.OpenService(stage, isolation, true)
	if err != nil {
		return nil, err
	}
	var verifier [20]byte
	copy(verifier[:], mysql.NativePasswordHash([]byte(password)))
	initErr := engine.InitializeBootstrap(user, verifier)
	closeErr := engine.Close()
	if initErr != nil {
		return nil, initErr
	}
	if closeErr != nil {
		return nil, closeErr
	}
	if err := syncDirectory(stage); err != nil {
		return nil, err
	}
	// os.Rename refuses an existing directory even when it is empty. POSIX
	// rename atomically replaces an empty directory and rejects a nonempty one.
	if err := syscall.Rename(stage, abs); err != nil {
		return nil, err
	}
	published = true
	if err := syncDirectory(parent); err != nil {
		return nil, err
	}
	return kernel.OpenService(abs, isolation, false)
}

func syncDirectory(path string) error {
	dir, err := os.Open(path)
	if err != nil {
		return err
	}
	err = dir.Sync()
	return errors.Join(err, dir.Close())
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
	conn, err := client.Connect(*listen, *user, password, "")
	if err != nil {
		return err
	}
	defer conn.Close()
	return conn.Ping()
}
