package kernel

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"unicode/utf8"
)

// MaxNativeRequestBytes includes JSON framing around SQL and parameters.
const MaxNativeRequestBytes = 8 * 1024 * 1024

// MaxPreparedLongDataBytes is the raw long-data budget for one prepared statement.
const MaxPreparedLongDataBytes = 4 * 1024 * 1024

// MaxResultBytes is one native JSON response frame. It is not a statement result limit.
const MaxResultBytes = 8 * 1024 * 1024

type Error struct {
	Code    uint16 `json:"code"`
	State   string `json:"state"`
	Message string `json:"message"`
}

func (e *Error) Error() string { return fmt.Sprintf("%d (%s): %s", e.Code, e.State, e.Message) }

type Column struct {
	Name      string  `json:"name"`
	Kind      string  `json:"kind"`
	Dimension uint32  `json:"dimension,omitempty"`
	Length    *uint32 `json:"length,omitempty"`
	Scale     *uint32 `json:"scale,omitempty"`
	Metadata  string  `json:"metadata,omitempty"`
}
type Cell struct {
	Type  string          `json:"type"`
	Value json.RawMessage `json:"value,omitempty"`
}
type Reply struct {
	Columns       []Column `json:"columns"`
	Rows          [][]Cell `json:"rows"`
	Affected      uint64   `json:"affected"`
	InsertID      uint64   `json:"insert_id"`
	InTransaction bool     `json:"in_transaction"`
	Autocommit    bool     `json:"autocommit"`
	Parameters    int      `json:"parameters"`
	WaitTimeout   uint64   `json:"wait_timeout,omitempty"`
	Cursor        uint64   `json:"cursor,omitempty"`
}

func call(request any, out any) error {
	data, err := nativeBytes(request)
	if err != nil {
		return err
	}
	return decodeReply(data, out)
}

// The wire request is immutable across every frame of the same cursor.
func fetchRequest(handle uint64) []byte {
	buf := make([]byte, 0, 48)
	buf = append(buf, `{"op":"fetch","handle":`...)
	buf = strconv.AppendUint(buf, handle, 10)
	return append(buf, '}')
}

func decodeReply(data []byte, out any) error {
	var envelope struct {
		Value json.RawMessage `json:"value"`
		Error *Error          `json:"error"`
	}
	if err := json.Unmarshal(data, &envelope); err != nil {
		return err
	}
	if envelope.Error != nil {
		return envelope.Error
	}
	if out == nil {
		return nil
	}
	return json.Unmarshal(envelope.Value, out)
}

type Engine struct {
	mu     sync.Mutex
	handle uint64
}
type Session struct {
	typedHits, jsonHits atomic.Uint64
	initialWaitTimeout  uint64
	// Calls serialize like a MySQL connection. State lock is never held across SQL execution.
	callMu         sync.Mutex
	stateMu        sync.Mutex
	handle         uint64
	closed         bool
	nextPreparedID uint64
}

func Open(path string) (*Engine, error) {
	return OpenWithTransactionIsolation(path, "")
}

func OpenWithTransactionIsolation(path string, isolation string) (*Engine, error) {
	return open(path, isolation, false, false)
}

type VerifyReport struct {
	FormatVersion         uint64 `json:"format_version"`
	TablesChecked         uint64 `json:"tables_checked"`
	BlocksChecked         uint64 `json:"blocks_checked"`
	ColumnsChecked        uint64 `json:"columns_checked"`
	NamedSnapshotsChecked uint64 `json:"named_snapshots_checked"`
}

func Verify(path string) (VerifyReport, error) {
	var report VerifyReport
	info, err := Info()
	if err != nil {
		return report, err
	}
	if info.FeatureBits&31 != 31 {
		return report, errors.New("local SQL/vector kernel is unavailable")
	}
	if path == "" {
		return report, errors.New("--data is required")
	}
	err = call(map[string]any{"op": "verify", "path": path}, &report)
	return report, err
}

// OpenService routes persisted layouts; newLayout asserts an empty database.
func OpenService(path string, isolation string, newLayout bool) (*Engine, error) {
	return open(path, isolation, true, newLayout)
}

func open(path string, isolation string, service, newLayout bool) (*Engine, error) {
	info, err := Info()
	if err != nil {
		return nil, err
	}
	if info.FeatureBits&31 != 31 {
		return nil, errors.New("local SQL/vector kernel is unavailable")
	}
	if isolation != "" && isolation != "READ-COMMITTED" && isolation != "REPEATABLE-READ" {
		return nil, errors.New("transaction isolation must be READ-COMMITTED or REPEATABLE-READ")
	}
	request := map[string]any{"op": "engine_open", "path": path}
	if service {
		request["op"] = "service_engine_open"
		request["new"] = newLayout
	}
	if isolation != "" {
		request["transaction_isolation"] = isolation
	}
	var result struct {
		Handle uint64 `json:"handle"`
	}
	err = call(request, &result)
	if err != nil {
		return nil, err
	}
	return &Engine{handle: result.Handle}, nil
}
func (e *Engine) Close() error {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return nil
	}
	err := call(map[string]any{"op": "engine_close", "handle": e.handle}, nil)
	e.handle = 0
	return err
}
func (e *Engine) NewSession() (*Session, error) {
	return e.newSession("session_open", 0, false, false)
}

// NewAuthenticatedSession is only for trusted code after authentication.
// A client without a handshake database starts with no database selected.
func (e *Engine) NewAuthenticatedSession(tenant uint64, identity *UserSessionIdentity, interactive bool) (*Session, error) {
	if identity != nil {
		return e.newUserSession(*identity, true, interactive)
	}
	if tenant == 0 {
		return e.newSession("session_open", 0, true, interactive)
	}
	return e.newSession("tenant_session_open", tenant, true, interactive)
}

// InitializeBootstrap and BootstrapVerifier are only for trusted authentication code.
// The configured verifier is used only when the durable identity is first created.
func (e *Engine) InitializeBootstrap(user string, verifier [20]byte) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return errors.New("engine is closed")
	}
	return call(map[string]any{"op": "bootstrap_initialize", "engine": e.handle, "user": user, "verifier": verifier}, nil)
}

func (e *Engine) BootstrapVerifier() ([20]byte, error) {
	var verifier [20]byte
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return verifier, errors.New("engine is closed")
	}
	var value struct {
		Verifier []uint8 `json:"verifier"`
	}
	if err := call(map[string]any{"op": "bootstrap_lookup", "engine": e.handle}, &value); err != nil {
		return verifier, err
	}
	if len(value.Verifier) != len(verifier) {
		return verifier, errors.New("invalid bootstrap verifier from native kernel")
	}
	copy(verifier[:], value.Verifier)
	return verifier, nil
}

// AccountAdmin contains a sensitive verifier for trusted authentication code.
type AccountAdmin struct {
	Tenant   uint64
	Verifier [20]byte
}

func (e *Engine) LookupAccountAdmin(account, admin string) (*AccountAdmin, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return nil, errors.New("engine is closed")
	}
	var value *struct {
		Tenant   uint64  `json:"tenant"`
		Verifier []uint8 `json:"verifier"`
	}
	if err := call(map[string]any{"op": "account_admin_lookup", "engine": e.handle, "account": account, "admin": admin}, &value); err != nil {
		return nil, err
	}
	if value == nil {
		return nil, nil
	}
	if value.Tenant == 0 || len(value.Verifier) != 20 {
		return nil, errors.New("invalid account identity from native kernel")
	}
	identity := &AccountAdmin{Tenant: value.Tenant}
	copy(identity.Verifier[:], value.Verifier)
	return identity, nil
}

// UserSessionIdentity is a trusted, kernel-issued identity; SQL clients never
// supply it directly. Monotonic IDs prevent a replaced user or role from
// inheriting a previously authenticated session.
type UserSessionIdentity struct {
	Tenant uint64 `json:"tenant"`
	User   string `json:"user"`
	UserID uint64 `json:"user_id"`
	Role   string `json:"role"`
	RoleID uint64 `json:"role_id"`
}

type AccountUser struct {
	Session  UserSessionIdentity
	Verifier [20]byte
}

// AuthAttempt contains a sensitive verifier and is only for the trusted gateway.
type AuthAttempt struct {
	Tenant    uint64   `json:"tenant"`
	User      string   `json:"user"`
	UserID    uint64   `json:"user_id"`
	Bootstrap bool     `json:"bootstrap"`
	Verifier  [20]byte `json:"verifier"`
	Matched   bool     `json:"matched"`
}

func (e *Engine) RecordAuthAttempt(attempt AuthAttempt) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return errors.New("engine is closed")
	}
	return call(map[string]any{"op": "auth_attempt", "engine": e.handle, "attempt": attempt}, nil)
}

func (e *Engine) LookupAccountUser(account, user, role string) (*AccountUser, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return nil, errors.New("engine is closed")
	}
	var value *struct {
		Session  UserSessionIdentity `json:"session"`
		Verifier []uint8             `json:"verifier"`
	}
	var requestedRole any
	if role != "" {
		requestedRole = role
	}
	if err := call(map[string]any{"op": "account_user_lookup", "engine": e.handle, "account": account, "user": user, "role": requestedRole}, &value); err != nil {
		return nil, err
	}
	if value == nil {
		return nil, nil
	}
	// The kernel reserves membership ID zero for a tenant's initial administrator.
	// A named role uses a restricted user session even for that administrator.
	adminRole := value.Session.Tenant != 0 && role != "" && value.Session.User == user && value.Session.Role == role
	if (value.Session.Tenant == 0) != strings.EqualFold(account, "sys") ||
		(value.Session.UserID == 0 && !adminRole) || value.Session.RoleID == 0 ||
		value.Session.User == "" || value.Session.Role == "" || len(value.Verifier) != 20 {
		return nil, errors.New("invalid user identity from native kernel")
	}
	identity := &AccountUser{Session: value.Session}
	copy(identity.Verifier[:], value.Verifier)
	return identity, nil
}

type sessionOpenReply struct {
	Handle      uint64 `json:"handle"`
	WaitTimeout uint64 `json:"wait_timeout"`
}

func (e *Engine) newUserSession(identity UserSessionIdentity, noDatabase, interactive bool) (*Session, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return nil, errors.New("engine is closed")
	}
	var result sessionOpenReply
	if err := call(map[string]any{"op": "user_session_open", "engine": e.handle, "identity": identity, "no_database": noDatabase, "interactive": interactive}, &result); err != nil {
		return nil, err
	}
	return &Session{handle: result.Handle, initialWaitTimeout: result.WaitTimeout}, nil
}

// NewTenantSession is for trusted application code after authentication. A
// tenant ID supplied by a SQL client is not an authenticated identity.
func (e *Engine) NewTenantSession(tenant uint64) (*Session, error) {
	if tenant == 0 {
		return nil, errors.New("system namespace requires the system session path")
	}
	return e.newSession("tenant_session_open", tenant, false, false)
}

func (e *Engine) newSession(op string, tenant uint64, noDatabase, interactive bool) (*Session, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.handle == 0 {
		return nil, errors.New("engine is closed")
	}
	var result sessionOpenReply
	request := map[string]any{"op": op, "engine": e.handle, "no_database": noDatabase, "interactive": interactive}
	if tenant != 0 {
		request["tenant"] = tenant
	}
	err := call(request, &result)
	if err != nil {
		return nil, err
	}
	return &Session{handle: result.Handle, initialWaitTimeout: result.WaitTimeout}, nil
}
func (s *Session) InitialWaitTimeout() uint64 { return s.initialWaitTimeout }

func (s *Session) Cancel() error {
	s.stateMu.Lock()
	defer s.stateMu.Unlock()
	if s.closed {
		return nil
	}
	return call(map[string]any{"op": "cancel", "handle": s.handle}, nil)
}
func (s *Session) Close() error {
	s.stateMu.Lock()
	if s.closed {
		s.stateMu.Unlock()
		return nil
	}
	s.closed = true
	err := call(map[string]any{"op": "cancel", "handle": s.handle}, nil)
	s.stateMu.Unlock()
	s.callMu.Lock()
	defer s.callMu.Unlock()
	closeErr := call(map[string]any{"op": "session_close", "handle": s.handle}, nil)
	return errors.Join(err, closeErr)
}
func (s *Session) Execute(ctx context.Context, sql string, args ...any) (Reply, error) {
	return s.execute(ctx, sql, args, false, false)
}
func (s *Session) ExecuteTyped(ctx context.Context, sql string, args ...any) (Reply, error) {
	return s.executeTyped(ctx, sql, false, args...)
}
func (s *Session) ExecutePreparedTyped(ctx context.Context, sql string, args ...any) (Reply, error) {
	return s.executeTyped(ctx, sql, true, args...)
}
func (s *Session) executeTyped(ctx context.Context, sql string, preparedExecution bool, args ...any) (Reply, error) {
	var result Reply
	if !utf8.ValidString(sql) {
		return result, errors.New("SQL must be UTF-8")
	}
	if err := ctx.Err(); err != nil {
		return result, err
	}
	params := make([]Cell, len(args))
	for i, v := range args {
		c, e := parameter(v)
		if e != nil {
			return result, e
		}
		params[i] = c
	}
	s.callMu.Lock()
	defer s.callMu.Unlock()
	s.stateMu.Lock()
	if s.closed {
		s.stateMu.Unlock()
		return result, errors.New("session is closed")
	}
	resetErr := call(map[string]any{"op": "reset_cancel", "handle": s.handle}, nil)
	s.stateMu.Unlock()
	if resetErr != nil {
		return result, resetErr
	}
	stop := make(chan struct{})
	done := make(chan struct{})
	go func() {
		defer close(done)
		select {
		case <-ctx.Done():
			_ = s.Cancel()
		case <-stop:
		}
	}()
	result, err := typedCall(ctx, s.handle, map[string]any{"op": "execute", "sql": sql, "params": params, "prepare": false, "prepared_execution": preparedExecution, "result_format": "typed_batch"})
	close(stop)
	<-done
	if ctxErr := ctx.Err(); ctxErr != nil {
		return Reply{}, ctxErr
	}
	return result, err
}
func (s *Session) ExecutePrepared(ctx context.Context, sql string, args ...any) (Reply, error) {
	return s.execute(ctx, sql, args, false, true)
}
func (s *Session) ReleasePrepared(id uint64) error {
	s.callMu.Lock()
	defer s.callMu.Unlock()
	s.stateMu.Lock()
	defer s.stateMu.Unlock()
	if s.closed {
		return errors.New("session is closed")
	}
	return call(map[string]any{"op": "release_prepared", "handle": s.handle, "prepared_id": id}, nil)
}
func (s *Session) Prepare(ctx context.Context, sql string) (Reply, error) {
	return s.execute(ctx, sql, nil, true, false)
}
func (s *Session) PrepareWithID(ctx context.Context, sql string) (Reply, uint64, error) {
	s.stateMu.Lock()
	if s.closed {
		s.stateMu.Unlock()
		return Reply{}, 0, errors.New("session is closed")
	}
	if s.nextPreparedID == 0 {
		s.nextPreparedID = 1
	}
	id := s.nextPreparedID
	s.nextPreparedID++
	s.stateMu.Unlock()
	reply, err := s.executeResult(ctx, sql, nil, true, false, id, nil)
	return reply, id, err
}
func (s *Session) UseDatabase(name string) (Reply, error) {
	var reply Reply
	s.callMu.Lock()
	defer s.callMu.Unlock()
	s.stateMu.Lock()
	defer s.stateMu.Unlock()
	if s.closed {
		return reply, errors.New("session is closed")
	}
	if err := call(map[string]any{"op": "reset_cancel", "handle": s.handle}, nil); err != nil {
		return reply, err
	}
	err := call(map[string]any{"op": "use_database", "handle": s.handle, "name": name}, &reply)
	if err == nil {
		err = s.drain(context.Background(), &reply)
	}
	return reply, err
}
func (s *Session) HasCurrentDatabase() (bool, error) {
	var selected *bool
	s.callMu.Lock()
	defer s.callMu.Unlock()
	s.stateMu.Lock()
	defer s.stateMu.Unlock()
	if s.closed {
		return false, errors.New("session is closed")
	}
	if err := call(map[string]any{"op": "has_current_database", "handle": s.handle}, &selected); err != nil {
		return false, err
	}
	if selected == nil {
		return false, errors.New("invalid database selection from native kernel")
	}
	return *selected, nil
}

func (s *Session) execute(ctx context.Context, sql string, args []any, prepare, preparedExecution bool) (Reply, error) {
	return s.executeResult(ctx, sql, args, prepare, preparedExecution, 0, nil)
}

// StreamHits returns per-session typed and fallback counts, including SQL errors.
func (s *Session) StreamHits() (uint64, uint64) { return s.typedHits.Load(), s.jsonHits.Load() }

// ExecuteStream runs once. Callbacks must not reenter the session or retain frame slices.
func (s *Session) ExecuteStream(ctx context.Context, sql string, prepared bool, args []any, onSchema func([]Column) error, onBatch func(*TypedBatch) error) (Reply, bool, error) {
	return s.ExecuteStreamWithJSON(ctx, sql, prepared, args, onSchema, onBatch, nil)
}

// ExecuteStreamWithJSON delivers multi-frame JSON one frame at a time when
// onJSON is set. A single JSON reply is returned directly as in ExecuteStream.
func (s *Session) ExecuteStreamWithJSON(ctx context.Context, sql string, prepared bool, args []any, onSchema func([]Column) error, onBatch func(*TypedBatch) error, onJSON func(Reply) error) (Reply, bool, error) {
	return s.executeStreamWithJSON(ctx, sql, prepared, 0, args, onSchema, onBatch, onJSON)
}
func (s *Session) ExecuteStreamWithJSONPreparedID(ctx context.Context, sql string, id uint64, args []any, onSchema func([]Column) error, onBatch func(*TypedBatch) error, onJSON func(Reply) error) (Reply, bool, error) {
	return s.executeStreamWithJSON(ctx, sql, true, id, args, onSchema, onBatch, onJSON)
}
func (s *Session) executeStreamWithJSON(ctx context.Context, sql string, prepared bool, preparedID uint64, args []any, onSchema func([]Column) error, onBatch func(*TypedBatch) error, onJSON func(Reply) error) (Reply, bool, error) {
	if onSchema == nil || onBatch == nil {
		return Reply{}, false, errors.New("missing typed callback")
	}
	stream := &streamCallbacks{schema: onSchema, batch: onBatch, json: onJSON}
	reply, err := s.executeResult(ctx, sql, args, false, prepared, preparedID, stream)
	return reply, stream.used, err
}

func (s *Session) executeResult(ctx context.Context, sql string, args []any, prepare, preparedExecution bool, preparedID uint64, stream *streamCallbacks) (result Reply, err error) {
	if !utf8.ValidString(sql) {
		return result, errors.New("SQL must be UTF-8")
	}
	if err := ctx.Err(); err != nil {
		return result, err
	}
	params := make([]Cell, len(args))
	for i, value := range args {
		cell, err := parameter(value)
		if err != nil {
			return result, err
		}
		params[i] = cell
	}
	s.callMu.Lock()
	defer s.callMu.Unlock()
	s.stateMu.Lock()
	if s.closed {
		s.stateMu.Unlock()
		return result, errors.New("session is closed")
	}
	err = call(map[string]any{"op": "reset_cancel", "handle": s.handle}, nil)
	s.stateMu.Unlock()
	if err != nil {
		return result, err
	}
	stop := make(chan struct{})
	done := make(chan struct{})
	go func() {
		defer close(done)
		select {
		case <-ctx.Done():
			_ = s.Cancel()
		case <-stop:
		}
	}()
	defer func() {
		close(stop)
		<-done
		if err != nil {
			_ = call(map[string]any{"op": "reset_cancel", "handle": s.handle}, nil)
		}
	}()
	req := map[string]any{"op": "execute", "handle": s.handle, "sql": sql, "params": params, "prepare": prepare, "prepared_execution": preparedExecution}
	if preparedID != 0 {
		req["prepared_id"] = preparedID
	}
	if stream != nil {
		return s.adaptive(ctx, req, stream)
	}
	data, err := nativeBytes(req)
	if err != nil {
		return result, err
	}
	result, err = decodeResultFrame(data)
	if err == nil {
		err = s.drain(ctx, &result)
	}

	// Successful durable writes stay successful even if their context was cancelled after commit.
	return result, err
}

func (s *Session) drain(ctx context.Context, reply *Reply) error {
	var materialized materializedBudget
	if err := materialized.admitReply(reply); err != nil {
		return err
	}
	return s.fetchJSON(ctx, reply, func(next Reply) error {
		return materialized.appendReply(reply, next)
	})
}

func (s *Session) fetchJSON(ctx context.Context, reply *Reply, consume func(Reply) error) error {
	if reply.Cursor == 0 {
		return nil
	}
	fetch := fetchRequest(s.handle)
	for reply.Cursor != 0 {
		if err := ctx.Err(); err != nil {
			return err
		}
		data, err := nativeRequest(fetch)
		if err != nil {
			return err
		}
		next, err := decodeResultFrame(data)
		if err != nil {
			return err
		}
		if err := consume(next); err != nil {
			return err
		}
		reply.Cursor = next.Cursor
	}
	return nil
}

func decodeResultFrame(data []byte) (Reply, error) {
	var envelope struct {
		Value *Reply
		Error *Error
	}
	if err := json.Unmarshal(data, &envelope); err != nil {
		return Reply{}, err
	}
	if envelope.Error != nil {
		return Reply{}, envelope.Error
	}
	if envelope.Value == nil {
		return Reply{}, errors.New("missing native result")
	}
	return *envelope.Value, nil
}

// Binary is an explicit byte-string parameter. Ordinary []byte parameters
// retain their existing UTF-8 text contract. A nil Binary represents SQL NULL.
type Binary []byte

func parameter(value any) (Cell, error) {
	var kind string
	switch v := value.(type) {
	case nil:
		return Cell{Type: "null"}, nil
	case int:
		value = int64(v)
		kind = "int"
	case int8:
		value = int64(v)
		kind = "int"
	case int16:
		value = int64(v)
		kind = "int"
	case int32:
		value = int64(v)
		kind = "int"
	case int64:
		kind = "int"
	case uint64:
		if v > math.MaxInt64 {
			kind = "uint"
			break
		}
		value = int64(v)
		kind = "int"
	case uint32:
		value = int64(v)
		kind = "int"
	case uint8:
		value = int64(v)
		kind = "int"
	case uint16:
		value = int64(v)
		kind = "int"
	case bool:
		value = int64(0)
		if v {
			value = int64(1)
		}
		kind = "int"
	case float64:
		if math.IsInf(v, 0) || math.IsNaN(v) {
			return Cell{}, errors.New("non-finite parameter")
		}
		kind = "float"
	case float32:
		if math.IsInf(float64(v), 0) || math.IsNaN(float64(v)) {
			return Cell{}, errors.New("non-finite parameter")
		}
		value = float64(v)
		kind = "float"
	case string:
		if !utf8.ValidString(v) {
			return Cell{}, errors.New("text parameter must be UTF-8")
		}
		kind = "text"
	case []byte:
		if v == nil {
			return Cell{Type: "null"}, nil
		}
		return parameter(string(v))
	case Binary:
		if v == nil {
			return Cell{Type: "null"}, nil
		}
		// []byte marshals as base64, whereas the native Cell uses a byte array.
		bytes := make([]uint16, len(v))
		for i, b := range v {
			bytes[i] = uint16(b)
		}
		value = bytes
		kind = "binary"
	default:
		return Cell{}, fmt.Errorf("unsupported parameter type %T", value)
	}
	data, err := json.Marshal(value)
	return Cell{Type: kind, Value: data}, err
}

func (s *Session) adaptive(ctx context.Context, req map[string]any, stream *streamCallbacks) (out Reply, err error) {
	req["result_format"] = "typed_batch_or_json"
	data, err := nativeBytes(req)
	if err != nil {
		return out, err
	}
	if len(data) >= 8 && string(data[:8]) == "MORSBCH1" {
		stream.used = true
		s.typedHits.Add(1)
		return consumeTyped(ctx, s.handle, req, data, stream)
	}
	s.jsonHits.Add(1)
	out, err = decodeResultFrame(data)
	if err != nil {
		return out, err
	}
	if out.Cursor != 0 && stream.json != nil {
		if err = ctx.Err(); err != nil {
			return out, err
		}
		if err = stream.json(out); err != nil {
			return out, err
		}
		out.Rows = nil
		err = s.fetchJSON(ctx, &out, stream.json)
	} else {
		err = s.drain(ctx, &out)
	}
	return out, err
}
