# ADR 0206. C-09.1b-1 typed SELECT result bridge

## Decision

The native request has an explicit `result_format` field. Its default and `json`
value preserve the existing JSON envelope. `typed_batch` is accepted only for
SELECT and prepared SELECT execution. Control requests, writes, DDL, LOCAL
streams and session operations remain JSON. An unknown value is an error.

Bit 5 remains unadvertised in this stage. The existing synchronous
`mors_call`, `MorsBuffer`, token ownership and 8 MiB response limit remain in
use. The C layout is unchanged.

The bridge owns the format state with each pending `Reply`, so fetch uses the
same format as execute. The typed frame uses the C-09.1a schema, column bitmap,
offset and error rules. Unsupported cell kinds and resource overflow return the
existing error code and clear pending state. SQL PREPARE and prepared SELECT
are included because they share the Reply owner and encoder.

Typed decoding is copied into Go-owned bytes before the token is released. Go
converts the decoded result to the existing `Reply`. JSON remains the fallback
for old callers and for every request that does not explicitly negotiate typed
batch. No Arrow interface, shared memory, new crate, storage change or SQL
special case is introduced.

## Limits

This stage covers SELECT result frames and prepared SELECT. It does not migrate
control, DML, DDL or LOCAL responses and makes no performance claim. The
capability is advertised only after the bridge and Go integration tests pass.

The wire kind mapping is fixed to kind 9 for text and VARCHAR-compatible text, and kind 10 for JSON. SQL and execution errors continue to use the existing JSON error envelope in this stage. Go converts that envelope to the existing Error, preserving code, SQLSTATE and message. ERROR typed frames are deferred. Prepared SELECT, remaining Cell kinds, and performance measurement remain outside this handoff.
