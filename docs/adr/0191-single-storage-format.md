# ADR 0191：开发阶段单一存储格式 90

> 格式 90 已由 [0192 单一列存与格式 91](0192-single-column-engine.md) 取代。以下为当时的切换记录。

状态：已实施。开发库不保留 v1–v89 磁盘兼容。

## 对外契约

MatrixOne 可见的 SQL、协议和结果不变。已有开发目录若 `format.version` 不是 90，`Engine::open`、`Engine::open_service` 和 `Engine::verify_storage` 都返回 1235，文案为 `unsupported storage format; rebuild the development database for the current format`，并且不改写该目录里的已提交数据。空目录，以及已经有 Rocks 文件但还没有 `format` 表、里面也没有用户数据的目录，都视为未初始化：打开时写入版本 90，再创建当前元数据。已有用户数据但没有格式版本时拒绝，并且不补写版本。`verify_storage` 不创建格式，缺格式表同样返回 1235。列布局只看 `column_service = 1`；行存引擎拒绝带该标记的库，列存服务拒绝没有该标记的库。损坏和非法元数据仍按完整性错误拒绝。

## 实施约束

全库唯一常量是 `STORAGE_FORMAT_VERSION = 90`。新建空库先写入该版本，列存服务再写 `column_service = 1`，然后创建当前元数据表。不再保留 `FormatFeature`、按 `version < N` 跳过的布局分支、运行时 `version.max(N)` 升级，以及 `ivfflat_entries_v1`、`mors.redb`、旧对象目录、`MLAY v1`、`MOBJ v1` 和列存 v84–v89 的原地迁移。新库直接按当前热行 `MLAY v2` 和对象 `MOBJ v2` 写入。旧行存文件 `rows_v1`、`column_blocks.rs`、`rocks/columns.rs`、`rocks/generation.rs` 仍在，留到下一步再删。序号 sidecar 和查询结果 sidecar 自己的记录版本不是这个库格式版本。

## 验收

打开版本 1、83、89、91 的目录时三个入口都拒绝，已提交的格式值和探针键保持原样。新建行库存 90 且没有列标记，新建列存服务存 90 且 `column_service = 1`。重启、快照、恢复之后版本仍是 90；把版本改掉或删掉后拒绝打开，改回 90 后原数据仍在。容器内 `make check-docker` 与 `make restore-wire-crash` 通过后再合入。
