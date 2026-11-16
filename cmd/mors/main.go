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
	"syscall"

	"github.com/fangyuan468/matrixone-rs/internal/gateway"
	"github.com/fangyuan468/matrixone-rs/internal/kernel"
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
	if len(os.Args) < 2 || os.Args[1] != "serve" {
		return errors.New("usage: mors version | mors serve --data DIR [--listen 127.0.0.1:16001] [--user local] [--max-connections 32] [--transaction-isolation REPEATABLE-READ|READ-COMMITTED]; set MORS_PASSWORD")
	}
	flags := flag.NewFlagSet("serve", flag.ContinueOnError)
	data := flags.String("data", "", "required, independent data directory")
	listen := flags.String("listen", "127.0.0.1:16001", "loopback TCP address")
	user := flags.String("user", "local", "single local principal")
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
	if !addr.IP.IsLoopback() {
		return errors.New("local-alpha listens on loopback only")
	}
	engine, err := kernel.OpenWithTransactionIsolation(*data, *transactionIsolation)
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
	return gateway.Serve(ctx, listener, engine, *user, password, *maxConnections)
}
