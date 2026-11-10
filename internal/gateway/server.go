package gateway

import (
	"context"
	"errors"
	"fmt"
	"log"
	"net"
	"sync"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/server"
)

// Serve is deliberately local-only until TLS and multi-tenant authorization are implemented.
func Serve(ctx context.Context, listener net.Listener, engine *kernel.Engine, user, password string) error {
	addr, ok := listener.Addr().(*net.TCPAddr)
	if !ok || !addr.IP.IsLoopback() {
		return errors.New("local-alpha requires a loopback TCP listener")
	}
	if user == "" || password == "" {
		return errors.New("user and password are required")
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	conf := server.NewServer("8.0.30-mo-rust-local-alpha", 46, mysql.AUTH_NATIVE_PASSWORD, nil, nil)
	var mu sync.Mutex
	conns := make(map[net.Conn]struct{})
	var wg sync.WaitGroup
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		<-ctx.Done()
		_ = listener.Close()
		mu.Lock()
		defer mu.Unlock()
		for conn := range conns {
			_ = conn.Close()
		}
	}()
	defer func() { cancel(); <-stopped; wg.Wait() }()
	for {
		conn, err := listener.Accept()
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		mu.Lock()
		if len(conns) >= 8 || ctx.Err() != nil {
			mu.Unlock()
			_ = conn.Close()
			continue
		}
		conns[conn] = struct{}{}
		mu.Unlock()
		wg.Go(func() {
			defer func() {
				if recover() != nil {
					log.Print("closing malformed protocol connection after handler panic")
				}
			}()
			defer func() { _ = conn.Close(); mu.Lock(); delete(conns, conn); mu.Unlock() }()
			session, err := engine.NewSession()
			if err != nil {
				return
			}
			defer session.Close()
			h := &handler{session: session, ctx: ctx}
			// Bound aggregate input per command, including fragmented packets.
			bounded := &boundedConn{Conn: conn, remaining: 128 * 1024}
			_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
			provider := server.NewInMemoryAuthenticationHandler(mysql.AUTH_NATIVE_PASSWORD)
			if err := provider.AddUser(user, password, mysql.AUTH_NATIVE_PASSWORD); err != nil {
				return
			}
			wire, err := conf.NewCustomizedConn(bounded, handshakeAuth{provider, h}, h)
			if err != nil {
				return
			}
			defer func() {
				// HandleCommand closes and clears Conn on QUIT/read errors.
				if wire.Conn != nil {
					wire.Close()
				}
			}()
			h.wire = wire
			wire.SetStatus(mysql.SERVER_STATUS_AUTOCOMMIT)
			for ctx.Err() == nil {
				bounded.remaining = 128 * 1024
				_ = conn.SetDeadline(time.Now().Add(30 * time.Second))
				if err := wire.HandleCommand(); err != nil {
					return
				}
			}
		})
	}
}

type boundedConn struct {
	net.Conn
	remaining int
}

func (c *boundedConn) Read(buffer []byte) (int, error) {
	if c.remaining <= 0 {
		return 0, errors.New("command exceeds 128 KiB wire budget")
	}
	if len(buffer) > c.remaining {
		buffer = buffer[:c.remaining]
	}
	n, err := c.Conn.Read(buffer)
	c.remaining -= n
	return n, err
}

type handshakeAuth struct {
	*server.InMemoryAuthenticationHandler
	h *handler
}

func (a handshakeAuth) OnAuthSuccess(_ *server.Conn) error {
	a.h.authenticated = true
	if a.h.pendingDB != "" {
		return a.h.UseDB(a.h.pendingDB)
	}
	return nil
}

type handler struct {
	authenticated bool
	pendingDB     string
	session       *kernel.Session
	ctx           context.Context
	wire          *server.Conn
	prepared      int
}

func protocolError(err error) error {
	var native *kernel.Error
	if errors.As(err, &native) {
		return &mysql.MyError{Code: native.Code, State: native.State, Message: native.Message}
	}
	return mysql.NewError(1105, err.Error())
}
func unsupported() error {
	return &mysql.MyError{Code: 1235, State: "0A000", Message: "protocol operation is not implemented"}
}
func (h *handler) UseDB(name string) error {
	// go-mysql parses the initial database before checking the password. Defer
	// the lookup until its authentication-success hook, before the OK packet.
	if !h.authenticated {
		h.pendingDB = name
		return nil
	}
	reply, err := h.session.UseDatabase(name)
	if err != nil {
		return protocolError(err)
	}
	h.updateStatus(reply)
	return nil
}
func (h *handler) updateStatus(reply kernel.Reply) {
	if h.wire == nil {
		return
	}
	if reply.Autocommit {
		h.wire.SetStatus(mysql.SERVER_STATUS_AUTOCOMMIT)
	} else {
		h.wire.UnsetStatus(mysql.SERVER_STATUS_AUTOCOMMIT)
	}
	if reply.InTransaction {
		h.wire.SetStatus(mysql.SERVER_STATUS_IN_TRANS)
	} else {
		h.wire.UnsetStatus(mysql.SERVER_STATUS_IN_TRANS)
	}
}
func (h *handler) query(query string, args []any, binaryRows bool) (*mysql.Result, error) {
	ctx, cancel := context.WithTimeout(h.ctx, 5*time.Second)
	defer cancel()
	reply, err := h.session.Execute(ctx, query, args...)
	if err != nil {
		return nil, protocolError(err)
	}
	h.updateStatus(reply)
	out, err := result(reply, binaryRows)
	if err != nil {
		return nil, protocolError(err)
	}
	return out, nil
}
func (h *handler) HandleQuery(query string) (*mysql.Result, error)        { return h.query(query, nil, false) }
func (h *handler) HandleFieldList(string, string) ([]*mysql.Field, error) { return nil, unsupported() }
func (h *handler) HandleStmtPrepare(query string) (int, int, any, error) {
	if h.prepared >= 32 {
		return 0, 0, nil, mysql.NewError(1461, "maximum 32 prepared statements per connection")
	}
	reply, err := h.session.Prepare(h.ctx, query)
	if err != nil {
		return 0, 0, nil, protocolError(err)
	}
	h.prepared++
	return reply.Parameters, len(reply.Columns), query, nil
}
func (h *handler) HandleStmtExecute(context any, query string, args []any) (*mysql.Result, error) {
	if text, ok := context.(string); !ok || text != query {
		return nil, fmt.Errorf("invalid prepared statement context")
	}
	// v1.16 attaches a wire type to length-encoded parameters. The kernel's
	// existing interface accepts their raw bytes as it did with v1.13.
	for i, arg := range args {
		if value, ok := arg.(mysql.TypedBytes); ok {
			args[i] = value.Bytes
		}
	}
	return h.query(query, args, true)
}
func (h *handler) HandleStmtClose(any) error {
	if h.prepared > 0 {
		h.prepared--
	}
	return nil
}
func (h *handler) HandleOtherCommand(byte, []byte) error { return unsupported() }
