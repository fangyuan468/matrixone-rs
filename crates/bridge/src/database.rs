use crate::typed_batch;
use mors_kernel::engine::{
    AuthAttempt, Cell, Engine, Error, MAX_NATIVE_REQUEST, MAX_RESPONSE, Reply, ResultMemory,
    Session, TemporaryFile, TransactionIsolation, UserSessionIdentity, with_native_result_memory,
};
use mors_kernel::lock_order::{LockLevel, OrderedMutex, OrderedRwLock};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
};

static DIRECT_COLUMN_STREAM_HITS: AtomicU64 = AtomicU64::new(0);
static ROW_FALLBACK_HITS: AtomicU64 = AtomicU64::new(0);
static MIDSTREAM_FALLBACK_HITS: AtomicU64 = AtomicU64::new(0);
struct Connection {
    state: OrderedMutex<Session>,
    // One unsent result per connection. Lock session, then this.
    pending: OrderedMutex<Option<Pending>>,
    engine: Arc<Engine>,
    cancel: Arc<AtomicBool>,
    closed: AtomicBool,
}
// One slot per session, already sized for Reply. Avoid boxing on every continuation.
#[allow(clippy::large_enum_variant)]
enum PendingPayload {
    JsonRows {
        rows: ResultRows,
        frame_rows: VecDeque<usize>,
    },
    TypedRows {
        columns: Vec<mors_kernel::engine::Column>,
        rows: ResultRows,
    },
    TypedStatus,
    TypedEnd,
    PreEncodedBatches {
        batches: VecDeque<Vec<u8>>,
        bytes: ResultMemory,
        spill: Option<TemporaryFile>,
        spilled_batches: usize,
    },
}

fn install_pending(connection: &Connection, pending: Pending) -> Result<()> {
    let mut slot = connection
        .pending
        .lock()
        .map_err(|_| internal("session poisoned"))?;
    if connection.closed.load(Ordering::Acquire) {
        return Err(invalid());
    }
    if connection.cancel.load(Ordering::Acquire) {
        return Err(Error::new(1317, "70100", "query interrupted"));
    }
    *slot = Some(pending);
    Ok(())
}

fn cancel_connection(connection: &Connection) -> Result<()> {
    let mut pending = connection
        .pending
        .lock()
        .map_err(|_| internal("session poisoned"))?;
    if pending.take().is_none() {
        connection.engine.cancel(&connection.cancel);
    }
    Ok(())
}
struct Pending {
    payload: PendingPayload,
    sequence: u64,
    status: TypedStatus,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct TypedStatus {
    pub(crate) affected: u64,
    pub(crate) insert_id: u64,
    pub(crate) in_transaction: bool,
    pub(crate) autocommit: bool,
    pub(crate) wait_timeout: u64,
}
impl TypedStatus {
    fn from_reply(reply: &Reply) -> Self {
        Self {
            affected: reply.affected,
            insert_id: reply.insert_id,
            in_transaction: reply.in_transaction,
            autocommit: reply.autocommit,
            wait_timeout: reply.wait_timeout,
        }
    }
}
const MAX_ENGINES: usize = 32;
const MAX_SESSIONS: usize = 1024;
const MAX_LOCAL_STREAMS: usize = 256;
const MAX_BUFFERS: usize = 1024;
const MAX_UNRELEASED_BUFFER_BYTES: usize = 128 * 1024 * 1024;

#[derive(Default)]
struct BufferRegistry {
    map: BTreeMap<u64, Box<[u8]>>,
    total_bytes: usize,
}

impl BufferRegistry {
    fn insert(&mut self, token: u64, bytes: Box<[u8]>) {
        self.total_bytes += bytes.len();
        if let Some(old) = self.map.insert(token, bytes) {
            self.total_bytes -= old.len();
        }
    }

    fn remove(&mut self, token: u64) -> Option<Box<[u8]>> {
        let removed = self.map.remove(&token)?;
        self.total_bytes -= removed.len();
        Some(removed)
    }
}

static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);
// Lock ordering when taking more than one map: ENGINES -> SESSIONS.
static ENGINES: LazyLock<OrderedMutex<BTreeMap<u64, Arc<Engine>>>> =
    LazyLock::new(|| OrderedMutex::new(LockLevel::BridgeEngines, BTreeMap::new()));
static SESSIONS: LazyLock<OrderedRwLock<BTreeMap<u64, Arc<Connection>>>> =
    LazyLock::new(|| OrderedRwLock::new(LockLevel::BridgeSessions, BTreeMap::new()));
static BUFFERS: LazyLock<OrderedMutex<BufferRegistry>> =
    LazyLock::new(|| OrderedMutex::new(LockLevel::BridgeBuffers, BufferRegistry::default()));
static LOADS: LazyLock<OrderedMutex<BTreeMap<u64, LocalStream>>> =
    LazyLock::new(|| OrderedMutex::new(LockLevel::BridgeLoads, BTreeMap::new()));

struct LocalStream {
    sender: SyncSender<Option<Vec<u8>>>,
    receiver: Option<Receiver<Option<Vec<u8>>>>,
}

struct LoadReader {
    receiver: Receiver<Option<Vec<u8>>>,
    current: io::Cursor<Vec<u8>>,
    finished: bool,
    cancel: Arc<AtomicBool>,
}
impl Read for LoadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.current.read(buf)?;
            if count != 0 {
                return Ok(count);
            }
            if self.finished {
                return Ok(0);
            }
            if self.cancel.load(Ordering::Acquire) {
                return Err(io::Error::other("local stream cancelled"));
            }
            match self
                .receiver
                .recv_timeout(std::time::Duration::from_millis(100))
            {
                Ok(Some(bytes)) => self.current = io::Cursor::new(bytes),
                Ok(None) => self.finished = true,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "client stream interrupted",
                    ));
                }
            }
        }
    }
}
type Result<T> = std::result::Result<T, Error>;
fn internal(message: &str) -> Error {
    Error::new(1105, "HY000", message)
}
fn invalid() -> Error {
    Error::new(1105, "HY000", "invalid or closed native handle")
}
fn next_handle_id() -> Result<u64> {
    NEXT_HANDLE_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| internal("native handle space exhausted"))
}
fn engines()
-> Result<mors_kernel::lock_order::OrderedMutexGuard<'static, BTreeMap<u64, Arc<Engine>>>> {
    ENGINES
        .lock()
        .map_err(|_| internal("native engine registry is poisoned"))
}
fn sessions_read()
-> Result<mors_kernel::lock_order::OrderedRwLockReadGuard<'static, BTreeMap<u64, Arc<Connection>>>>
{
    SESSIONS
        .read()
        .map_err(|_| internal("native session registry is poisoned"))
}
fn sessions_write()
-> Result<mors_kernel::lock_order::OrderedRwLockWriteGuard<'static, BTreeMap<u64, Arc<Connection>>>>
{
    SESSIONS
        .write()
        .map_err(|_| internal("native session registry is poisoned"))
}
fn buffers() -> Result<mors_kernel::lock_order::OrderedMutexGuard<'static, BufferRegistry>> {
    BUFFERS
        .lock()
        .map_err(|_| internal("native buffer registry is poisoned"))
}
fn loads() -> Result<mors_kernel::lock_order::OrderedMutexGuard<'static, BTreeMap<u64, LocalStream>>>
{
    LOADS
        .lock()
        .map_err(|_| internal("native stream registry is poisoned"))
}
fn service_isolation() -> TransactionIsolation {
    TransactionIsolation::ReadCommitted
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    EngineOpen {
        path: String,
        #[serde(default)]
        transaction_isolation: Option<TransactionIsolation>,
    },
    Verify {
        path: String,
    },
    ServiceEngineOpen {
        path: String,
        #[serde(default = "service_isolation")]
        transaction_isolation: TransactionIsolation,
        new: bool,
    },
    EngineClose {
        handle: u64,
    },
    SessionOpen {
        engine: u64,
        #[serde(default)]
        no_database: bool,
        #[serde(default)]
        interactive: bool,
    },
    TenantSessionOpen {
        engine: u64,
        tenant: u64,
        #[serde(default)]
        no_database: bool,
        #[serde(default)]
        interactive: bool,
    },
    AccountAdminLookup {
        engine: u64,
        account: String,
        admin: String,
    },
    AccountUserLookup {
        engine: u64,
        account: String,
        user: String,
        role: Option<String>,
    },
    BootstrapInitialize {
        engine: u64,
        user: String,
        verifier: [u8; 20],
    },
    BootstrapLookup {
        engine: u64,
    },
    AuthAttempt {
        engine: u64,
        attempt: AuthAttempt,
    },
    UserSessionOpen {
        engine: u64,
        identity: UserSessionIdentity,
        #[serde(default)]
        no_database: bool,
        #[serde(default)]
        interactive: bool,
    },
    SessionClose {
        handle: u64,
    },
    Cancel {
        handle: u64,
    },
    ResetCancel {
        handle: u64,
    },
    Execute {
        handle: u64,
        sql: String,
        #[serde(default)]
        params: Vec<Cell>,
        #[serde(default)]
        prepare: bool,
        #[serde(default)]
        prepared_execution: bool,
        #[serde(default)]
        prepared_id: Option<u64>,
        #[serde(default)]
        result_format: Option<String>,
    },
    ReleasePrepared {
        handle: u64,
        prepared_id: u64,
    },
    LocalInspect {
        handle: u64,
        sql: String,
    },
    LocalStart,
    LocalChunk {
        stream: u64,
        data: Vec<u8>,
    },
    LocalFinish {
        stream: u64,
    },
    LocalAbort {
        stream: u64,
    },
    LocalExecute {
        handle: u64,
        stream: u64,
        sql: String,
    },
    Fetch {
        handle: u64,
    },
    UseDatabase {
        handle: u64,
        name: String,
    },
    HasCurrentDatabase {
        handle: u64,
    },
}
fn connection(handle: u64) -> Result<Arc<Connection>> {
    sessions_read()?.get(&handle).cloned().ok_or_else(invalid)
}

enum SessionIdentity {
    System,
    Tenant(u64),
    User(UserSessionIdentity),
}

fn open_session(
    handle: u64,
    identity: SessionIdentity,
    no_database: bool,
    interactive: bool,
) -> Result<Value> {
    let engine = engines()?.get(&handle).cloned().ok_or_else(invalid)?;
    // Opening a tenant checks durable metadata. Do not hold the registry lock
    // across storage I/O: cancellation and close must remain independently usable.
    let mut session = match identity {
        SessionIdentity::Tenant(0) => {
            return Err(Error::new(1045, "28000", "invalid tenant namespace"));
        }
        SessionIdentity::Tenant(id) => engine.session_for_tenant(id)?,
        SessionIdentity::System => engine.session_for_tenant(0)?,
        SessionIdentity::User(identity) => engine.session_for_user(identity)?,
    };
    if no_database {
        session.clear_current_database();
    }
    let wait_timeout = session.initialize_client_timeout(interactive);
    let engines_guard = engines()?;
    // An engine may have closed while tenant metadata was being read.
    if !engines_guard.contains_key(&handle) {
        return Err(invalid());
    }
    let mut sessions = sessions_write()?;
    if sessions.len() >= MAX_SESSIONS {
        return Err(internal("too many native sessions"));
    }
    let connection = Arc::new(Connection {
        cancel: session.cancel.clone(),
        state: OrderedMutex::new(LockLevel::BridgeSessionState, session),
        pending: OrderedMutex::new(LockLevel::BridgePending, None),
        engine,
        closed: AtomicBool::new(false),
    });
    let id = next_handle_id()?;
    sessions.insert(id, connection);
    Ok(json!({"handle": id, "wait_timeout": wait_timeout}))
}

#[cfg(test)]
fn invoke(request: Request) -> Result<Value> {
    let bytes = invoke_envelope(request)?;
    let envelope: Value =
        serde_json::from_slice(&bytes).map_err(|_| internal("JSON serialization failure"))?;
    Ok(envelope["value"].clone())
}

fn invoke_envelope(request: Request) -> Result<Vec<u8>> {
    match request {
        Request::LocalExecute {
            handle,
            stream,
            sql,
        } => {
            let receiver = loads()?
                .get_mut(&stream)
                .and_then(|entry| entry.receiver.take())
                .ok_or_else(invalid)?;
            let connection = connection(handle)?;
            let result = catch_unwind(AssertUnwindSafe(|| {
                if connection.closed.load(Ordering::Acquire) {
                    return Err(invalid());
                }
                *connection
                    .pending
                    .lock()
                    .map_err(|_| internal("session poisoned"))? = None;
                let mut session = connection
                    .state
                    .lock()
                    .map_err(|_| internal("session poisoned"))?;
                let reader = LoadReader {
                    receiver,
                    current: io::Cursor::new(Vec::new()),
                    finished: false,
                    cancel: Arc::clone(&connection.cancel),
                };
                frame_reply(
                    &connection,
                    session.execute_local(&sql, Box::new(reader))?,
                    false,
                )
            }));
            match result {
                Ok(value) => value,
                Err(_) => {
                    connection.engine.stop();
                    Err(internal("native panic; engine stopped, restart required"))
                }
            }
        }
        Request::UseDatabase { handle, name } => invoke_envelope(Request::Execute {
            handle,
            sql: format!("USE `{}`", name.replace('`', "``")),
            params: vec![],
            prepare: false,
            prepared_execution: false,
            prepared_id: None,
            result_format: None,
        }),
        Request::Execute {
            handle,
            sql,
            params,
            prepare,
            prepared_execution,
            prepared_id,
            result_format,
        } => {
            let connection = connection(handle)?;
            let result = catch_unwind(AssertUnwindSafe(|| {
                let mut session = connection
                    .state
                    .lock()
                    .map_err(|_| internal("session poisoned"))?;
                if connection.closed.load(Ordering::Acquire) {
                    return Err(invalid());
                }
                *connection
                    .pending
                    .lock()
                    .map_err(|_| internal("session poisoned"))? = None;
                let adaptive = result_format.as_deref() == Some("typed_batch_or_json");
                let typed = match result_format.as_deref().unwrap_or("json") {
                    "json" | "typed_batch_or_json" => false,
                    "typed_batch" => true,
                    _ => return Err(internal("unknown result_format")),
                };
                if (typed || adaptive) && prepare {
                    return Err(Error::unsupported("typed_batch prepare is not supported"));
                }
                if typed {
                    session.validate_typed_select(&sql, &params)?;
                }
                let mut sink = if typed {
                    Some(typed_batch::TypedBatchSink::new_strict())
                } else if adaptive {
                    Some(typed_batch::TypedBatchSink::new_adaptive())
                } else {
                    None
                };
                let receiver = sink
                    .as_mut()
                    .map(|s| s as &mut dyn mors_kernel::engine::ColumnResultSink);
                let reply = with_native_result_memory(|| {
                    if prepared_execution {
                        if prepare {
                            return Err(invalid());
                        }
                        if let Some(id) = prepared_id {
                            session.execute_binary_prepared_with_sink(id, &sql, &params, receiver)
                        } else {
                            session.execute_prepared_with_sink(&sql, &params, receiver)
                        }
                    } else {
                        session.execute_with_sink(&sql, &params, prepare, receiver)
                    }
                })?;
                if prepare && let Some(id) = prepared_id {
                    session.register_binary_prepared_with_id(id, &sql)?;
                }
                if let Some(sink) = sink {
                    if sink.is_active() {
                        debug_assert!(reply.rows.is_empty());
                        let (schema, batches, bytes, spill, spilled_batches) = sink.finish()?;
                        install_pending(
                            &connection,
                            Pending {
                                payload: PendingPayload::PreEncodedBatches {
                                    batches,
                                    bytes,
                                    spill,
                                    spilled_batches,
                                },
                                sequence: 1,
                                status: TypedStatus::from_reply(&reply),
                            },
                        )?;
                        DIRECT_COLUMN_STREAM_HITS.fetch_add(1, Ordering::Relaxed);
                        return Ok(schema);
                    }
                    let counter = if sink.fell_back() {
                        &MIDSTREAM_FALLBACK_HITS
                    } else {
                        &ROW_FALLBACK_HITS
                    };
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                if typed && reply.columns.is_empty() {
                    return Err(Error::unsupported("typed_batch requires a SELECT result"));
                }
                if typed {
                    typed_batch::validate_reply(&reply)?;
                }
                let typed = typed || (adaptive && typed_batch::can_stream_reply(&reply));
                frame_reply(&connection, reply, typed)
            }));
            match result {
                Ok(value) => value,
                Err(_) => {
                    connection.engine.stop();
                    Err(internal("native panic; engine stopped, restart required"))
                }
            }
        }
        Request::Fetch { handle } => {
            let connection = connection(handle)?;
            if connection.closed.load(Ordering::Acquire) {
                return Err(invalid());
            }
            let stored = connection
                .pending
                .lock()
                .map_err(|_| internal("session poisoned"))?
                .take()
                .ok_or_else(|| internal("no result continuation"))?;
            let _session = connection
                .state
                .lock()
                .map_err(|_| internal("session poisoned"))?;
            fetch_frame(&connection, stored)
        }
        other => serde_json::to_vec(&json!({"value": invoke_value(other)?}))
            .map_err(|_| internal("JSON serialization failure")),
    }
}

fn invoke_value(request: Request) -> Result<Value> {
    match request {
        Request::HasCurrentDatabase { handle } => {
            let connection = connection(handle)?;
            let session = connection
                .state
                .lock()
                .map_err(|_| internal("session poisoned"))?;
            if connection.closed.load(Ordering::Acquire) {
                return Err(invalid());
            }
            Ok(json!(session.has_current_database()))
        }
        Request::LocalInspect { handle, sql } => {
            let connection = connection(handle)?;
            let mut session = connection
                .state
                .lock()
                .map_err(|_| internal("session poisoned"))?;
            if connection.closed.load(Ordering::Acquire) {
                return Err(invalid());
            }
            Ok(json!({"path": session.local_infile(&sql)?}))
        }
        Request::LocalStart => {
            let mut loads = loads()?;
            if loads.len() >= MAX_LOCAL_STREAMS {
                return Err(internal("too many local streams"));
            }
            let id = next_handle_id()?;
            let (sender, receiver) = mpsc::sync_channel(4);
            loads.insert(
                id,
                LocalStream {
                    sender,
                    receiver: Some(receiver),
                },
            );
            Ok(json!({"stream": id}))
        }
        Request::LocalChunk { stream, data } => {
            if data.is_empty() || data.len() > 65536 {
                return Err(internal("invalid local stream chunk"));
            }
            let sender = loads()?
                .get(&stream)
                .map(|entry| entry.sender.clone())
                .ok_or_else(invalid)?;
            sender
                .send(Some(data))
                .map_err(|_| internal("local stream consumer closed"))?;
            Ok(json!({}))
        }
        Request::LocalFinish { stream } => {
            let sender = loads()?
                .get(&stream)
                .map(|entry| entry.sender.clone())
                .ok_or_else(invalid)?;
            sender
                .send(None)
                .map_err(|_| internal("local stream consumer closed"))?;
            Ok(json!({}))
        }
        Request::LocalAbort { stream } => {
            loads()?.remove(&stream);
            Ok(json!({}))
        }
        Request::LocalExecute { .. }
        | Request::UseDatabase { .. }
        | Request::Execute { .. }
        | Request::Fetch { .. } => unreachable!(),
        Request::ReleasePrepared {
            handle,
            prepared_id,
        } => {
            let connection = connection(handle)?;
            let mut session = connection
                .state
                .lock()
                .map_err(|_| internal("session poisoned"))?;
            session.release_binary_prepared(prepared_id)?;
            Ok(json!({}))
        }
        Request::ServiceEngineOpen {
            path,
            transaction_isolation,
            new,
        } => {
            if path.is_empty() || path.len() > 4096 {
                return Err(internal("invalid data directory"));
            }
            let engine = Engine::open_service(Path::new(&path), transaction_isolation, new)?;
            let mut engines = engines()?;
            if engines.len() >= MAX_ENGINES {
                return Err(internal("too many open engines"));
            }
            let id = next_handle_id()?;
            engines.insert(id, engine);
            Ok(json!({"handle": id}))
        }
        Request::EngineOpen {
            path,
            transaction_isolation,
        } => {
            if path.is_empty() || path.len() > 4096 {
                return Err(internal("invalid data directory"));
            }
            let engine = match transaction_isolation {
                Some(isolation) => Engine::open_with_isolation(Path::new(&path), isolation)?,
                None => Engine::open(Path::new(&path))?,
            };
            let mut engines = engines()?;
            if engines.len() >= MAX_ENGINES {
                return Err(internal("too many open engines"));
            }
            let id = next_handle_id()?;
            engines.insert(id, engine);
            Ok(json!({"handle": id}))
        }
        Request::Verify { path } => {
            if path.is_empty() || path.len() > 4096 {
                return Err(internal("invalid data directory"));
            }
            let report = Engine::verify_storage(Path::new(&path))?;
            serde_json::to_value(report).map_err(|_| internal("verify serialization failed"))
        }
        Request::EngineClose { handle } => {
            engines()?.remove(&handle).ok_or_else(invalid)?;
            Ok(json!({}))
        }
        Request::SessionOpen {
            engine,
            no_database,
            interactive,
        } => open_session(engine, SessionIdentity::System, no_database, interactive),
        Request::TenantSessionOpen {
            engine,
            tenant,
            no_database,
            interactive,
        } => open_session(
            engine,
            SessionIdentity::Tenant(tenant),
            no_database,
            interactive,
        ),
        Request::UserSessionOpen {
            engine,
            identity,
            no_database,
            interactive,
        } => open_session(
            engine,
            SessionIdentity::User(identity),
            no_database,
            interactive,
        ),
        Request::AccountAdminLookup {
            engine,
            account,
            admin,
        } => {
            let instance = engines()?.get(&engine).cloned().ok_or_else(invalid)?;
            let identity = instance.internal_account_admin(&account, &admin)?;
            if !engines()?.contains_key(&engine) {
                return Err(invalid());
            }
            Ok(match identity {
                Some(identity) => json!({"tenant": identity.tenant, "verifier": identity.verifier}),
                None => Value::Null,
            })
        }
        Request::AccountUserLookup {
            engine,
            account,
            user,
            role,
        } => {
            let instance = engines()?.get(&engine).cloned().ok_or_else(invalid)?;
            let identity = instance.internal_login_user(&account, &user, role.as_deref())?;
            if !engines()?.contains_key(&engine) {
                return Err(invalid());
            }
            Ok(match identity {
                Some(identity) => {
                    json!({"session": identity.session, "verifier": identity.verifier})
                }
                None => Value::Null,
            })
        }
        Request::BootstrapInitialize {
            engine,
            user,
            verifier,
        } => {
            let instance = engines()?.get(&engine).cloned().ok_or_else(invalid)?;
            instance.initialize_bootstrap(&user, verifier)?;
            if !engines()?.contains_key(&engine) {
                return Err(invalid());
            }
            Ok(json!({}))
        }
        Request::BootstrapLookup { engine } => {
            let instance = engines()?.get(&engine).cloned().ok_or_else(invalid)?;
            let verifier = instance.bootstrap_verifier()?;
            if !engines()?.contains_key(&engine) {
                return Err(invalid());
            }
            Ok(json!({"verifier": verifier}))
        }
        Request::AuthAttempt { engine, attempt } => {
            let instance = engines()?.get(&engine).cloned().ok_or_else(invalid)?;
            instance.record_auth_attempt(&attempt)?;
            if !engines()?.contains_key(&engine) {
                return Err(invalid());
            }
            Ok(json!({}))
        }
        Request::SessionClose { handle } => {
            let connection = sessions_write()?.remove(&handle).ok_or_else(invalid)?;
            connection.closed.store(true, Ordering::Release);
            connection.engine.cancel(&connection.cancel);
            *connection
                .pending
                .lock()
                .map_err(|_| internal("session poisoned"))? = None;
            // Arc keeps in-flight users alive. Dropping Session rolls back an open transaction.
            let guard = connection
                .state
                .lock()
                .map_err(|_| internal("session poisoned"))?;
            drop(guard);
            Ok(json!({}))
        }
        Request::Cancel { handle } => {
            let connection = connection(handle)?;
            cancel_connection(&connection)?;
            Ok(json!({}))
        }
        Request::ResetCancel { handle } => {
            let connection = connection(handle)?;
            connection.cancel.store(false, Ordering::Release);
            *connection
                .pending
                .lock()
                .map_err(|_| internal("session poisoned"))? = None;
            Ok(json!({}))
        }
    }
}

struct ResultRows {
    rows: std::vec::IntoIter<Vec<Cell>>,
    bytes: ResultMemory,
}

impl ResultRows {
    fn new(reply: &mut Reply) -> Result<Self> {
        let bytes = reply.take_result_memory()?;
        let rows = std::mem::take(&mut reply.rows).into_iter();
        Ok(Self { rows, bytes })
    }
}

fn frame_reply(connection: &Connection, mut reply: Reply, typed: bool) -> Result<Vec<u8>> {
    let status = TypedStatus::from_reply(&reply);
    let rows = ResultRows::new(&mut reply)?;
    if typed {
        let schema = typed_batch::encode_schema(&reply)?;
        if schema.len() > MAX_RESPONSE {
            return Err(Error::new(1037, "HY001", "typed schema exceeds 8 MiB"));
        }
        // Strict SELECT can use the materialized path for e.g. locking reads.
        // Check every row before publishing the schema, just like the sink.
        typed_batch::batch_prefix(&reply.columns, rows.rows.as_slice(), true)?;
        install_pending(
            connection,
            Pending {
                payload: PendingPayload::TypedRows {
                    columns: reply.columns,
                    rows,
                },
                sequence: 1,
                status,
            },
        )?;
        return Ok(schema);
    }
    let mut frame_rows = plan_json_frames(&mut reply, rows.rows.as_slice(), &connection.cancel)?;
    send_json_frame(connection, reply, rows, &mut frame_rows)
}

fn fetch_frame(connection: &Connection, stored: Pending) -> Result<Vec<u8>> {
    let Pending {
        payload,
        sequence,
        status,
    } = stored;
    let (frame, next) = match payload {
        PendingPayload::JsonRows {
            rows,
            mut frame_rows,
        } => {
            return send_json_frame(connection, Reply::default(), rows, &mut frame_rows);
        }
        PendingPayload::TypedRows { columns, mut rows } => {
            let count = typed_batch::batch_prefix(&columns, rows.rows.as_slice(), false)?;
            let prefix = &rows.rows.as_slice()[..count];
            let frame = typed_batch::encode_batch_rows(&columns, prefix, sequence)?;
            for _ in 0..count {
                let row = rows.rows.next().expect("prefix fits");
                let bytes = ResultMemory::row_payload_bytes(&row);
                drop(row);
                rows.bytes.release(bytes);
            }
            let next = if rows.rows.as_slice().is_empty() {
                PendingPayload::TypedStatus
            } else {
                PendingPayload::TypedRows { columns, rows }
            };
            (frame, next)
        }
        PendingPayload::PreEncodedBatches {
            mut batches,
            mut bytes,
            mut spill,
            mut spilled_batches,
        } => {
            let frame = if let Some(frame) = batches.pop_front() {
                bytes.release(frame.len());
                frame
            } else if let Some(file) = spill.as_mut() {
                let frame = typed_batch::read_spilled_frame(file)?
                    .ok_or_else(|| internal("missing pre-encoded typed batch"))?;
                spilled_batches -= 1;
                frame
            } else {
                return Err(internal("missing pre-encoded typed batch"));
            };
            let next = if batches.is_empty() && spilled_batches == 0 {
                PendingPayload::TypedStatus
            } else {
                PendingPayload::PreEncodedBatches {
                    batches,
                    bytes,
                    spill,
                    spilled_batches,
                }
            };
            (frame, next)
        }
        PendingPayload::TypedStatus => (
            typed_batch::encode_status(status, sequence),
            PendingPayload::TypedEnd,
        ),
        PendingPayload::TypedEnd => return Ok(typed_batch::encode_end(sequence)),
    };
    install_pending(
        connection,
        Pending {
            payload: next,
            sequence: sequence + 1,
            status,
        },
    )?;
    Ok(frame)
}

const JSON_PREFIX: &[u8] = b"{\"value\":";

#[derive(Default)]
struct JsonLength(usize);

impl io::Write for JsonLength {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn json_length(value: &impl serde::Serialize) -> Result<usize> {
    let mut len = JsonLength::default();
    serde_json::to_writer(&mut len, value).map_err(|_| internal("result serialization failed"))?;
    Ok(len.0)
}

fn plan_json_frames(
    reply: &mut Reply,
    rows: &[Vec<Cell>],
    cancel: &AtomicBool,
) -> Result<VecDeque<usize>> {
    let oversized = || Error::new(1037, "HY001", "serialized result exceeds 8 MiB");
    let envelope = JSON_PREFIX.len() + 1;
    reply.cursor = u64::from(!rows.is_empty());
    let mut used = json_length(reply)? + envelope;
    let mut frames = VecDeque::new();
    let mut count = 0;
    let continuation = json_length(&{
        let mut next = Reply::default();
        next.cursor = 1;
        next
    })? + envelope;
    for row in rows {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::new(1317, "70100", "query interrupted"));
        }
        let size = json_length(row)?;
        if used.saturating_add(size + usize::from(count != 0)) > MAX_RESPONSE {
            if count == 0 {
                return Err(oversized());
            }
            frames.push_back(count);
            used = continuation;
            count = 0;
        }
        used = used.saturating_add(size + usize::from(count != 0));
        if used > MAX_RESPONSE {
            return Err(oversized());
        }
        count += 1;
    }
    if used > MAX_RESPONSE {
        return Err(oversized());
    }
    frames.push_back(count);
    Ok(frames)
}

fn send_json_frame(
    connection: &Connection,
    mut reply: Reply,
    mut rows: ResultRows,
    frame_rows: &mut VecDeque<usize>,
) -> Result<Vec<u8>> {
    let count = frame_rows
        .pop_front()
        .ok_or_else(|| internal("missing JSON result frame"))?;
    reply.rows.extend(rows.rows.by_ref().take(count));
    reply.cursor = u64::from(!frame_rows.is_empty());
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(JSON_PREFIX);
    serde_json::to_writer(&mut out, &reply).map_err(|_| internal("result serialization failed"))?;
    out.push(b'}');
    let bytes = reply
        .rows
        .iter()
        .map(|row| ResultMemory::row_payload_bytes(row))
        .sum();
    drop(reply);
    rows.bytes.release(bytes);
    if !frame_rows.is_empty() {
        install_pending(
            connection,
            Pending {
                payload: PendingPayload::JsonRows {
                    rows,
                    frame_rows: std::mem::take(frame_rows),
                },
                sequence: 0,
                status: TypedStatus::default(),
            },
        )?;
    }
    Ok(out)
}

#[repr(C)]
pub struct MorsBuffer {
    struct_size: u32,
    status: i32,
    data: *const u8,
    len: u64,
    token: u64,
}
impl MorsBuffer {
    fn failure() -> Self {
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            status: -1,
            data: std::ptr::null(),
            len: 0,
            token: 0,
        }
    }
}
fn response(result: Result<Vec<u8>>) -> Result<MorsBuffer> {
    let mut bytes = match result {
        Ok(bytes) => bytes,
        Err(error) => serde_json::to_vec(&json!({"error": error}))
            .map_err(|_| internal("JSON serialization failure"))?,
    };
    if bytes.len() > MAX_RESPONSE {
        bytes = serde_json::to_vec(
            &json!({"error": Error::new(1037, "HY001", "serialized result exceeds 8 MiB")}),
        )
        .map_err(|_| internal("JSON serialization failure"))?;
    }
    let bytes = bytes.into_boxed_slice();
    let mut buffers = buffers()?;
    if buffers.map.len() >= MAX_BUFFERS
        || buffers.total_bytes.saturating_add(bytes.len()) > MAX_UNRELEASED_BUFFER_BYTES
    {
        return Err(internal("unreleased response budget exceeded"));
    }
    let token = next_handle_id()?;
    let result = MorsBuffer {
        struct_size: std::mem::size_of::<MorsBuffer>() as u32,
        status: 0,
        data: bytes.as_ptr(),
        len: bytes.len() as u64,
        token,
    };
    buffers.insert(token, bytes);
    Ok(result)
}

/// # Safety
/// Non-null input must identify `len` readable bytes for this synchronous call.
/// A successful returned buffer is immutable and valid until its token is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mors_call(input: *const u8, len: u64) -> MorsBuffer {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if len == 0 || len > MAX_NATIVE_REQUEST as u64 || input.is_null() {
            return response(Err(internal(
                "invalid request pointer or size (maximum 8 MiB)",
            )));
        }
        // SAFETY: caller guarantees readability; length was bounded before forming the slice.
        let input = unsafe { std::slice::from_raw_parts(input, len as usize) };
        let request = serde_json::from_slice::<Request>(input)
            .map_err(|_| internal("invalid native request"));
        response(request.and_then(invoke_envelope))
    }));
    result
        .ok()
        .and_then(std::result::Result::ok)
        .unwrap_or_else(MorsBuffer::failure)
}

/// Free exactly the Rust-owned buffer associated with this token. Never dereferences caller memory.
#[unsafe(no_mangle)]
pub extern "C" fn mors_buffer_free(token: u64) -> i32 {
    catch_unwind(|| match buffers() {
        Ok(mut b) => {
            if b.remove(token).is_some() {
                0
            } else {
                -1
            }
        }
        _ => -1,
    })
    .unwrap_or(-1)
}

#[cfg(test)]
mod column_tests;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_stream_requires_explicit_finish_and_cancellation_unblocks_reader() {
        let (sender, receiver) = mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut reader = LoadReader {
            receiver,
            current: io::Cursor::new(Vec::new()),
            finished: false,
            cancel: cancel.clone(),
        };
        sender.send(Some(b"abc".to_vec())).unwrap();
        sender.send(None).unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"abc");
        let (sender, receiver) = mpsc::sync_channel(4);
        let mut reader = LoadReader {
            receiver,
            current: io::Cursor::new(Vec::new()),
            finished: false,
            cancel: cancel.clone(),
        };
        drop(sender);
        assert_eq!(
            reader.read_to_end(&mut Vec::new()).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let (_sender, receiver) = mpsc::sync_channel(4);
        let mut reader = LoadReader {
            receiver,
            current: io::Cursor::new(Vec::new()),
            finished: false,
            cancel: cancel.clone(),
        };
        let worker = std::thread::spawn(move || reader.read(&mut [0; 1]));
        cancel.store(true, Ordering::Release);
        assert!(worker.join().unwrap().is_err());
    }

    // Only invoked by the Go integration test. The release ABI does not expose
    // namespace creation before the account directory can do it atomically.
    #[test]
    #[ignore = "fixture seeded by the Go tenant-session integration test"]
    fn seed_tenant_fixture() {
        let path = std::env::var_os("MORS_TEST_TENANT_FIXTURE").expect("fixture directory");
        let engine = Engine::open(Path::new(&path)).unwrap();
        engine.create_tenant_namespace(11).unwrap();
        engine.create_tenant_namespace(12).unwrap();
    }

    #[test]
    fn invalid_input_and_double_release() {
        // SAFETY: null input is explicitly rejected before any dereference.
        let buffer = unsafe { mors_call(std::ptr::null(), 0) };
        assert_eq!(buffer.status, 0);
        // SAFETY: response is live until its token is released below.
        let value: Value = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(buffer.data, buffer.len as usize)
        })
        .unwrap();
        assert!(value.get("error").is_some());
        assert_eq!(mors_buffer_free(buffer.token), 0);
        assert_eq!(mors_buffer_free(buffer.token), -1);
        assert!(
            invoke(Request::SessionOpen {
                engine: u64::MAX,
                no_database: false,
                interactive: false,
            })
            .is_err()
        );
    }

    #[test]
    fn tenant_sessions_and_bootstrap_lookup_racing_engine_close_are_safe() {
        use std::sync::Barrier;
        use std::time::{SystemTime, UNIX_EPOCH};

        // Keep the workers' native queries within the result budget test guard.
        let _guard = column_tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!(
            "mors-bridge-tenant-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let opened = invoke(Request::EngineOpen {
            path: path.to_str().unwrap().to_owned(),
            transaction_isolation: None,
        })
        .unwrap();
        let handle = opened["handle"].as_u64().unwrap();
        {
            let engine = engines().unwrap().get(&handle).unwrap().clone();
            engine.create_tenant_namespace(11).unwrap();
        }
        invoke(Request::BootstrapInitialize {
            engine: handle,
            user: "root".to_owned(),
            verifier: [7; 20],
        })
        .unwrap();
        assert!(
            invoke(Request::TenantSessionOpen {
                engine: handle,
                tenant: 0,
                no_database: false,
                interactive: false,
            })
            .is_err()
        );
        assert!(
            invoke(Request::TenantSessionOpen {
                engine: handle,
                tenant: 13,
                no_database: false,
                interactive: false,
            })
            .is_err()
        );
        let barrier = Arc::new(Barrier::new(33));
        let mut threads = Vec::new();
        for _ in 0..16 {
            let barrier = barrier.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                match invoke(Request::TenantSessionOpen {
                    engine: handle,
                    tenant: 11,
                    no_database: false,
                    interactive: false,
                }) {
                    Ok(opened) => {
                        let session = opened["handle"].as_u64().unwrap();
                        invoke(Request::Execute {
                            handle: session,
                            sql: "SELECT 1".to_owned(),
                            params: vec![],
                            prepare: false,
                            prepared_execution: false,
                            prepared_id: None,
                            result_format: None,
                        })
                        .unwrap();
                        invoke(Request::SessionClose { handle: session }).unwrap();
                    }
                    Err(error) => {
                        assert_eq!(error.code, 1105);
                        assert_eq!(error.message, "invalid or closed native handle");
                    }
                }
            }));
        }
        for _ in 0..16 {
            let barrier = barrier.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                match invoke(Request::BootstrapLookup { engine: handle }) {
                    Ok(value) => assert_eq!(value["verifier"], json!(vec![7; 20])),
                    Err(error) => {
                        assert_eq!(error.code, 1105);
                        assert_eq!(error.message, "invalid or closed native handle");
                    }
                }
            }));
        }
        barrier.wait();
        invoke(Request::EngineClose { handle }).unwrap();
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(
            invoke(Request::TenantSessionOpen {
                engine: handle,
                tenant: 11,
                no_database: false,
                interactive: false,
            })
            .is_err()
        );
        assert!(invoke(Request::BootstrapLookup { engine: handle }).is_err());
        std::fs::remove_dir_all(path).unwrap();
    }

    fn native_value(request: Value) -> Value {
        let bytes = serde_json::to_vec(&request).unwrap();
        assert!(bytes.len() <= MAX_NATIVE_REQUEST);
        // SAFETY: `bytes` stays alive until mors_call returns, and the buffer
        // is copied out before its token is freed.
        let buffer = unsafe { mors_call(bytes.as_ptr(), bytes.len() as u64) };
        assert_eq!(buffer.status, 0);
        assert!(buffer.len as usize <= MAX_RESPONSE);
        let value: Value = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(buffer.data, buffer.len as usize)
        })
        .unwrap();
        assert_eq!(mors_buffer_free(buffer.token), 0);
        assert!(value.get("error").is_none(), "{value}");
        value["value"].clone()
    }

    #[test]
    fn execute_frames_an_ordered_result_above_eight_mib() {
        let _guard = column_tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!(
            "mors-frame-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let opened = native_value(json!({
            "op": "engine_open",
            "path": path.to_str().unwrap(),
        }));
        let engine = opened["handle"].as_u64().unwrap();
        let session = native_value(json!({"op": "session_open", "engine": engine}))["handle"]
            .as_u64()
            .unwrap();
        let exec = |sql: &str| {
            native_value(json!({
                "op": "execute",
                "handle": session,
                "sql": sql,
            }))
        };
        exec("CREATE TABLE t(id INT PRIMARY KEY, k INT, b VARCHAR)");
        // repeat() above 65535 bytes is NULL, so many 60000-byte values cross 8 MiB.
        exec(
            "INSERT INTO t SELECT result, result % 3, repeat('z', 60000) FROM generate_series(1, 200) g",
        );
        let mut page = exec("SELECT id, b FROM t ORDER BY k, id");
        assert_eq!(page["cursor"].as_u64(), Some(1));
        assert!(ResultMemory::used() > 0);
        let mut rows = page["rows"].as_array().cloned().unwrap();
        let mut frames = 1usize;
        while page["cursor"].as_u64() == Some(1) {
            page = native_value(json!({"op": "fetch", "handle": session}));
            frames += 1;
            rows.extend(page["rows"].as_array().cloned().unwrap_or_default());
        }
        assert!(frames > 1);
        assert_eq!(ResultMemory::used(), 0);
        assert_eq!(rows.len(), 200);
        let ids = rows
            .iter()
            .map(|row| row[0]["value"].as_i64().unwrap())
            .collect::<Vec<_>>();
        let mut expected: Vec<i64> = (1..=200).collect();
        expected.sort_by_key(|id| (id % 3, *id));
        assert_eq!(ids, expected);
        assert!(
            rows.iter()
                .all(|row| row[1]["value"].as_str().unwrap().len() == 60_000)
        );
        let missing = serde_json::to_vec(&json!({"op": "fetch", "handle": session})).unwrap();
        let buffer = unsafe { mors_call(missing.as_ptr(), missing.len() as u64) };
        let value: Value = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(buffer.data, buffer.len as usize)
        })
        .unwrap();
        assert_eq!(mors_buffer_free(buffer.token), 0);
        assert_eq!(value["error"]["message"], "no result continuation");
        exec("SELECT 1");
        invoke(Request::SessionClose { handle: session }).unwrap();
        invoke(Request::EngineClose { handle: engine }).unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn typed_batch_or_json() {
        let _guard = column_tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!(
            "mors-frame-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let opened = native_value(json!({
            "op": "engine_open",
            "path": path.to_str().unwrap(),
        }));
        let engine = opened["handle"].as_u64().unwrap();
        let session = native_value(json!({"op": "session_open", "engine": engine}))["handle"]
            .as_u64()
            .unwrap();

        let request = |sql: &str, prepare: bool, prepared: bool| {
            json!({
                "op":"execute", "handle":session, "sql":sql, "prepare":prepare,
                "prepared_execution":prepared, "result_format":"typed_batch_or_json"
            })
        };
        let run = |sql: &str, prepare: bool, prepared: bool| {
            invoke_envelope(serde_json::from_value(request(sql, prepare, prepared)).unwrap())
        };
        let fallback = |sql: &str| {
            let [d, r, m] = column_tests::hits();
            let bytes = run(sql, false, false).unwrap();
            assert_eq!(column_tests::hits(), [d, r + 1, m], "{sql}");
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(
                connection(session)
                    .unwrap()
                    .pending
                    .lock()
                    .unwrap()
                    .is_none()
            );
            value["value"].clone()
        };
        let e = run("SELECT 1", true, false).unwrap_err();
        assert_eq!((e.code, e.state), (1235, "0A000"));
        fallback("CREATE TABLE u(id INT,f FLOAT(6,2),x BLOB,v VECF32(2),ch CHAR(4))");
        fallback("SET wait_timeout=99");
        fallback("INSERT INTO u VALUES(1,1,'ab','[1,2]','a')");
        for expr in ["x", "ch"] {
            let [d, r, m] = column_tests::hits();
            let frame = run(&format!("SELECT {expr} FROM u"), false, false).unwrap();
            assert!(frame.starts_with(b"MORSBCH1"), "{expr}");
            assert_eq!(column_tests::hits(), [d + 1, r, m], "{expr}");
            loop {
                let next = invoke_envelope(Request::Fetch { handle: session }).unwrap();
                if next[10] == 5 {
                    break;
                }
            }
        }
        for expr in ["f", "L2_NORM(v)", "NORMALIZE_L2(v)", "SUBVECTOR(v,1,1)"] {
            let reply = fallback(&format!("SELECT {expr} FROM u"));
            assert_eq!(reply["rows"].as_array().unwrap().len(), 1);
        }
        fallback("UPDATE u SET id=2");
        fallback("DELETE FROM u");
        fallback(&format!("SELECT 1 AS `{}`", "x".repeat(1025)));
        let mut large_request = request("SELECT ? AS big", false, false);
        large_request["params"] = json!([{"type":"text","value":"z".repeat(4_500_000)}]);
        let large = native_value(large_request);
        assert_eq!(
            large["rows"][0][0]["value"].as_str().unwrap().len(),
            4500000
        );
        for prepared in [false, true] {
            let bytes = run(
                "SELECT repeat('a',60000) FROM generate_series(1,100) g",
                false,
                prepared,
            )
            .unwrap();
            assert_eq!(&bytes[..8], b"MORSBCH1");
            assert_eq!(bytes[10], 1);
            for kind in [2, 2, 3, 5] {
                let frame = invoke_envelope(Request::Fetch { handle: session }).unwrap();
                assert_eq!(frame[10], kind);
            }
        }
        // Exercise token ownership at the ABI boundary, including abandoned results.
        let call = |input: Value| {
            let bytes = serde_json::to_vec(&input).unwrap();
            // SAFETY: the input is live for the entire synchronous call.
            let buffer = unsafe { mors_call(bytes.as_ptr(), bytes.len() as u64) };
            assert_eq!(buffer.status, 0);
            let value = buffers().unwrap().map[&buffer.token].to_vec();
            assert_eq!(mors_buffer_free(buffer.token), 0);
            assert!(!buffers().unwrap().map.contains_key(&buffer.token));
            value
        };
        assert_eq!(call(request("SELECT 1", false, false))[10], 1);
        assert_eq!(call(json!({"op":"fetch","handle":session}))[10], 2);
        call(json!({"op":"reset_cancel","handle":session}));
        for input in [
            json!({"op":"fetch","handle":session}),
            request("SELECT * FROM missing_table", false, false),
            request("SELECT (", false, false),
        ] {
            let error: Value = serde_json::from_slice(&call(input)).unwrap();
            assert!(error["error"]["code"].is_number());
        }
        assert!(run("SELECT * FROM missing_table", false, false).is_err());
        assert!(
            connection(session)
                .unwrap()
                .pending
                .lock()
                .unwrap()
                .is_none()
        );
        invoke(Request::SessionClose { handle: session }).unwrap();
        invoke(Request::EngineClose { handle: engine }).unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
}
