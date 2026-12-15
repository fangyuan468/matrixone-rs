# ADR 0192：单一列存引擎与存储格式 91

状态：已实施。开发库只保留单一列存引擎与存储格式 91，不再保留旧行存与双布局切换。

## 对外契约

MatrixOne 可见的 SQL、协议、事务语义和错误码不变。`Engine::open`、`Engine::open_with_isolation` 与 `Engine::open_service` 全部使用同一列存存储布局，仅保留服务启动所需的 `HyperClockCache`、默认隔离级别与展示隔离级别差异。会话临时表使用私有内存 RocksDB 的列布局。

已有开发目录若 `format.version` 不是 91（包括 1、83、89、90、92 等历史或未来版本），`Engine::open`、`Engine::open_service` 和 `Engine::verify_storage` 都返回 1235（`unsupported storage format; rebuild the development database for the current format`），并且不改写目录内的任何数据。空目录或无用户数据的未格式化目录按版本 91 初始化，不再创建 `rows_v1` 表或写入 `column_service` 双布局标记。

## 实施约束

1. **移除旧行存与派生列块**：整块删除 `crates/kernel/src/storage/column_blocks.rs`、`crates/kernel/src/rocks/columns.rs` 与 `crates/kernel/src/rocks/generation.rs`，以及全仓 `ROWS`（`rows_v1`）读写路径、`column_candidate`、`column_service` 与 `Engine::open_column_candidate`。
2. **单一格式版本 91**：`STORAGE_FORMAT_VERSION = 91` 为全库唯一存储格式版本。PITR 历史记录直接使用独立前缀 `HISTORY_MARKER`（`\0pitr_history_v1`）与 `\x01pitr_row\0`，不再依赖 `rows_v1` 表头或布局后缀。
3. **清理死代码**：同步删除仅服务于旧行存与派生列块的批量编码、旧索引准备/复制路径及过时双布局测试，保持零警告与工作树构建清洁。

## 验收

- 非 91 版本（1、83、89、90、92）目录打开与 `verify_storage` 均返回 1235 且磁盘原样保留；新建与重启目录保持版本 91 且无 `column_service`、`rows_v1`。
- `rg 'column_blocks|rocks::columns|rocks::generation|column_candidate|open_table\(.*ROWS\)|rows_v1' crates/kernel/src/` 为 0 命中。
- 容器内 `make check-docker`、`make restore-wire-crash`（28 条强杀恢复路径）与 `make build` 全部通过，退出码均为 0。
