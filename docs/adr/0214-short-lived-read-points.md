# ADR 0214 · 已确认提交的短期读点

E-14.6 已实现，短期读点在 `37e9ca7b` 通过[独立验收](../compatibility.md#e14-recovery)。

## 调用与取舍

固定应用 `0ca93b2a` 的 `moi/pkg/dao/system/workflow_rerun.go:110–164` 在一次系统连接上执行 `SELECT ts FROM (SELECT JSON_UNQUOTE(JSON_EXTRACT(mo_ctl('cn','GetSnapshot',''),'$.result')) AS ts) AS snapshot`。后续连接用该值为工作区分页和三个关联来源指定同一读点。页之间可能有提交，恢复工作流需要原先看到的行和关联状态。

固定 MO `f964de9b` 从运行时逻辑时钟取样，规划时解析 `MO_TS` 并保留调用租户。mors 的确认视图由本地提交发布门和 RocksDB 快照定义。保存一份已经打开的读视图，能直接复用列水位和索引，并规避把时间戳映射到另一次读视图的竞态。按时间戳回放 WAL 需要额外的日志索引和历史目录协议，逐次物化命名快照则需要付出拷贝、持久化和显式删除的成本。 [MO JSON_UNQUOTE](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go#L885-L916) · [MO 取点](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/ctl/cmd_snapshot.go#L24-L36) · [MO 绑定](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L5675-L5695) · [已确认视图](0202-confirmed-read-view.md)

DuckDB 以最老活动事务的读点约束清理。mors 延用已登记列水位保护冷对象，并让已开始的读者独立持有引用。目录和索引与列扫描使用同一 RocksDB 快照。注册表限制空闲快照的保留，例行维护释放过期引用。 [DuckDB 最老读者与清理](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L151-L164) · [清理排队](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L791-L799)

## 契约

- 系统管理员用常量 `mo_ctl('cn','GetSnapshot','')` 取新确认视图。直接投影、JSON 提取和解引号、单行派生投影共用绑定与求值。独立 `JSON_UNQUOTE` 结果沿用函数声明的 VARCHAR 类型。准备只描述结果。每次执行都读取当前已确认提交，包括调用者处于旧事务视图或有私有写时。CN、命令名大小写无关。其他控制命令走原入口。
- `MO_TS` 接受带引号的十进制双分量标识，物理段为正 `int64`，逻辑段为 `uint32`。物理段以当前墙钟毫秒和实例随机的亚毫秒偏移为起点，由进程单调分配。逻辑段使用实例独立随机值。这样可由 MO 的 `ParseTimestamp` 和 `DebugString` 往返，并在进程内不同注册表间避免重复。不同进程使用墙钟和随机分量隔离，独立进程间的唯一性为概率保证。匹配仅使用已登记的完整标识，年龄用单调时钟。上限 64 个视图，从首个点开始共用最长 15 分钟的保留窗口。满时淘汰最早且无读者借用的视图，全部被借用时显式拒绝。现有冷块 GC 需要同时释放保留视图。窗口到期停止发放，等待在途读者释放和维护线程尝试回收后开放新窗口。重启和实例销毁丢弃旧注册表。 [MO 时间戳编解码](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/pb/timestamp/timestamp.go#L115-L144)
- 一个普通只读 SELECT 的所有持久表来源必须显式指定同一点，支持单表、内连接、左连接以及现有索引、聚合和分页。当前授权与历史数据分开检查。每次准备和执行核对当前租户、授权及数据库和表身份。启用 relation rules 时，在同一当前权限视图解析活动规则，任何历史来源命中规则就报 `1235/0A000`。普通规则能引入派生关系及独立来源，自动套用会扩大历史读的同点绑定与授权范围，当前实现只允许能完整核验的持久表来源。规则变更会在已准备语句执行时重新检查，未命中规则的来源沿用普通历史读路径。跨租户订阅、同名重建、临时表、视图、系统来源、混合点、混合实时表、子查询、集合、锁定读及写入来源拒绝。命名快照继续使用原绑定。
- 注册引用不计为前台读者。实际查询持有自己的列访问守卫和读点引用，释放顺序覆盖完成、取消和错误。历史结果禁用以实时事务视图为键的权限或结果复用。
- 该范围覆盖短期单机恢复，任意墙钟历史、重启后复用、混合读点及迁移跨实例均不提供。无需持久数据迁移、磁盘格式改动或新增 crate。
