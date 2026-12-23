# ADR 0206. C-09.1b-1 / C-09.2 typed SELECT result bridge

## Decision

The native request has an explicit `result_format` field. Its default and `json`
value preserve the existing JSON envelope. `typed_batch` is accepted for plain
SELECT and for prepared SELECT execution after an existing JSON `Prepare`.
`prepare: true` remains JSON-only. The Rust `Session` validates the typed SELECT
before calling either normal or prepared execution, so DML, DDL, SHOW, EXPLAIN,
SET, LOCAL, management requests and session operations are rejected without side
effects. An unknown value is an error.

Bit 5 remains unadvertised in this stage. The existing synchronous
`mors_call`, `MorsBuffer`, token ownership and 8 MiB response limit remain in
use. The C layout is unchanged.

The bridge owns the format state with each pending `Reply`, so fetch uses the
same format as execute. Frames are ordered as `SCHEMA sequence 0`, zero or more
`BATCH` frames, `STATUS`, then `END`, with one continuous sequence. STATUS maps
`affected`, `insert_id`, `in_transaction`, `autocommit` and `wait_timeout` back
to the existing Go `Reply`. Pending retains the original Reply status while
`detach_continuation()` advances the batch. Reset, close, cancel, decode errors
and unsupported kinds clear pending state. Unsupported cell kinds and resource
overflow return the existing error code before a typed result frame is exposed.

Typed decoding is copied into Go-owned bytes before the token is released. Go
converts the decoded result to the existing `Reply`. JSON remains the fallback
for old callers and for every request that does not explicitly negotiate typed
batch. No Arrow interface, shared memory, new crate, storage change or SQL
special case is introduced.

## Limits

This stage covers a narrow plain and prepared SELECT result path. Prepared
execution is exposed by `Session.ExecutePreparedTyped` and uses the same typed
frame and fetch lifecycle as plain SELECT. It supports integer, NULL,
text/VARCHAR-compatible text and JSON values. Non-NULL boolean, floating,
decimal, date/time, binary, vector and other Cell kinds are rejected safely. It
does not migrate control, DML, DDL or LOCAL responses and makes no performance
claim. The capability bit remains unadvertised.

The wire kind mapping is fixed to kind 1 for signed integers, kind 9 for text
and VARCHAR-compatible text, and kind 10 for JSON. Kind 0 is reserved for
boolean and only NULL boolean cells are accepted. SQL and execution errors
continue to use the existing JSON error envelope in this stage. Go converts
that envelope to the existing Error, preserving code, SQLSTATE and message.
ERROR typed frames are deferred. Remaining Cell kinds and performance
measurement remain outside this handoff. Prepare errors and prepared execution
errors continue to use the existing JSON error envelope. This change does not
alter the default JSON path or the MySQL gateway protocol.
