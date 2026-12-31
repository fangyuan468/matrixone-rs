package gateway

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"log"
	"net"
	"runtime/debug"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"

	server "github.com/fangyuan468/matrixone-rs/internal/gateway/mysqlproto"
	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/stmt"
)

// MaxConnections matches the bridge's process-wide native session limit.
const MaxConnections = 1024
const DefaultMaxConnections = 64
const commandWriteTimeout = 30 * time.Second

type ServeOptions struct {
	MaxConnections     int
	AllowNonLoopback   bool
	DisableLocalInfile bool
}

// Serve preserves the local-only default used by existing hosts and tests.
func Serve(ctx context.Context, listener net.Listener, engine *kernel.Engine, user, password string, maxConnections int) error {
	return ServeWithOptions(ctx, listener, engine, user, password, ServeOptions{MaxConnections: maxConnections})
}

func ServeWithOptions(ctx context.Context, listener net.Listener, engine *kernel.Engine, user, password string, options ServeOptions) error {
	addr, ok := listener.Addr().(*net.TCPAddr)
	if !ok || (!addr.IP.IsLoopback() && !options.AllowNonLoopback) {
		return errors.New("non-loopback TCP listener requires explicit AllowNonLoopback")
	}
	if user == "" || password == "" {
		return errors.New("user and password are required")
	}
	if strings.ContainsAny(user, ":#") {
		return errors.New("bootstrap user cannot contain account separators")
	}
	if options.MaxConnections < 1 || options.MaxConnections > MaxConnections {
		return fmt.Errorf("max connections must be between 1 and %d", MaxConnections)
	}
	var verifier [20]byte
	copy(verifier[:], mysql.NativePasswordHash([]byte(password)))
	if err := engine.InitializeBootstrap(user, verifier); err != nil {
		return err
	}
	log.Printf("mo-rust local-alpha listening on %s; MO replacement acceptance is incomplete", listener.Addr())
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	conf := server.NewServer("8.0.30-mo-rust-local-alpha", 46, mysql.AUTH_NATIVE_PASSWORD)
	if !options.DisableLocalInfile {
		if err := conf.SetCapability(mysql.CLIENT_LOCAL_FILES); err != nil {
			return err
		}
	}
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
		if len(conns) >= options.MaxConnections || ctx.Err() != nil {
			mu.Unlock()
			_ = conn.Close()
			continue
		}
		conns[conn] = struct{}{}
		mu.Unlock()
		wg.Go(func() {
			defer func() {
				if r := recover(); r != nil {
					log.Printf("closing connection after handler panic: %v\n%s", r, debug.Stack())
				}
			}()
			defer func() { _ = conn.Close(); mu.Lock(); delete(conns, conn); mu.Unlock() }()
			// Bound aggregate input per command, including fragmented packets.
			bounded := &boundedConn{Conn: conn, remaining: commandWireBudget}
			h := &handler{ctx: ctx, bounded: bounded, localInfile: !options.DisableLocalInfile}
			defer func() {
				if h.session != nil {
					_ = h.session.Close()
				}
			}()
			_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
			wire, err := conf.NewCustomizedConn(bounded, &handshakeAuth{user: user, engine: engine, h: h}, h)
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
				bounded.beginCommand()
				bounded.waitingForCommand = true
				if err := conn.SetReadDeadline(time.Now().Add(h.idleTimeout)); err != nil {
					return
				}
				if err := wire.HandleCommandWithDeadlines(commandWriteTimeout); err != nil {
					return
				}
				bounded.finishCommand()
			}
		})
	}
}

type handshakeAuth struct {
	user     string
	engine   *kernel.Engine
	tenant   uint64
	identity *kernel.UserSessionIdentity
	attempt  *kernel.AuthAttempt
	h        *handler
}

func (a *handshakeAuth) GetCredential(user string) (server.Credential, bool, error) {
	if user == a.user {
		return a.bootstrapCredential()
	}
	// Match MO's DSN userinfo boundary: QueryEscape uses uppercase %3A, and
	// an explicit account separator takes precedence over percent decoding.
	if !strings.ContainsAny(user, ":#") {
		user = strings.ReplaceAll(user, "%3A", ":")
	}
	// MatrixOne interprets a bare username as a user of the system account.
	// Route it through the same role, password and lock checks as sys:user.
	if !strings.ContainsAny(user, ":#") {
		user = "sys:" + user
	}
	separator := ":"
	if !strings.Contains(user, separator) {
		separator = "#"
	}
	parts := strings.Split(user, separator)
	if (len(parts) != 2 && len(parts) != 3) || parts[0] == "" || parts[1] == "" {
		return server.Credential{}, false, nil
	}
	if len(parts) == 3 && parts[2] == "" {
		return server.Credential{}, false, nil
	}
	account := strings.ToLower(parts[0])
	if account == "sys" && parts[1] == a.user && (len(parts) == 2 || parts[2] == "moadmin") {
		return a.bootstrapCredential()
	}
	if len(parts) == 2 || parts[2] == "accountadmin" {
		identity, err := a.engine.LookupAccountAdmin(account, parts[1])
		if err != nil {
			return server.Credential{}, false, protocolError(err)
		}
		if identity != nil {
			a.tenant = identity.Tenant
			a.attempt = &kernel.AuthAttempt{Tenant: identity.Tenant, User: parts[1], Verifier: identity.Verifier}
			return server.Credential{AuthPluginName: mysql.AUTH_NATIVE_PASSWORD, NativeHashes: [][20]byte{identity.Verifier}}, true, nil
		}
	}
	role := ""
	if len(parts) == 3 {
		role = parts[2]
	}
	identity, err := a.engine.LookupAccountUser(account, parts[1], role)
	if err != nil {
		return server.Credential{}, false, protocolError(err)
	}
	if identity == nil {
		return server.Credential{}, false, nil
	}
	a.identity = &identity.Session
	a.attempt = &kernel.AuthAttempt{Tenant: identity.Session.Tenant, User: identity.Session.User, UserID: identity.Session.UserID, Verifier: identity.Verifier}
	return server.Credential{AuthPluginName: mysql.AUTH_NATIVE_PASSWORD, NativeHashes: [][20]byte{identity.Verifier}}, true, nil
}

func (a *handshakeAuth) bootstrapCredential() (server.Credential, bool, error) {
	verifier, err := a.engine.BootstrapVerifier()
	if err != nil {
		return server.Credential{}, false, protocolError(err)
	}
	a.attempt = &kernel.AuthAttempt{User: a.user, Bootstrap: true, Verifier: verifier}
	return server.Credential{AuthPluginName: mysql.AUTH_NATIVE_PASSWORD, NativeHashes: [][20]byte{verifier}}, true, nil
}

func (a *handshakeAuth) OnAuthSuccess(wire *server.Conn) error {
	if a.attempt == nil {
		return mysql.NewError(1045, "authentication identity unavailable")
	}
	// Register tenant administrators before the final verifier check. Restore
	// cannot swap their credentials while this session exists. A failed
	// handshake closes the pending session in the connection defer.
	if a.tenant != 0 && a.identity == nil {
		var err error
		a.h.session, err = a.engine.NewAuthenticatedSession(a.tenant, nil, wire.HasCapability(mysql.CLIENT_INTERACTIVE))
		if err != nil {
			return protocolError(err)
		}
	}
	a.attempt.Matched = true
	if err := a.engine.RecordAuthAttempt(*a.attempt); err != nil {
		return protocolError(err)
	}
	if a.h.session == nil {
		var err error
		a.h.session, err = a.engine.NewAuthenticatedSession(a.tenant, a.identity, wire.HasCapability(mysql.CLIENT_INTERACTIVE))
		if err != nil {
			return err
		}
	}
	a.h.idleTimeout = time.Duration(a.h.session.InitialWaitTimeout()) * time.Second
	a.h.authenticated = true
	if a.h.pendingDB != "" {
		return a.h.UseDB(a.h.pendingDB)
	}
	return nil
}

func (a *handshakeAuth) OnAuthFailure(_ *server.Conn, err error) error {
	if a.attempt == nil || !errors.Is(err, server.ErrAccessDenied) {
		return nil
	}
	if err := a.engine.RecordAuthAttempt(*a.attempt); err != nil {
		return protocolError(err)
	}
	return nil
}

type handler struct {
	authenticated bool
	pendingDB     string
	session       *kernel.Session
	ctx           context.Context
	wire          *server.Conn
	bounded       *boundedConn
	prepared      int
	preparedIDs   map[*stmt.PreparedStmt]uint64
	idleTimeout   time.Duration
	localInfile   bool
}

func protocolError(err error) error {
	var native *kernel.Error
	if errors.As(err, &native) {
		if strings.HasPrefix(native.Message, "storage failure:") {
			log.Printf("native %s", native.Message)
		}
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
	if reply.WaitTimeout != 0 {
		h.idleTimeout = time.Duration(reply.WaitTimeout) * time.Second
	}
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

// watchQueryConnection observes disconnects even when commands are pipelined.
// It is the only reader until stop returns; later commands are replayed in order.
func watchQueryConnection(bounded *boundedConn, cancel context.CancelFunc) func() {
	conn := bounded.Conn
	_, ok := conn.(syscall.Conn)
	if !ok {
		return func() {}
	}
	var prefix [5]byte
	prefixLen := 0
	queued := len(bounded.ahead)
	if bounded.reader != nil {
		queued += bounded.reader.Buffered()
		buffered, _ := bounded.reader.Peek(bounded.reader.Buffered())
		prefixLen = copy(prefix[:], buffered)
	}
	prefixLen += copy(prefix[prefixLen:], bounded.ahead)
	done := make(chan struct{})
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		var data [4096]byte
		for {
			if prefixLen == len(prefix) && prefix[0] == 1 && prefix[1] == 0 && prefix[2] == 0 && prefix[3] == 0 && prefix[4] == mysql.COM_QUIT {
				cancel()
				_ = conn.Close()
				return
			}
			n, err := conn.Read(data[:])
			if n > 0 {
				if queued+n > commandWireBudget {
					cancel()
					_ = conn.Close()
					return
				}
				bounded.ahead = append(bounded.ahead, data[:n]...)
				queued += n
				prefixLen += copy(prefix[prefixLen:], data[:n])
			}
			if err != nil {
				select {
				case <-done:
				default:
					cancel()
					_ = conn.Close()
				}
				return
			}
			if n == 0 {
				cancel()
				_ = conn.Close()
				return
			}
		}
	}()
	var once sync.Once
	return func() {
		once.Do(func() {
			select {
			case <-stopped:
				return
			default:
			}
			close(done)
			_ = conn.SetReadDeadline(time.Now())
			<-stopped
			_ = conn.SetReadDeadline(time.Time{})
		})
	}
}

func checkPreparedColumns(prepared *stmt.PreparedStmt, actualFields []*mysql.Field) error {
	if prepared == nil {
		return nil
	}
	fields, fieldErr := prepared.GetColumnFields()
	if fieldErr != nil {
		return protocolError(fieldErr)
	}
	if len(fields) != len(actualFields) {
		return mysql.NewDefaultError(mysql.ER_NEED_REPREPARE)
	}
	calendar := func(typ byte) bool {
		return typ == mysql.MYSQL_TYPE_DATE || typ == mysql.MYSQL_TYPE_DATETIME || typ == mysql.MYSQL_TYPE_TIMESTAMP || typ == mysql.MYSQL_TYPE_TIME
	}
	for i, field := range fields {
		// Connector/J retains prepare-time signedness and may decode calendar
		// rows using the prepare-time type even if the table was replaced.
		actual := actualFields[i]
		calendarChanged := (field.Type != actual.Type && (calendar(field.Type) || calendar(actual.Type))) ||
			(field.Type == actual.Type && (field.Type == mysql.MYSQL_TYPE_DATETIME || field.Type == mysql.MYSQL_TYPE_TIMESTAMP) && field.Decimal != actual.Decimal)
		if calendarChanged || (field.Flag^actual.Flag)&mysql.UNSIGNED_FLAG != 0 {
			return mysql.NewDefaultError(mysql.ER_NEED_REPREPARE)
		}
	}
	return nil
}

func (h *handler) query(query string, args []any, binaryRows bool) (*mysql.Result, error) {
	return h.queryWithPrepared(query, args, binaryRows, nil, 0)
}

func (h *handler) queryWithPrepared(query string, args []any, binaryRows bool, prepared *stmt.PreparedStmt, preparedID uint64) (*mysql.Result, error) {
	query, err := normalizeBinaryQuery(query)
	if err != nil {
		return nil, protocolError(err)
	}
	ctx, cancel := context.WithCancel(h.ctx)
	defer cancel()
	stop := watchQueryConnection(h.bounded, cancel)
	defer stop()
	builder := typedResult{binary: binaryRows}
	var stream *server.ResultsetStream
	var schemaErr error
	onSchema := func(columns []kernel.Column) error {
		if err := builder.schema(columns); err != nil {
			return err
		}
		if err := checkPreparedColumns(prepared, builder.rs.Fields); err != nil {
			schemaErr = err
			return err
		}
		if h.wire != nil {
			s, err := h.wire.BeginResultsetStream(builder.rs.Fields, commandWriteTimeout)
			if err != nil {
				return err
			}
			stream = s
			builder.emit = stream.WriteRow
		}
		return nil
	}
	onBatch := func(b *kernel.TypedBatch) error {
		if stream != nil {
			if err := stream.RefreshWriteDeadline(); err != nil {
				return err
			}
		}
		return builder.batch(b)
	}
	var staged jsonResultRows
	defer staged.close()
	var onJSON func(kernel.Reply) error
	if h.wire != nil {
		onJSON = func(frame kernel.Reply) error {
			if staged.file == nil {
				rs, err := buildResultsetFields(frame.Columns, binaryRows)
				if err != nil {
					return err
				}
				if err := checkPreparedColumns(prepared, rs.Fields); err != nil {
					schemaErr = err
					return err
				}
				if err := staged.open(frame.Columns, rs.Fields); err != nil {
					return err
				}
			}
			return staged.append(ctx, frame.Rows, binaryRows)
		}
	}
	var reply kernel.Reply
	var typed bool
	if preparedID != 0 {
		reply, typed, err = h.session.ExecuteStreamWithJSONPreparedID(ctx, query, preparedID, args, onSchema, onBatch, onJSON)
	} else {
		reply, typed, err = h.session.ExecuteStreamWithJSON(ctx, query, binaryRows, args, onSchema, onBatch, onJSON)
	}
	if err != nil {
		if stream != nil {
			stream.Abort()
		}
		if schemaErr != nil {
			return nil, schemaErr
		}
		return nil, protocolError(err)
	}
	h.updateStatus(reply)
	if staged.file != nil {
		if err := staged.send(ctx, h.wire); err != nil {
			return nil, protocolError(err)
		}
		return server.StreamedResult, nil
	}
	if typed {
		if stream != nil {
			if err := stream.Finish(); err != nil {
				stream.Abort()
				return nil, protocolError(err)
			}
			return server.StreamedResult, nil
		}
		out := buildResultHeader(reply)
		out.Resultset = builder.rs
		return out, nil
	}
	out, err := result(reply, binaryRows)
	if err != nil {
		return nil, protocolError(err)
	}
	if out.Resultset != nil {
		if err := checkPreparedColumns(prepared, out.Resultset.Fields); err != nil {
			return nil, err
		}
	}
	return out, nil
}
func (h *handler) HandleQuery(query string) (*mysql.Result, error) {
	path, err := h.session.LocalInfile(h.ctx, query)
	if err != nil {
		return nil, protocolError(err)
	}
	if path == nil {
		return h.query(query, nil, false)
	}
	if !h.localInfile || !h.wire.HasCapability(mysql.CLIENT_LOCAL_FILES) {
		return nil, mysql.NewError(1148, "client does not permit LOCAL INFILE")
	}
	h.bounded.beginLocal()
	_ = h.bounded.SetDeadline(time.Now().Add(30 * time.Second))
	complete := false
	ctx, cancel := context.WithCancel(h.ctx)
	defer cancel()
	stopWatch := func() {}
	reply, err := h.session.ExecuteLocal(ctx, query, func(push func([]byte) error) error {
		var inputErr error
		readErr := h.wire.LocalInfile(*path, func(data []byte) error {
			if inputErr == nil {
				inputErr = push(data)
			}
			return h.bounded.SetReadDeadline(time.Now().Add(30 * time.Second))
		})
		complete = readErr == nil
		if readErr != nil {
			return readErr
		}
		// The upload deadline ends at the terminator. Keep observing disconnects
		// while native execution finishes and commits.
		if err := h.bounded.SetReadDeadline(time.Time{}); err != nil {
			return err
		}
		stopWatch = watchQueryConnection(h.bounded, cancel)
		return inputErr
	})
	stopWatch()
	if err != nil {
		if !complete { // Unconsumed file bytes must never become another command.
			h.wire.Close()
		}
		return nil, protocolError(err)
	}
	h.updateStatus(reply)
	out, err := result(reply, false)
	if err != nil {
		return nil, protocolError(err)
	}
	return out, nil
}
func (h *handler) HandleFieldList(string, string) ([]*mysql.Field, error) {
	selected, err := h.session.HasCurrentDatabase()
	if err != nil {
		return nil, protocolError(err)
	}
	if !selected {
		return nil, &mysql.MyError{Code: 1046, State: "HY000", Message: "No database selected"}
	}
	// MatrixOne disables field enumeration after checking the selected database.
	return nil, nil
}
func (h *handler) HandleStmtPrepare(query string) (int, int, any, error) {
	if h.prepared >= maxPreparedStatements {
		return 0, 0, nil, mysql.NewError(1461, "maximum 32 prepared statements per connection")
	}
	query, err := normalizeBinaryQuery(query)
	if err != nil {
		return 0, 0, nil, protocolError(err)
	}
	reply, preparedID, err := h.session.PrepareWithID(h.ctx, query)
	if err != nil {
		return 0, 0, nil, protocolError(err)
	}
	metadata, err := result(reply, true)
	if err != nil {
		_ = h.session.ReleasePrepared(preparedID)
		return 0, 0, nil, protocolError(err)
	}
	prepared := &stmt.PreparedStmt{}
	if metadata.Resultset != nil {
		for _, field := range metadata.Resultset.Fields {
			prepared.RawColumnFields = append(prepared.RawColumnFields, field.Dump())
		}
	}
	if h.preparedIDs == nil {
		h.preparedIDs = make(map[*stmt.PreparedStmt]uint64)
	}
	h.preparedIDs[prepared] = preparedID
	h.prepared++
	return reply.Parameters, len(reply.Columns), prepared, nil
}
func (h *handler) HandleStmtExecute(context any, query string, args []any) (*mysql.Result, error) {
	prepared, ok := context.(*stmt.PreparedStmt)
	if !ok {
		return nil, fmt.Errorf("invalid prepared statement context")
	}
	// Calendar parameters carry a binary tuple rather than UTF-8 text.
	for i, arg := range args {
		if value, ok := arg.(mysql.TypedBytes); ok {
			if value.Type == mysql.MYSQL_TYPE_TIME {
				if len(value.Bytes) == 0 {
					args[i] = "00:00:00"
				} else if len(value.Bytes) == 8 || len(value.Bytes) == 12 {
					if value.Bytes[0] > 1 || value.Bytes[5] > 23 || value.Bytes[6] > 59 || value.Bytes[7] > 59 {
						return nil, mysql.ErrMalformPacket
					}
					hours := uint64(binary.LittleEndian.Uint32(value.Bytes[1:]))*24 + uint64(value.Bytes[5])
					sign := ""
					if value.Bytes[0] == 1 {
						sign = "-"
					}
					clock := fmt.Sprintf("%s%02d:%02d:%02d", sign, hours, value.Bytes[6], value.Bytes[7])
					if len(value.Bytes) == 12 {
						micros := binary.LittleEndian.Uint32(value.Bytes[8:])
						if micros > 999999 {
							return nil, mysql.ErrMalformPacket
						}
						clock += fmt.Sprintf(".%06d", micros)
					}
					args[i] = clock
				} else {
					return nil, mysql.ErrMalformPacket
				}
			} else if value.Type == mysql.MYSQL_TYPE_DATE || value.Type == mysql.MYSQL_TYPE_NEWDATE || value.Type == mysql.MYSQL_TYPE_DATETIME || value.Type == mysql.MYSQL_TYPE_TIMESTAMP {
				switch len(value.Bytes) {
				case 0:
					args[i] = "0000-00-00"
				case 4, 7, 11:
					date := fmt.Sprintf("%04d-%02d-%02d", binary.LittleEndian.Uint16(value.Bytes), value.Bytes[2], value.Bytes[3])
					if len(value.Bytes) >= 7 {
						date += fmt.Sprintf(" %02d:%02d:%02d", value.Bytes[4], value.Bytes[5], value.Bytes[6])
					}
					if len(value.Bytes) == 11 {
						microseconds := binary.LittleEndian.Uint32(value.Bytes[7:])
						if microseconds > 999999 {
							return nil, mysql.ErrMalformPacket
						}
						date += fmt.Sprintf(".%06d", microseconds)
					}
					args[i] = date
				default:
					return nil, mysql.ErrMalformPacket
				}
			} else {
				args[i] = value.Bytes
				switch value.Type {
				case mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_TINY_BLOB, mysql.MYSQL_TYPE_MEDIUM_BLOB, mysql.MYSQL_TYPE_LONG_BLOB:
					args[i] = kernel.Binary(value.Bytes)
				case mysql.MYSQL_TYPE_STRING, mysql.MYSQL_TYPE_VAR_STRING, mysql.MYSQL_TYPE_VARCHAR:
					if !utf8.Valid(value.Bytes) {
						args[i] = kernel.Binary(value.Bytes)
					}
				}
				if raw, ok := args[i].(kernel.Binary); ok && raw == nil {
					// A TypedBytes value is non-NULL, including an empty BLOB.
					args[i] = kernel.Binary{}
				}
			}
		}
	}
	preparedID := h.preparedIDs[prepared]
	result, err := h.queryWithPrepared(query, args, true, prepared, preparedID)
	if err == nil {
		// go-mysql clears these arguments only after a successful callback.
		h.bounded.releaseLongData(h.bounded.commandID)
	}
	return result, err
}
func (h *handler) HandleStmtClose(context any) error {
	if prepared, ok := context.(*stmt.PreparedStmt); ok {
		if id := h.preparedIDs[prepared]; id != 0 {
			if err := h.session.ReleasePrepared(id); err != nil {
				return protocolError(err)
			}
		}
		delete(h.preparedIDs, prepared)
	}
	if h.prepared > 0 {
		h.prepared--
	}
	return nil
}
func (h *handler) HandleOtherCommand(byte, []byte) error { return unsupported() }
