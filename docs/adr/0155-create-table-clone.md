# ADR 0155：事务性 CREATE TABLE CLONE 的独立表复制

- 日期：2026-11-19
- 状态：Confirmed（Plain table 有界共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_table_clone.go` 和 `pkg/frontend/clone.go` 区分 database、跨账号/snapshot 与普通 table CLONE。普通表最终由 `pkg/sql/compile/operator.go::constructTableClone` 读取源 `mo_increment_columns.offset`，再由 `pkg/sql/colexec/table_clone/table_clone.go` 复制表和索引并调用 `updateDstAutoIncrColumns`。`pkg/incrservice` 的分配块大小为 10,000，目标从源当前分配块之后继续，而非从目标现有最大行值加一。

Rust 已有 LIKE 的 Schema 克隆、统一对象 ID/序号分配、事务 `View`、普通/UNIQUE/FULLTEXT/IVFFLAT 索引及持久/临时表 owner。此前 `CreateTable.clone` 没有执行路径，canonical SQL 会丢失 CLONE，最终按空列建表失败。CTAS 只能复制查询结果，不能保留完整 Schema、物理行身份和索引；共享源对象 ID 又会破坏后续 DDL/DML 隔离。

## 决策

分类层接受 sqlparser 0.53 原生 `CREATE [TEMPORARY] TABLE target CLONE source`，保留 TEMPORARY、IF NOT EXISTS 和跨库名称。CLONE 与 LIKE、显式列/约束或 AS query 混用明确报错，canonical SQL 保留 CLONE，SQL PREPARE 在每次 EXECUTE 重新读取源快照。

`engine/insert_select::materialize` 通过当前授权语句的同一事务 `View` 解析 BASE TABLE 源，包括读己之写和会话临时源。`create_like_schema` 清除 relation/database/primary/sequence/created_time、索引 ID、IVFFLAT 内部目录 ID 和列 sequence slot；原 CREATE owner 随后分配全部独立身份、目录和 ownership。固定 MO 独立实测允许持久目标克隆临时源、临时目标克隆持久源，也允许全新无授权角色/用户执行普通 CLONE；因此该形状不进入 LIKE/CTAS 的授权分支，系统库保护仍由原写入边界执行。

行复制保留物理 row identity，普通/UNIQUE 索引保留 entry value，并按索引名匹配目标独立索引后重写表前缀。IVFFLAT 额外按目标新 index ID 重写质心键和 entry 前缀，保留已训练质心及列表、距离类型；FULLTEXT 由复制后的行和 Schema 继续使用既有派生机制。目标创建、行/索引复制、目录和 ownership 都处于同一目标事务，COMMIT 后可见，ROLLBACK、可恢复错误或进程中止不会暴露部分目标。目录变更开始后的复制使用不可恢复取消边界完成，随后才允许事务结束。

普通 DML 的 100,000 行和 16 MiB 批量限制不用于驱动 CLONE 全量复制。原始键复制每批最多 4096 项且约 1 MiB，只限制读批内存；目标仍是一个 redb 写事务，没有新增 spill 或分布式对象存储。源/目标后续插入、更新、DROP 和重开使用各自独立身份。

每个自增列分别读取源序号的下一个可分配值 `N`，目标该列起点为 `(N / 10000) * 10000 + 10001`，使用受检算术。多列不能共用一个起点；例如固定 MO 源列分别推进到 201 和 20001 时，目标后续自动值分别为 10001 和 30001。序号 store 的自治提交及失败消耗规则保持原 owner。

本块仅接受 Plain table CLONE，不新增 database CLONE、snapshot/account/跨租户克隆、cluster by、HNSW、分区、外键或 fault-injection SQL 函数。没有新增依赖、存储字段、wire、ABI 或格式变化；最大格式 v69、ABI 14、feature bits 31。

## 验证要求

集中测试覆盖跨库 Schema/行/索引、default/ngram FULLTEXT、IVFFLAT、独立对象 ID、普通与多列自增分配块、两层克隆、显式事务快照、COMMIT/ROLLBACK、同事务 DROP+CREATE、临时源/目标、EXECUTE 时快照、权限、源/目标写入隔离和 20 万行原始复制。故障注入与进程强杀在自动提交和显式事务中验证目录、行、普通索引及 IVFFLAT 原子恢复。

固定 MO 使用独立空数据目录和非 6001 端口核对 Plain table、事务、自增、临时表及权限语义。最终使用同一冻结 `bin/mors` 串行回放 `pessimistic_transaction/clone/clone.sql`、`clone_in_alter_table.sql`、`git4data/clone/table_clone.sql`、`clone_can_rollback.sql` 和 `clone_autoincrement_col.sql`，按官方语句行号比较成功和完整错误块。命令、退出状态、哈希及保留边界登记到 `CHANGELOG.md`、`docs/compatibility.md`、`docs/mo-regression.md` 与机器审计。

## 最终验证

冻结候选 SHA256 为 `809c3e9b6f16738b92f512ec4668fa44ccac4f5874360d283aba55eb2ff1881c`，size 28311106。五份官方文件在同一候选上串行回放：clone 保持 303/251/1/0，clone_in_alter_table 保持 17/42/0/0，table_clone 从 26/46/0/0 变为 45/27/0/0，clone_can_rollback 从 19/23/0/0 变为 22/20/0/0，clone_autoincrement_col 从 16/16/0/0 变为 24/8/0/0。五份丢失成功和无法配对的新增错误行均为 0；rollback 的同 SQL 错误由第 41 行迁移到第 54 行，两个完整块及另外七个共同错误块变化均已保留。五份 runner/tester exit 均为 1，严格完整验收均未完成。

扩大 19 个 Rust 目标为 207 通过、0 失败、2 忽略；最终机械参数归组后，六个 focused 目标为 28 通过、0 失败、0 忽略。真实 MySQL 探针的全部结果符合预期，固定 MO 多列自增参考逐值一致。release build（115.25 秒）、最终全目标 Clippy（615.67 秒）、18 项脚本单测、fmt/gofmt、inventory 和 diff check 通过；inventory 为 442 个代码文件、130419 物理行。45 个最终产物与 45 个有效基线产物纳入 `compatibility/results/2026-11-19-create-table-clone-final-audit-macos-arm64.json`。

首次 MySQL 探针夹具漏建源 FULLTEXT 索引，修正夹具后用同一候选通过；首次全目标 Clippy 拒绝三个八参数函数，参数归组后重跑并通过。两类开发证据均保留。聚合 make check、1009、workspace 全量测试、全量 Go race/vet 和 make experiments 未运行；真实断电、满盘及 SQL 服务进程在 CLONE 中强杀未验证。
