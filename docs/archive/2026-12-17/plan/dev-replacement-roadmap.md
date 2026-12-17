# 空数据开发替换达标线与剩余能力块

> **历史归档 · 2026-12-17**　来自 `089da878` 的旧版材料。文中的“当前”、操作命令、候选和阶段编号仅限原记录。现行入口见[系统架构](../../../architecture.md)、[开发路线](../../../roadmap.md)和[归档说明](../../../archive/README.md)。

日期：2026-11-20
状态：c3 已完成本轮冻结差异纠偏与相同负载复验，等待独立核验；功能对齐和真实性能门槛均未通过。`8420c98` 仅是历史比较基线，不是验收结论。

## 0. 基线、路径和证据边界

本文件只回答一个问题：mo-rust 还需要交付哪些能力，才能在**空数据**条件下顶替 Matrixflow 本地开发使用的 MO 容器。它不是完整 MO 兼容声明，也不承诺任意 SQL 或性能等同。

固定事实源：

- mo-rust：`/Users/fangyuan/code/matrixone-rs/.claude/worktrees/codex/rust-kernel`，基线提交 `f82035c579dca40c26fe4a3aa6e98bc19b4d744d`。
- Matrixflow：`/Users/fangyuan/code/matrixflow`，主树 HEAD `827190e004fcce612a7cf01e16bc3bcd6f504cae`；`git worktree list --porcelain` 实际列出 59 棵树（含主树）。
- 固定 MO：`/Users/fangyuan/code/matrixone`，HEAD 已核对为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。
- 当前 Matrixflow Compose：`optools/matrixflow/docker-compose.yaml:16-20` 使用 `matrixone:4.2.6`、`matrixflow-mo` 和 `${MO_HOST_PORT:-6001}:6001`。该版本与固定 MO revision 的完整对应关系**未知/待查**；语义冲突时必须记录实测差异，不能用镜像标签推断固定源码行为。

路径约定：

- Matrixflow 证据路径相对 `/Users/fangyuan/code/matrixflow`；工作树新增证据保留 `.claude/worktrees/...` 前缀。
- mo-rust 当前实现路径相对本仓库根目录。
- MO 源码和官方用例路径相对 `/Users/fangyuan/code/matrixone`；官方用例均位于 `test/distributed/cases/`。
- 所有行号是本次实际读取或 `rg` 命中的行号。片段只保留判定所需部分。

检索方法：主树单独执行 `rg`，随后逐棵进入 `git worktree list --porcelain` 给出的工作树，对 Go/Python 和 canonical DDL 执行同类检索。工作树检索使用相对 `.` 的路径，避免绝对路径被 `.claude` 排除规则误过滤。生产 SQL、测试输入、注释和非数据库同名概念分开判定。宽检索输出被截断时不据此声明“无命中”。

## 1. “空数据下顶替本地 MO 容器供开发使用”的达标线

### 1.1 数据与功能范围

“空数据”指使用全新的 mo-rust 数据目录和容器卷，不读取既有 MO 文件、卷或业务数据。允许且必须执行 Matrixflow 自己的 canonical schema、初始 seed、守护 DDL，以及验收用的合成数据；不允许靠导入一份已在 MO 初始化好的数据库通过验收。

固定达标线包含：

1. Matrixflow 主树和本次 59 棵现有工作树中，生产 Go/Python 直接发出的 SQL、GORM/`database/sql` 生成的对应 SQL，以及 fresh system/tenant schema 和 seed 所需能力。
2. fresh 系统库安装、fresh 租户创建、账号认证、默认角色和授权、系统资源初始化、重连后的目录与权限读取。
3. 已定位的运行期链路：向量与全文检索、embedding 重建、SQL pipeline 表替换、导出查询、SQL editor 保存结果、S3 Parquet 导入、数据共享和 IAM 行列规则。
4. 第 82–103 块列出的部署与对比证据。

明确的边界：

- SQL editor 和通用 SQL pipeline 能接受用户输入；用户可能输入的完整 SQL 能力面是**未知/待查**，不能扩张成“支持全部 MO SQL”的结论。
- 测试里的任意语句样例不自动成为生产达标依赖。反之，生产代码中的 canonical DDL 即使目前没有运行数据，也属于 fresh 达标线。
- 未找到生产证据的 HNSW、独立 STAGE、MO SNAPSHOT、数据库 SAVEPOINT、生产 TLS 和实际启用的多语句连接，不另造固定达标块；后续出现真实调用时再重排路线图。
- 任意工作树以后新增或修改 SQL 时，需要重新检索并更新本文件。当前顺序只对上述证据基线负责。

### 1.2 最终验收条件

只有全部满足以下条件，才可声明达到本文件定义的开发替换线：

1. 第 82–103 块全部按顺序交付并推送；每块有真实提交哈希、集中测试、必要 ADR、兼容记录、冻结 `bin/mors` SHA256 和更新后的 `docs/code-size-report.md`。
2. 所有受影响 MO 官方 `.sql`/`.test` 与 `.result` 保持原样，在同一冻结候选上串行回放并逐行核对；失败和 upstream ignore 分开记录，不用修改 tester、resources 或 comparator 获得通过。
3. 在全新数据目录执行 `make check`、`make inventory`，并运行本路线图所有块的官方验收集合。该要求不代表此前每个中间块都重跑全量 1009 用例。
4. 用未修改的 Matrixflow 代码和现有配置入口完成真实 fresh 启动：系统 schema、seed、守护 DDL、系统资源初始化全部成功；随后创建租户、用户和默认角色，重连并执行上述运行期链路。
5. 使用独立容器名、独立卷和非 6001 宿主端口与现有 MO 并排运行；不读取或修改 `matrixflow-mo`、6001 和既有 MO 数据。
6. 对未实现能力保持显式错误。静态目录名单、空表、`SET` 返回成功或仅接受语法，均不能代替真实语义验收。
7. 真实性能须在指定负载上不劣于固定版本 MO。双方使用同机等额资源、同一驱动、数据、并发、隔离与持久性设置。按负载分别核对结果、成功数、错误和超时，比较吞吐、P50 和 P95 延迟。冷启动与预热后请求分开，重复并交换运行顺序。稳定慢于 MO 的入口登记为差异；样本不足或波动妨碍判断时保留待核实。local-dev 的业务参考版本单列。

## 2. 已交付且必须保留的相关基础

下表只列与本达标线直接相关、已在当前基线中核实的交付。哈希均来自当前分支的 `git show`/`git log`，不是计划编号。

| 已有能力 | 当前代码证据 | 已交付提交 |
|---|---|---|
| 向量与 JSON 基础类型 | `crates/kernel/src/schema.rs:112-128` 接受 `VECF32/VECF64`；`crates/kernel/src/types.rs` 有对应 Cell | `2b4fed4496dd71f43a777c2eadb8d2ba710576f7`；JSON 列 `56fd0608d1bf03ca415ea4a389fc78d161a53af4` |
| 普通/唯一二级索引与回填 | `crates/kernel/src/indexes.rs`、`crates/kernel/src/write.rs` | `a418ac8c266b9332b25d5430a8ac11bef2651c81`、`b283e4230bd2ea154d83f42b0467d0f46b2c1cd3` |
| FULLTEXT default/ngram 与字面量 MATCH | `crates/kernel/src/schema.rs:218-259`、`crates/kernel/src/fulltext.rs:1-8` | `013a04496507623f4dab3a51a2db6714d7bf3d16` |
| READ COMMITTED、writer wait 与锁读 | `crates/kernel/src/engine.rs`、事务集中测试 | `e178933273ed2924dc0ae59ee8ae4e2c4ef0b5f7`、`f5d9227bd35196961c0b369ca49a6437d23da89b` |
| 自动时间列与算术默认值 | `crates/kernel/src/default_expr.rs`、时间列写入路径 | `8bc5ced180b303fd95335ae215e5dfd7b3e8a362`、`122f511b9b9857bd584c23d7fec72bd5de2b53d4` |
| 时间间隔、格式和 UTC 基础 | `crates/kernel/src/temporal_interval.rs`、`crates/kernel/src/temporal_conversion.rs` | `3579374e6d6366215e38182592ec8cfab874ff0c`、`707cfa926126c0cc22bcb40b62fc78648efd625f` |
| SQL 层 PREPARE/EXECUTE | `crates/kernel/src/engine/session_prepare.rs` | `ce324e742c4875d175589f9d3261db1698de8e94` |
| 账号创建与租户管理员认证 | `crates/kernel/src/engine/account_sql.rs`、`internal/gateway` | `2d6d22f9903b2311dd4de6a8f4d73cb034c040fc` |
| 用户、角色、授撤权与 grant option 基础 | `crates/kernel/src/engine/role_sql.rs`、`crates/kernel/src/engine/roles.rs` | `80f43eda6dc32637ac0ee67d2b1b880cf5e885bf`、`7181bea70b084cb3aa6950242bd6b3f209973c54`、`4e13562a9147eb1a0f80a8e331e723ff614aa2f8` |
| `current_role()` 会话角色函数 | `crates/kernel/src/expr.rs:1416-1419`、`crates/kernel/src/bind.rs:1530-1533` | `524eceec7ac738047bebdb9607837806b92c8568` |
| 动态基础目录与 information_schema | `crates/kernel/src/system_relations.rs:39-88,125-323`、`crates/kernel/src/engine/relation_catalog.rs` | `13bfbd8dd6194fefc2a462e292a97aa63b8833aa`、`37e23ad8363125e97660ef1097940a4ee20129fa`、`d87ddcc9d5b7ab1b83d02dc31b6eb366380adcc6` |
| 账号/角色目录投影 | `crates/kernel/src/engine/system_catalog.rs` | `c86be4b7987f31900a8a07ef210b8c7a3dcdc0a0` |
| utf8mb4 与基础 collation | `crates/kernel/src/schema.rs:65-81`、`internal/gateway/result.go` | `709037dedc5d304fd6f746c5b86df174f213b212` |
| JSON arrow 与共享 JSON 依赖 | `crates/kernel/src/json.rs` | `f19b72362355c703bdd6d5e3628bb90a8c50d3d9` |
| JOIN UPDATE 与有界 INSERT SELECT | `crates/kernel/src/engine/multi_update.rs`、`crates/kernel/src/engine/insert_select.rs` | `0278ad497a004392c5fa04621c32f7fd1949d14a`、`f27ef975b6b729226433db6a1c155bd6b2c71081` |
| 用户变量文本读取 | `crates/kernel/src/user_variable.rs` | `f82035c579dca40c26fe4a3aa6e98bc19b4d744d` |

## 3. Matrixflow 实际 SQL 能力证据

### 3.1 DDL、fresh schema 与类型

- `moi/pkg/dao/upgrade/registry.go:331-364`：`WithBootstrapSchema(system.Tables(), v1_0_0.SeedFreshSystem, nil)`，租户也配置 `SeedFreshTenant`；fresh 不是历史 migration 的简单重放。
- `moi/pkg/components/upgrade/bootstrap.go:40-70`：在一个事务中逐表执行 `table.SQL`、seed 和最终版本写入。
- `moi/pkg/components/upgrade/bootstrap.go:140-145,174-189`：查询 `information_schema.tables/columns`，缺少守护列时执行 `ALTER TABLE ... ADD COLUMN`。
- `moi/pkg/dao/system/tables.go:1560-1582`：`embedding VECF64(1024)`、`TIMESTAMP(6)`、`ON UPDATE CURRENT_TIMESTAMP(6)`、复合主键、FULLTEXT 和普通复合索引同时出现在 canonical DDL。
- `moi/pkg/dao/tenant/knowledge_vector_index.go:63-94`：`VECF64`、`JSON`、`LONGBLOB`、多个普通索引和 `FULLTEXT KEY`。
- `moi/pkg/dao/tenant/tables.go:503-514`：`FULLTEXT KEY ... WITH PARSER ngram`。
- `moi/pkg/dao/tenant/tables.go:1438-1442,1464-1465`：真实 `FOREIGN KEY ... REFERENCES ...`。
- `moi/pkg/dao/upgrade/v1_0_0/offset178_system_column_widths.go:38-45`：多个 `ALTER TABLE ... MODIFY COLUMN`，同时改变宽度、NULL、DEFAULT、COMMENT。
- `moi/pkg/dao/upgrade/v1_0_0/offset212_execution_status_numeric.go:134-154`：把状态列 `MODIFY COLUMN ... INT` 并配套数据转换。
- `.claude/worktrees/codex/kb-reembed-admission/moi/pkg/dao/tenant/knowledge_embedding_update.go:214-256`：读取 `information_schema.columns/statistics`，同维执行 `CREATE TABLE ... CLONE ...`，不同维执行 LIKE、DROP IVFFLAT、`ALTER TABLE ... MODIFY COLUMN embedding <vectorType>`。

当前结论：常见标量/JSON/向量类型、复合主键、普通/唯一索引、default/ngram FULLTEXT 和自动时间列已有基础；LIKE、CLONE、通用/向量 MODIFY、外键和 IVFFLAT 是剩余缺口。生产 canonical DDL 未检索到列级 COLLATE 或命名列约束的真实需求，不把它们虚列为块。

最相关官方案例：

- `test/distributed/cases/database/create_table_like.sql`
- `test/distributed/cases/ddl/create_table_like.sql`
- `test/distributed/cases/ddl/alter_table_modify_column.sql`
- `test/distributed/cases/ddl/alter_table.sql`
- `test/distributed/cases/pessimistic_transaction/clone/clone.sql`
- `test/distributed/cases/foreign_key/fk_base.sql`

### 3.2 普通、全文和向量索引

- `workers/go-worker/pkg/workitems/retrieval_vector.go:163-194`：canonical 向量表包含 `VECF32`、普通索引和 FULLTEXT。
- `workers/go-worker/pkg/workitems/retrieval_vector.go:234-264`：先查 `information_schema.statistics`，再查 `mo_catalog.mo_indexes/mo_tables`，最后发出 `CREATE INDEX ... USING ivfflat ... LISTS ... OP_TYPE ...`。
- `moi/pkg/dao/tenant/knowledge_vector_index.go:123-135`：以 `LOWER(INDEX_TYPE) = 'ivfflat'` 判重，再创建 IVFFLAT。
- `moi/pkg/dao/tenant/semantic_model_source_document.go:442-452`：`MATCH(content) AGAINST(? IN NATURAL LANGUAGE MODE)` 使用绑定参数，向量距离使用 `cosine_similarity`/`L2_distance`。
- `moi/pkg/dao/tenant/tables.go:510-513`：ngram 是真实 fresh DDL 需求，已对应现有实现，不是新缺口。

当前结论：`crates/kernel/src/fulltext.rs:130-137` 仍只接受字符串字面量；`crates/kernel/src/schema.rs` 没有 IVFFLAT 索引算法绑定。普通/唯一索引与 FULLTEXT 字面量求值已完成。生产 Go/Python 未找到 `USING HNSW`；`crates/kernel/src/bin/vector_lab.rs` 的 synthetic HNSW experiment 不能算作 SQL HNSW 交付，也不是当前固定达标依赖。

最相关官方案例：

- `test/distributed/cases/fulltext/fulltext.sql`
- `test/distributed/cases/fulltext/fulltext1.sql`
- `test/distributed/cases/fulltext/fulltext2.sql`
- `test/distributed/cases/fulltext/fulltext_bm25.sql`
- `test/distributed/cases/fulltext/fulltext_pushdown.sql`
- `test/distributed/cases/vector/vector_ivf.sql`
- `test/distributed/cases/vector/vector_ivf_f64.sql`
- `test/distributed/cases/vector/vector_ivfflat_committed_search.sql`
- `test/distributed/cases/vector/vector_ivfflat_inmem_search.sql`
- 参数化 MATCH 的直接官方案例：**未知/待查**；必须增加 mo-rust 集中测试和 MOI 原语句验收。

### 3.3 事务、隔离与访问模式

- `moi/pkg/components/database/sqlsource/sql_source.go:57-72`：非默认隔离先执行 `SET TRANSACTION ISOLATION LEVEL <level>`；`ReadOnly` 时明确执行 `START TRANSACTION READ ONLY`，否则执行 `START TRANSACTION`。
- `moi/pkg/components/database/sqlsource/sql_source.go:171-183`：实际映射 `REPEATABLE READ`、`READ COMMITTED`、`READ UNCOMMITTED`、`SERIALIZABLE`。
- `moi/pkg/components/transaction/transaction.go:704-709`：GORM `Begin(&sql.TxOptions{Isolation: configured.isolation, ReadOnly: configured.readOnly})` 把选项交给上述驱动。
- `moi/pkg/components/config/runtime.go:933-940`：生产调用 `transaction.ReadOnly()` 和 `transaction.WithIsolation(sql.LevelRepeatableRead)`。
- `moi/pkg/service/loadtask/structured_load_runtime_api.go:254`：生产请求 READ COMMITTED。
- `moi/pkg/service/workspacemember/sampledata_owner_transfer.go:84`：生产请求 SERIALIZABLE。
- `workers/go-worker/pkg/workitems/data_sql_pipeline.go:296-322`：事务内 DROP target、CREATE CLONE，任一步失败回滚。

当前结论：第 85 块已交付单次事务 READ ONLY/READ WRITE。Rust 在持久表写升级与锁读前执行真实只读约束，COMMIT/ROLLBACK、嵌套 BEGIN 和隐式事务保持正确复位，RC/RR 快照不变。固定 MO 独立参考实例实测 READ ONLY 后写语句、DDL 和锁读仍执行，该行为差异已登记。`crates/kernel/src/engine/session_vars.rs` 对 `SET TRANSACTION` 继续做形状检查，独立 live switch 仅支持 RC/RR；固定 MO `pkg/frontend/self_handle.go:526-529` 对 SET TRANSACTION 也只有 TODO。因此本路线图不为 MOI 的 SERIALIZABLE 请求虚构一套新隔离实现，也不新增 SET TRANSACTION 默认访问模式。

数据库 SAVEPOINT 的生产 SQL 证据未找到；Flink savepoint 不计入数据库能力。

最相关官方案例：

- `test/distributed/cases/set/set_transaction.sql:3-4` 只直接覆盖 SET GLOBAL/SESSION TRANSACTION 的隔离与访问模式形状。
- `test/distributed/cases/pessimistic_transaction/atomicity.sql`
- `test/distributed/cases/pessimistic_transaction/transaction_enhance.sql`
- `test/distributed/cases/pessimistic_transaction/isolation.sql`
- `test/distributed/cases/pessimistic_transaction/autocommit_isolation.sql`
- `START TRANSACTION READ ONLY` 的直接官方案例：全案例大小写不敏感检索未找到，**未知/待查**。

### 3.4 Account、User、Role、GRANT/REVOKE 与行列规则

- `moi/pkg/components/database/account.go:163-165,253`：`CREATE ACCOUNT ... ADMIN_NAME ... IDENTIFIED BY ...` 和 `DROP ACCOUNT IF EXISTS`。
- `moi/pkg/components/database/account.go:302-320`：租户初始化依次执行 SET GLOBAL save_query_result、CREATE DATABASE、protectDatabase、USE、CREATE ROLE、表级 GRANT 和 fresh bootstrap。
- `moi/pkg/components/database/workspace_member.go:41,69`：`CREATE USER ... DEFAULT ROLE ...`、`DROP USER`。
- `moi/pkg/components/database/iam_role.go:229-253`：CONNECT、SHOW DATABASES、CREATE/DROP DATABASE、库级 DDL、TRUNCATE/REFERENCE/INDEX 和角色继承授权。
- `moi/pkg/components/database/iam_data_privilege.go:44-60,100-118`：表/库授权、`SHOW TABLES ON DATABASE`、`WITH GRANT OPTION`。
- `moi/pkg/components/database/iam_data_privilege.go:64-90`：`ALTER ROLE ... ADD/DROP RULE ... ON TABLE ...`。
- `moi/pkg/service/iam/database_connection_role.go:133-138`：连接初始化真实执行 `SET ROLE` 和 `SET enable_remap_hint = 1`。
- `moi/pkg/dao/upgrade/v1_0_0/permission_reconcile.go:457-510`：读取 `mo_role_privs`、`mo_user_grant JOIN mo_role/mo_user`、`mo_role_grant`，依赖真实 ID 和授权回读。

当前结论：账号、用户、角色和多数授撤权已交付；`crates/kernel/src/engine/role_sql.rs:685-724` 的表权限缺 REFERENCE/INDEX，`:839-840` 明确拒绝 SHOW TABLES grant option。`crates/kernel/src/system_relations.rs:409-425` 没有 `mo_user_grant/mo_role_grant/mo_role_privs/mo_role_rule` 的动态 lookup，`:957-999` 的名单登记不等于可查询目录。剩余工作必须覆盖授权执行、目录回读和规则重写三条链路。

最相关官方案例：

- `test/distributed/cases/zz_accesscontrol/grant_privs_role.sql`
- `test/distributed/cases/tenant/privilege/create_user_default_role.sql`
- `test/distributed/cases/dml/show/show6.sql`
- `test/distributed/cases/zz_accesscontrol/role_rule.sql`

### 3.5 LOAD DATA、STAGE 与 S3

- `moi/pkg/components/database/parquet.go:101-113`：生产生成 `LOAD DATA URL S3OPTION`，明确包含 Parquet、bucket、filepath、endpoint、provider=minio、AK/SK 和 `PARALLEL 'TRUE'`。
- `workers/go-worker/pkg/workitems/data_sql_pipeline_test.go:209-213` 的 CREATE STAGE/LOAD INFILE 等属于通用 pipeline 测试输入，不是已定位的生产固定调用；任意用户输入仍是**未知/待查**。
- 主树及全部工作树生产 Go/Python 未找到独立 `CREATE/DROP STAGE` 调用。S3 达标需求来自 LOAD DATA URL 本身，不能用静态空 `mo_stages` 通过。

最相关官方案例：

- `test/distributed/cases/load_data/load_data_parquet.sql`
- `test/distributed/cases/load_data/load_data.sql`（通用回归；INFILE 不是当前 MOI 固定生产需求）
- 独立 STAGE 的 MOI 生产验收：无证据，不列入固定达标线。

### 3.6 MO SNAPSHOT

- 主树及全部工作树生产 Go/Python 未找到 `CREATE/DROP/RESTORE SNAPSHOT` 或 `FROM ... SNAPSHOT` 的 MO SQL。
- `workers/go-worker/pkg/workitems/data_sql_pipeline_test.go:209` 的 `CREATE SNAPSHOT daily FOR ACCOUNT` 是通用用户语句测试样例；compute/workspace snapshot 是 Matrixflow 业务对象，不是 MO SNAPSHOT。

当前结论：不设置独立 MO SNAPSHOT 能力块。任意 SQL 用户是否需要它是**未知/待查**，不能写成“MOI 已验证不需要任何未来 snapshot 能力”。

最相关官方案例：当前固定达标线无；直接生产对应案例**未知/待查**。

### 3.7 Publication / Subscription

- `moi/pkg/components/database/data_share.go:573-584,609-628`：`SHOW PUBLICATIONS` 按 8 列 Scan。
- `moi/pkg/components/database/data_share.go:698-725`：`SHOW SUBSCRIPTIONS ALL`，读取订阅事实。
- `moi/pkg/components/database/data_share.go:755-794`：CREATE/ALTER/DROP PUBLICATION，以及 `CREATE DATABASE ... FROM <account> PUBLICATION ...`。
- `moi/pkg/dao/tenant/catalog_metadata_discovery.go:53-64`：`mo_database JOIN mo_account LEFT JOIN mo_subs`，读取订阅状态、源账号、源库和发布表，再聚合 `mo_tables`。

当前结论：发布订阅 DDL、SHOW 列形状、订阅库可见性以及 `mo_pubs/mo_subs` 动态目录都未完成，不能用空关系或只接受 DDL 通过。

最相关官方案例：

- `test/distributed/cases/publication_subscription/pub_sub.sql`
- `test/distributed/cases/publication_subscription/pub_sub2.sql`
- `test/distributed/cases/publication_subscription/pub_sub3.sql`
- `test/distributed/cases/publication_subscription/pub_sub4.sql`
- `test/distributed/cases/publication_subscription/publish_subscribe.sql`

### 3.8 系统变量与保存查询结果

- `moi/pkg/components/database/account.go:302`：`SET GLOBAL save_query_result = ON`。
- `moi/pkg/components/database/sql_editor.go:125,140-143`：`SELECT last_query_id()`、`SELECT @@save_query_result`、`SET save_query_result = ON`。
- `moi/pkg/components/database/sql_editor.go:619-630`：`SELECT * FROM result_scan('<uuid>') ... LIMIT ? OFFSET ?` 和 `SELECT query_id FROM meta_scan('<uuid>') ... LIMIT 1`。
- `workers/go-worker/pkg/workitems/data_run_sql.go:149,205`：worker 在固定连接启用保存结果并读取 statement ID。
- `moi/pkg/components/database/account.go:565-601`：`protected_databases` 通过 `SHOW VARIABLES LIKE ...` 读出，再以 `SET GLOBAL` 写回逗号列表。
- `moi/pkg/dao/upgrade/v1_0_0/upgrade.go:7277-7313`：升级守护再次读改写 `protected_databases` 并验证回读。
- `moi/pkg/components/database/data_privilege_capabilities.go:44,59-76`：`SET enable_remap_hint`、`SELECT @@enable_remap_hint`、`current_role()` 和 `mo_role_rule LIMIT 0` 是同一行列规则探针。

当前结论：mo-rust 未找到这些变量和结果函数的实现。`save_query_result` 需要真实保存、ID、metadata、分页/CSV 读取和过期/大小边界；只接受 SET/SELECT 变量不构成完成。固定 MO 全 `pkg` 与官方案例检索未找到 `protected_databases` 定义，其上游 owner、DROP 保护细节和直接官方案例均为**未知/待查**，而 MOI 的读改写 SQL 需求是已确认事实。

最相关官方案例：

- `test/distributed/cases/save_query_result/save_query_result.sql`
- `test/distributed/cases/query_result/query_result.sql`
- `test/distributed/cases/query_result/query_result_cloud.sql`
- `test/distributed/cases/system_variable/system_variables_new.sql`
- `test/distributed/cases/zz_accesscontrol/role_rule.sql`
- `protected_databases` 直接官方案例：**未知/待查**。

### 3.9 information_schema / mo_catalog 与目录函数

- `moi/pkg/components/upgrade/bootstrap.go:140-145,180-189`：fresh 检测和守护 DDL 依赖 information_schema 的真实行列。
- `moi/pkg/dao/tenant/matrixone_table_read.go:338-344`：information_schema columns LEFT JOIN `mo_columns`，使用 `current_account_id()` 和 `att_is_hidden`。
- `moi/pkg/dao/tenant/matrixone_table_read.go:765-775`：使用 `mo_table_rows()`、`mo_table_size()`、`rel_createsql` 和 `current_account_id()`。
- `moi/pkg/dao/tenant/catalog_metadata_discovery.go:53-64`：需要 `mo_database/mo_account/mo_subs/mo_tables` 的 ID、版本和订阅字段。
- `moi/pkg/dao/tenant/iam_authorization.go:618-680`：需要 `mo_role_privs`、`obj_id/privilege_level/with_grant_option`、表逻辑 ID、owner role 和 `current_account_id()`。
- `moi/pkg/dao/upgrade/v1_0_0/permission_reconcile.go:480-510`：需要 `mo_user.user_id`、`mo_role.role_id` 和用户/角色 grant ID 回读。

当前结论：`mo_database/mo_tables/mo_indexes` 和多个 information_schema 关系已有真实字段；`mo_columns` 当前 `crates/kernel/src/system_relations.rs:198-212` 只有 8 个字段，缺 `att_is_hidden`。当前代码未找到 `current_account_id()`、`mo_table_rows()`、`mo_table_size()`；`mo_user/mo_role/mo_account` 的窄投影缺查询需要的 ID。授权、规则和订阅目录另列块，避免以一个“大目录块”掩盖不同 owner。

最相关官方案例：

- `test/distributed/cases/metadata/information_schema.sql`
- `test/distributed/cases/metadata/information_schema_statistics.sql`
- `test/distributed/cases/zz_accesscontrol/grant_privs_role.sql`
- `test/distributed/cases/zz_accesscontrol/role_rule.sql`
- `test/distributed/cases/publication_subscription/pub_sub.sql`

### 3.10 连接、协议、PREPARE、多语句、字符集和 TLS

- `moi/pkg/components/database/account.go:465-478`：Go DSN 使用 `charset=utf8mb4&parseTime=True&loc=UTC`，并设置 `config.InterpolateParams = true`。
- `moi/pkg/components/database/sqlsource/sql_source.go:57-72`：同一驱动还负责事务 SQL；`?` 不能直接当作二进制 PREPARE 需求。
- `workers/memory-extract-worker/pkg/config.py:26-33`、`workers/memory-extract-worker/pkg/db.py:300-309`：PyMySQL 使用 utf8mb4、租户账号和 `autocommit=False`。
- `sdk/go-worker-sdk/workspace.go:514-518,550-562`：存在 `WithDBMultiStatements` 及配置传递；主树和全部工作树只命中各副本定义/测试，没有生产启用调用。
- 生产连接配置未找到 TLS 启用证据。协议库含 TLS 类型或证书 helper 不代表 Matrixflow 服务启用了 TLS。

当前结论：SQL PREPARE 已由 `ce324e742c4875d175589f9d3261db1698de8e94` 交付；utf8mb4 基础已存在。`internal/gateway/server.go:24-30` 强制 loopback，`cmd/mors/main.go:34-41,59-60` 也拒绝非 loopback，容器替换块必须提供显式、安全、带认证的容器网络监听配置。`internal/gateway/packet_budget.go:18` 当前不协商 TLS/compression；基于 MOI 证据不另设 TLS 块，多语句也不设固定达标块。

最相关官方案例：

- `test/distributed/cases/prepare/prepare_transaction.sql`
- `test/distributed/cases/prepare/prepare_like.sql`
- `test/distributed/cases/charset_collation/charset_collation_basic.sql`
- `test/distributed/cases/charset_collation/charset_collation_advanced.sql`
- `test/distributed/cases/charset_collation/charset_collation_errors.sql`
- MOI 生产 TLS/多语句直接案例：无启用证据，**未知/待查**。

### 3.11 运行期表达式与行源

- `moi/pkg/dao/tenant/export_task.go:479-485`：`UNNEST(files.full_path, '$.full_path', false)` 派生行源和 `LIKE ? ESCAPE '!'`。
- `moi/pkg/dao/tenant/agent_conversation.go:787-797`：JSON 通配路径 `$._moi_turn.facts.messages[*].parts` 和显式 LIKE ESCAPE。
- `moi/pkg/dao/system/workflow.go:2248`：`CASE WHEN JSON_VALID(...)`。
- `moi/pkg/dao/system/data_share.go:253-265`：JSON_VALID、嵌套 JSON_EXTRACT 和 `ROW_NUMBER() OVER (PARTITION BY ... ORDER BY ...)`。
- `moi/pkg/dao/tenant/agent_runtime_outbox_claim.go:81`：`TIMESTAMPDIFF(MICROSECOND, ..., UTC_TIMESTAMP(6))`；对应时间机制已交付，不列为新缺口。

当前结论：`crates/kernel/src/bind.rs:860-862` 明确拒绝 LIKE ESCAPE；`crates/kernel/src/json.rs:120-227` 只有 JSON_OBJECT/ARRAY/EXTRACT/UNQUOTE 基础，缺 JSON_VALID 和通配路径；当前执行代码未找到 UNNEST、ROW_NUMBER 实现。

最相关官方案例：

- `test/distributed/cases/function/func_like.test`
- `test/distributed/cases/dtype/json.test`
- `test/distributed/cases/function/table_func_unnest.test`
- `test/distributed/cases/window/window.sql`

### 3.12 动态 SQL 的未决边界

- `moi/pkg/components/database/sql_editor.go` 执行调用方给出的 statement；`workers/go-worker/pkg/workitems/data_sql_pipeline.go:263-269,286-296` 执行 PreStatements、Statements、PostStatements。
- 这些入口说明“任意 SQL”可能被送达数据库，但没有给出可枚举的固定语句全集。完整能力需求是**未知/待查**。

因此，本文件的“顶替供开发使用”是已定位 fresh 与生产链路的可验收合同，同时保留 SQL editor/pipeline 对未覆盖语句显式报错。若产品要求任意 MO SQL，则需另行定义完整 MO 替代计划，不能把本文件 22 块解释成该目标已经完成。

## 4. 能力块、MO 机制和唯一顺序

共同交付规则：每块优先复用固定 MO 的共同机制，在 mo-rust 现有 AST、事务和存储边界上适配，不添加按 MOI 表名或单条语句硬编码的特例。每块先跑最窄集中测试，交付时用同一冻结二进制串行回放下列官方文件并逐行审计；涉及事务、持久化或公开合同的变化先更新 ADR。下列“依赖”包含代码依赖和为控制回归范围规定的交付依赖。

### 第 82 块：事务性 `CREATE TABLE ... LIKE ...` Schema 与索引克隆（已交付）

- **交付**：提交 `16c4155565ea7f6ce3843ee744c0a1ef512f2f11`；[ADR 0151](../../../adr/0151-create-table-like.md)；冻结 `bin/mors` SHA256 `516ec1f345ada92ff04a88f476ac13f1cd051aa48f0272184d0b7369dd571166`。
- **实际范围**：从同一事务快照解析源 BASE TABLE，克隆当前可表示的列、默认值、自动时间属性、主键、普通/UNIQUE/FULLTEXT 索引；生成独立目标 Schema、索引和序列身份，不复制行或源高水位，目标后续 DDL/DML 不反向修改源表。跨库、IF NOT EXISTS、源不存在/视图/临时表、SQL PREPARE 和回滚已按固定 MO 验收。
- **保留边界**：表 COMMENT、charset/collation 没有新增持久表示；IVFFLAT/HNSW 建索引与搜索、外键、分区、CLONE 和 SHOW CREATE VIEW 不在本块已交付范围。完整限制及保留失败见机器审计（历史路径 `../../compatibility/results/2026-11-19-create-table-like-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/build_ddl.go:732-787` 在同一 snapshot Resolve 源表，`ConstructCreateTableSQL` 重建 CREATE AST 后重新走 `buildCreateTable`。
- **官方验收**：`test/distributed/cases/database/create_table_like.sql`、`test/distributed/cases/ddl/create_table_like.sql`；补充事务回滚和索引独立性的 mo-rust 集中测试。
- **依赖**：第 81 块基线；保留 `a418ac8c266b9332b25d5430a8ac11bef2651c81`、`013a04496507623f4dab3a51a2db6714d7bf3d16` 的索引语义。

### 第 83 块：参数化 FULLTEXT MATCH（已交付）

- **交付**：提交 `8aebd1c66d4a4f2ba164f28b1fbe2223670219a1`；[ADR 0152](../../../adr/0152-parameterized-fulltext-match.md)；冻结 `bin/mors` SHA256 `ef99857222ef3a948617287fc9bebd39d016b1c8085faac4adbd821348a14053`。
- **实际范围**：统一参数访客显式绑定 MATCH 内的 `Value::Placeholder`，普通参数和 SQL PREPARE 在 SELECT score、WHERE 与自然语言模式中和字面量结果一致；准备期保留参数计数和 `?` 标题。空串使用固定 MO 的 1064 pattern-empty 错误，NULL 和非字符串保持字面量等价错误。四个集中目标 17/17 通过，三份官方 FULLTEXT 回放无丢失成功或新增错误行。
- **保留边界**：default/ngram 分词、索引选择、统计缓存和评分沿用原 owner；query expansion、任意 search expression 和完整 FULLTEXT 能力未扩张。三份官方文件仍保留独立失败，fulltext2 保留三条官方忽略；参数化 MATCH 的直接验收来自 MOI 原形状 Rust 测试。首份文件首轮大插入超时级联及空载复跑选择理由、第 381 行共同错误块变化和完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-19-parameterized-fulltext-match-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/base_binder.go:1156-1171` 把 pattern/mode/columns 绑定为 `fulltext_match` 参数；`pkg/sql/colexec/table_function/fulltext.go` 是执行 owner。MOI 的 Go 参数插值证据说明可先复用 mo-rust 参数替换边界，不需要另造全文算法。
- **官方验收**：`test/distributed/cases/fulltext/fulltext.sql`、`test/distributed/cases/fulltext/fulltext1.sql`、`test/distributed/cases/fulltext/fulltext2.sql`；参数化 MATCH 直接官方案例**未知/待查**，已补 `semantic_model_source_document.go:442-443` 原形状测试。
- **依赖**：第 82 块交付后执行；FULLTEXT 基础 `013a04496507623f4dab3a51a2db6714d7bf3d16`。

### 第 84 块：IVFFLAT DDL、目录、搜索与 LIKE 保留（已交付）

- **交付**：提交 `5b07cfde29d73ef07c1f3b1c00afcc897d09ee6a`；[ADR 0153](../../../adr/0153-transactional-ivfflat.md)；冻结 `bin/mors` SHA256 `107ea5bf58b63fd3100fa04c9d950a5af4d49accae71c265fdf77e4943ecefa4`。
- **实际范围**：实现 IVFFLAT 主索引及质心/entry 持久化、DROP、事务内非空回填、committed/in-memory 候选搜索、维度/距离检查、真实目录投影和 CREATE TABLE LIKE 独立克隆。集中测试 17 个目标 187 通过、4 忽略；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：训练最多取前 `max(lists*50,10000)` 个样本，probe 为 `min(5,lists)`；不宣称大表质心与 MO 完整 SAMPLE 逐值一致。L1 仅支持建索引；通用 f32/f64 官方文件仍保留 LOAD DATA 等独立失败，完整限制及逐语句比较见机器审计（历史路径 `../../compatibility/results/2026-11-19-transactional-ivfflat-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/vectorindex/ivfflat/`、`pkg/sql/colexec/table_function/ivf_create.go`、`pkg/sql/colexec/table_function/ivf_search.go:59-66`；第 86 块复用本块 LIKE/索引克隆机制。
- **官方验收**：五份受影响文件使用同一冻结程序串行回放；committed、in-memory 和 information_schema 三份严格完整通过，f32/f64 各新增 5 条成功且保留独立失败，五份均无丢失成功或新增错误行。
- **依赖**：第 82–83 块；向量类型基础 `2b4fed4496dd71f43a777c2eadb8d2ba710576f7`。

### 第 85 块：START TRANSACTION READ ONLY / READ WRITE（已交付）

- **交付**：提交 `efd92955074b1a71f467c89778818fde6a479e7c`；[ADR 0154](../../../adr/0154-transaction-access-mode.md)；冻结 `bin/mors` SHA256 `435214e624beee59ea194b97456a1ddb1268624644868d28392f8883eb8694ac`。
- **实际范围**：解析并执行零或一个 `READ ONLY` / `READ WRITE` 访问模式，绑定到本次事务而不永久改写 session 默认。持久表 DDL/DML 和锁读在取得写者前返回 MySQL 1792、SQLSTATE 25006；普通 SELECT 保持 RC/RR。覆盖嵌套 BEGIN、COMMIT/ROLLBACK、autocommit=0、真实 MySQL 调用及不支持形状。12 个 Rust 目标 182 通过、0 失败、2 个条件忽略。
- **保留边界**：固定 MO 独立参考实例实测 READ ONLY 后写语句、DDL 和锁读仍执行，Rust 按 Matrixflow 真实需求实现严格只读并登记该差异。未新增 SET TRANSACTION 默认访问模式、新隔离级别或账户/角色事务语义。三份官方文件没有直接访问模式案例；atomicity 和 transaction_enhance 保留独立失败，完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-19-transaction-access-mode-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/parsers/tree/txn.go:18-60` 的 `ReadWriteMode`，`pkg/sql/plan/build_transation.go:22-43` 的 `TransationBegin_READ_ONLY/READ_WRITE`；`FeTxnOption` 的传播边界和独立实测共同确认固定 MO 此处只接受语法。
- **官方验收**：三份受影响文件使用同一冻结程序串行回放；`set/set_transaction.sql` 保持 **4/0/0/0** 严格完整通过，`atomicity.sql` 保持 **197/13/12/0**，`transaction_enhance.sql` 保持 **279/34/0/0**。三份新增/丢失成功、新增错误行及共同错误块变化均为 **0**，27+27 个证据产物已复核。
- **依赖**：第 82–84 块；RC/RR 与锁读基线 `e178933273ed2924dc0ae59ee8ae4e2c4ef0b5f7`、`f5d9227bd35196961c0b369ca49a6437d23da89b`。

### 第 86 块：事务性 `CREATE TABLE ... CLONE ...`（已交付）

- **交付**：提交 `b0ed9760996ef9244b8b20d1c5d82e0ad68c8f2f`；[ADR 0155](../../../adr/0155-create-table-clone.md)；冻结 `bin/mors` SHA256 `809c3e9b6f16738b92f512ec4668fa44ccac4f5874360d283aba55eb2ff1881c`。
- **实际范围**：在同一目标事务复制 Plain table 的独立 Schema、目录、ownership、物理行、普通/UNIQUE/FULLTEXT/IVFFLAT 索引，逐列继承自增分配块。覆盖跨库、临时源/目标、PREPARE、快照、COMMIT/ROLLBACK、同事务 DROP+CREATE、失败/子进程强杀恢复、源/目标写入隔离及 20 万行复制。扩大 19 个 Rust 目标 207 通过、2 忽略，最终参数归组后的六个 focused 目标 28 通过。
- **保留边界**：只接受 Plain table CLONE；database、snapshot/account/跨租户、CLUSTER BY、HNSW、分区、外键和 MO fault-injection SQL 函数未新增。五份官方文件仍保留独立失败，`clone_in_alter_table.sql` 没有 CLONE；rollback 的第 41→54 行同 SQL 错误迁移及七处共同错误块变化完整记录于机器审计（历史路径 `../../compatibility/results/2026-11-19-create-table-clone-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/build_table_clone.go`、`pkg/frontend/clone.go`、`pkg/sql/compile/operator.go::constructTableClone`、`pkg/sql/colexec/table_clone/table_clone.go` 和 `pkg/incrservice` 的独立 10,000 值分配块。
- **官方验收**：五份受影响文件使用同一冻结程序串行回放；table_clone 新增 19 条成功，clone_can_rollback 新增 3 条，clone_autoincrement_col 新增 8 条，另两份保持成功数。五份丢失成功和无法配对的新增错误行均为 0，45+45 个证据产物已复核。
- **依赖**：第 82–85 块，尤其 LIKE、IVFFLAT 和事务访问模式。

### 第 87 块：ALTER TABLE MODIFY COLUMN 与向量维度变更（已交付）

- **交付**：提交 `f80778e067ae7f88d749e9bdfcd66d917ed7882e`；[ADR 0156](../../../adr/0156-alter-modify-column.md)；冻结 `bin/mors` SHA256 `4321f37c5aa1b0acf42f31339fe8d99d6c24b69a28a018246c63454f0590e95c`。
- **实际范围**：复用 CREATE 列绑定和最终 Schema reshape，完成属性替换、既有行转换、顺序多操作、主键/索引/视图/序号重塑、自增高水位、BLOB/JSON 转换和 VECF32/VECF64 同维精度变更。受限外键持久化至 v70，保护相关 DML/DDL；Matrixflow offset178、offset212 和 DROP IVFFLAT 后 MODIFY 原形状通过真实 MySQL 探针。11 个 Rust 目标 46 通过、6 忽略、1 个既有差异显式排除，另有 ALTER 恢复测试 1 通过；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：两份官方文件仍有独立失败；完整 CHANGE、任意类型转换、临时表 ALTER、CLUSTER BY、ENUM 等未接受。ON UPDATE 的 DESC Extra 显示与固定 MO 有已登记差异。ADD/DROP FOREIGN KEY、完整 referential actions 和动态目录属于第 88 块。完整限制及逐语句比较见机器审计（历史路径 `../../compatibility/results/2026-11-20-alter-modify-column-final-audit-macos-arm64.json`）。
- **官方验收**：两份受影响文件使用同一冻结程序串行回放；MODIFY 从 474/290/0/0 变为 715/49/0/0，ALTER 从 139/85/4/0 变为 142/82/4/0，分别新增 241、3 条成功。丢失成功、原始新增错误行和无法配对新增错误行均为 0，18+18 个证据产物已复核。
- **依赖**：第 82–86 块；多操作 ALTER 基线 `cc26168da5dafac8f4b1dfa4fdc61aa64082041f`。

### 第 88 块：外键 Schema、目录与 DML 约束（已交付）

- **交付**：提交 `dd1942f61914348a90c0e12139e6fd1b54a88603`；[ADR 0157](../../../adr/0157-foreign-key-actions-and-catalogs.md)；冻结 `bin/mors` SHA256 `850b31e7bb1fdec4b58ab117bafaf8b2b4f1a226468615f892680e0283fb9f9f`。
- **实际范围**：CREATE/ALTER ADD 共用外键绑定，支持同库持久表、类型族、VARCHAR 宽度差异及 primary/unique key 非空列子集；ALTER DROP 移除命名约束。单表和多表写入统一计算 root 与 CASCADE/SET NULL 最终行集，再发布物理 diff 并维护索引。动态 `mo_foreign_keys`、KEY_COLUMN_USAGE、REFERENTIAL_CONSTRAINTS 覆盖 canonical volume/file。17 个 Rust 目标 70 通过、5 忽略，其中外键行为 6/6、恢复矩阵 16/16；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：SET DEFAULT 按固定 MO 当前分支拒绝；跨库/临时表外键、constraint characteristics 和无界/分布式级联未接受，最多处理 64 个级联事件。三份官方文件仍保留独立失败，完整限制及逐语句比较见机器审计（历史路径 `../../compatibility/results/2026-11-20-foreign-key-actions-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/build_ddl.go` 的 DDL 绑定，`pkg/sql/plan/build_dml_util.go:614-779` 的 DML 检查。
- **官方验收**：三份受影响文件使用同一冻结程序串行回放，分别新增 36、112、48 条成功；丢失成功、原始新增错误行和无法配对新增错误行均为 0，27+27 个证据产物已复核。
- **依赖**：第 82–87 块，复用 LIKE/CLONE/MODIFY 后的统一 Schema 生命周期。

### 第 89 块：显式 LIKE ... ESCAPE（已交付）

- **交付**：提交 `edd776ec0ab311b4462b84d2364cd093f0cc5932`；[ADR 0158](../../../adr/0158-like-explicit-escape.md)；冻结 `bin/mors` SHA256 `dad2237ef4e936d97ddc4a89ba12b866c14ec03a425ccf30f45eb7bd9afed990`。
- **实际范围**：LIKE/ILIKE 共用单 Unicode 标量 ESCAPE 校验和编译，覆盖参数化 pattern、转义 `%/_`、escape 自身、NULL、Unicode、非法 escape 和 Matrixflow IN/EXISTS 原形状。每语句缓存以 `(escape, pattern)` 为键；canonical AST Display 重解析避免反斜杠二次解码，原始 SQL 和 legacy view reader 不变。LIKE 集中测试 9/9，九个扩大目标 65 通过、1 个条件忽略、3 个经对照构建确认的既有子查询差异显式排除；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：参数化 ESCAPE、非 ASCII ILIKE、完整 collation 和持久视图 LIKE 未扩张；固定 MO 实测忽略显式 ESCAPE 匹配与非法值校验，本块按 Matrixflow 真实需求实现并登记有意差异。官方保留一个旧标签和五个 JSON 操作数 LIKE 失败，完整限制及子查询排除见机器审计（历史路径 `../../compatibility/results/2026-11-20-like-explicit-escape-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/parsers/tree/expr.go:306-383` 保存 Escape AST，匹配基础在 `pkg/sql/plan/function/func_builtin_regexp.go:618-657`；固定 MO 独立实例确认当前匹配器仍只识别默认反斜杠。
- **官方验收**：未改 `test/distributed/cases/function/func_like.test` 在同一冻结候选保持 42/6/0/0，成功 SQL 与完整错误块逐字保持，无新增/丢失成功或新增错误行；该文件没有直接 ESCAPE 案例，Matrixflow 参数化原形状测试提供直接验收。
- **依赖**：第 82–88 块已按序交付。

### 第 90 块：JSON_VALID 与 JSON 通配路径（已交付）

- **交付**：提交 `9bcfb7a16a1878b9fcd8195d703ac4c58d5beb78`；[ADR 0159](../../../adr/0159-json-valid-and-wildcard-paths.md)；冻结 `bin/mors` SHA256 `5f7bfbbf1a8073145e32df3cebff6aebad7fc600c2a9eff710b5ea02b59da70a`。
- **实际范围**：JSON_VALID 对内部 JSON 返回 1、文本完整解析返回 0/1、NULL 保持 NULL，绑定为 BOOL；JSON_EXTRACT 按段传播匹配集合，支持数组 `[*]`、对象 `.*`、固定下标和既有对象 `$[0]`。单匹配保持标量，多匹配包装 JSON 数组，数组越界空候选与真实 JSON null 分开；字面量路径在绑定期校验，普通执行与 PREPARE 一致拒绝非法路径。Matrixflow CASE/IN、嵌套 IF 和 `messages[*].parts` + 参数化 LIKE ESCAPE 原形状通过。集中测试 5/5，十个扩大目标 60 通过、0 失败、1 个条件忽略；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：递归 `**`、范围、`last`、多路径参数和其他提取变体继续明确拒绝；任意 SQL 类型到 JSON_VALID 的隐式转换及其他 JSON 函数未扩张。四份选定官方文件只有 `func_json_valid.test` 严格完整通过，其余三份保留独立失败；完整限制及两处共同错误块变化见机器审计（历史路径 `../../compatibility/results/2026-11-20-json-valid-wildcard-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/function/func_builtin_json.go:1226-1241` 的 JSON/文本验证和 NULL 传播；`pkg/container/bytejson/bytejson.go:342-444` 的匹配集合、空候选和单/多结果合并；`pkg/container/bytejson/path.go:25-70` 的通配路径边界。
- **官方验收**：同一冻结候选串行回放 `function/func_json_valid.test`、`function/func_json_extract.test`、`dtype/json.test` 和 `ddl/json_type.sql`，合计新增 39 条成功，丢失成功、原始新增错误行和无法配对新增错误行均为 0。JSON_VALID 从 8/26/0/0 变为 34/0/0/0；其余为 104/98/0/0、32/32/0/0、76/38/2/0，36+36 个证据产物已复核。
- **依赖**：第 82–89 块；JSON 类型与 arrow 基线 `56fd0608d1bf03ca415ea4a389fc78d161a53af4`、`f19b72362355c703bdd6d5e3628bb90a8c50d3d9`。

### 第 91 块：UNNEST 派生 JSON 行源（已交付）

- **交付**：提交 `24b39ac74c077fb95c65bb1aa98e9bd7ef2a4df5`；[ADR 0160](../../../adr/0160-unnest-json-row-source.md)；冻结 `bin/mors` SHA256 `18538cede0b81fbfdd7ce83d82a6c7a92f6a00890ab8fddc6128187d47d8b53d`。
- **实际范围**：实现 nullable 七列 UNNEST、字面量 path/outer、对象/数组直接子成员、具体路径、父 `this`、SQL/JSON NULL 和 4 MiB 有界展开；存储表/派生左源复用 APPLY，支持 CROSS APPLY、PREPARE 和 EXPLAIN。复合 JSON/JSON 使用规范化文档比较，MOI 导出原形状的父匹配与参数化 escaped LIKE 通过。集中测试 5/5，七个扩大目标 41 通过、0 失败、1 个条件忽略；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：通用 SELECT CTE lowering、多来源持久 UNNEST 视图、动态 path、OUTER APPLY、任意 lateral derived 和递归路径未扩张。官方文件保留 31 条失败及 26 处共同错误块变化，完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-unnest-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/unnest.go` 的七列绑定，`pkg/sql/colexec/table_function/unnest.go:104-224` 的行展开，及 ByteJSON 路径候选语义。
- **官方验收**：同一冻结候选串行回放未改 `function/table_func_unnest.test`，从 13/40/0/0 变为 22/31/0/0，新增成功 9，丢失成功、原始新增错误行和无法配对新增错误行均为 0；9+9 个证据产物已复核。MOI 原形状由 Rust 参数化测试直接验收。
- **依赖**：第 90 块 JSON 路径语义及第 82–89 块顺序，均保持已交付。

### 第 92 块：ROW_NUMBER 窗口函数（已交付）

- **交付**：提交 `935490f03271d37e01655d6dd47725c8e8314e2e`；[ADR 0161](../../../adr/0161-row-number-window.md)；冻结 `bin/mors` SHA256 `f7f182a6f7c5f99afbc9cad012232e7c0fecae6622a4ce136f5db25d1c17f351`。
- **实际范围**：在 WHERE/HAVING 后实现无参数 ROW_NUMBER 分区编号、共享排序方向/NULL、稳定同分、原位置写回和外层 ORDER BY/LIMIT；支持多窗口、JOIN、聚合输出、PREPARE、取消、4 MiB 状态预算及 MOI `data_share.go` 的 JSON + `command_rank=1` 原形状。集中测试 5/5，八个扩大目标 49 通过、0 失败、1 个条件忽略；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：命名窗口、frame、WHERE 窗口、RANK/DENSE_RANK/其他窗口函数和 JSON 窗口键明确拒绝。官方完整文件保留 509 failed、3 ignored、1 abnormal，基线与最终各有一次相同语义的 drop database 写事务基础设施诊断；5 处共同错误块变化及完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-row-number-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/function/list_window.go:47-63` 的无参数 INT64 绑定、`pkg/sql/colexec/aggexec/window.go:298-367` 的分区排序递增编号。
- **官方验收**：同一冻结候选串行回放未改 `window/window.sql`，从 542/524/3/1 变为 557/509/3/1，新增成功 15，丢失成功、原始新增错误行和无法配对新增错误行均为 0；9+9 个证据产物已复核。MOI 原形状由 Rust 参数化测试直接验收，未宣称整文件通过。
- **依赖**：第 90–91 块及第 82–89 块顺序均保持已交付；目标查询继续复用 JSON_VALID/JSON_EXTRACT。

### 第 93 块：`protected_databases` 全局变量与保护语义（已交付）

- **交付**：提交 `b59f7a957c39ed405d79a342446f38ef9c2abb7c`；[ADR 0162](../../../adr/0162-protected-databases.md)；冻结 `bin/mors` SHA256 `5250ee475170b66a3e7088845309be04d66ebf955bdc085967c35f38995cbce3`。
- **实际范围**：按独立 MatrixOne 4.2.6 实测实现账号级 GLOBAL 持久值、SESSION 连接快照、SHOW/SELECT 回读、原始列表保存及 trim/大小写不敏感匹配；普通角色对保护库只读，DDL/DML/DROP DATABASE 和零行写入在执行前拒绝，普通库与管理探针继续工作。覆盖 MOI 两条读改写、查重和升级回读；DROP ACCOUNT 清理，首次非空 SET 升至 v71，空赋值不升版。集中测试 4/4，十个相邻目标 33 通过、0 失败、7 个条件忽略、1 个显式排除，合计 37 个集成测试通过，故障/强杀恢复另 1/1；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：固定 MO revision 无变量定义和直接官方案例，参考语义来自独立 4.2.6 实例。官方文件保留 111 条独立失败；一个未修改的 account_directory 格式断言首次失败后显式排除，未做独立基线二进制因果实验且不计通过。完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-protected-databases-final-audit-macos-arm64.json`）。
- **参考机制**：Matrixflow 默认 `matrixone:4.2.6` 独立空实例的 GLOBAL/SESSION、账号隔离、重启和角色探针；Matrixflow `account.go:568-612`、`upgrade.go:7274-7325` 的读改写与回读，以及 `menu_workspace_users_test.go:277-330` 的写保护合同。参考容器已删除。
- **官方验收**：同一冻结候选串行回放未改 `system_variable/system_variables_new.sql`，保持 29/111/0/0，success/error 与第 92 块基线逐字一致；新增/丢失成功、原始/无法配对新增错误行和共同错误块变化均为 0，9+9 个证据产物已复核。官方无直接案例，MOI 原形状由 Rust 集成测试验收，未宣称整文件通过。
- **依赖**：第 82–92 块均保持已交付；账号基线 `2d6d22f9903b2311dd4de6a8f4d73cb034c040fc`。

### 第 94 块：保存查询结果、`last_query_id()`、`result_scan()`、`meta_scan()`（已交付）

- **交付**：提交 `7083976fc40285a76b9e19cc6e2312b60af3ede1`；[ADR 0163](../../../adr/0163-saved-query-results.md)；冻结 `bin/mors` SHA256 `78eb708d199e57edcf2b4bc306665a7059b2cce49c805b2e211609b7b59cf1d8`。
- **实际范围**：实现账号级 GLOBAL/SESSION 保存开关、大小和超时变量，管理角色 SET GLOBAL、真实语句 UUID、11 项历史、原始 Cell/Schema result_scan 和 13 列 meta_scan。独立 v1 sidecar 原子保存记录，支持回滚、重连、过期、DROP ACCOUNT/orphan 清理和格式校验；当前角色复核保存 SQL 来源及最多 64 条实际嵌套 UUID 依赖。集中测试 8/8、故障/强杀 2/2，十个相邻目标 35 通过、0 失败、3 个既有条件忽略；全目标 Clippy、构建、inventory 和静态复核通过。主库最大格式 v71、ABI 14、feature bits 31 不变。
- **保留边界**：sidecar 使用 JSON/redb，不兼容 MO objectio 文件路径；未标记 SELECT、失败语句、无列 DML 和 internal SQL 不保存。真实 Matrixflow SQL editor/worker 进程留到第 101 块，原 SQL 形状由 Rust 测试覆盖。三份官方文件保留 86、38、38 条失败，cloud 另有 1 条官方忽略；60 处共同错误块变化及完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-saved-query-results-final-audit-macos-arm64.json`）。
- **参考机制**：固定 MO `pkg/frontend/query_result.go`、`mysql_cmd_executor.go` 的 query ID、保存与过期机制，以及 `pkg/sql/plan/result_scan.go`、`meta_scan.go` 的读取语义。
- **官方验收**：同一冻结候选串行回放三份未改官方文件，分别从 28/100/0/0、95/101/0/0、91/94/1/0 变为 42/86/0/0、158/38/0/0、147/38/1/0；合计新增成功 133，丢失成功、原始/无法配对新增错误行和错误迁移均为 0，27+27 个证据产物已复核。runner/tester exit 均为 1，未宣称整文件通过。
- **依赖**：第 82–93 块均保持已交付。

### 第 95 块：MOI 身份、隐藏列和关系统计目录函数（已交付）

- **交付**：提交 `b37785a3ee43e8de67e5293cb5b77bbc200ab279`；[ADR 0164](../../../adr/0164-moi-identity-and-relation-statistics.md)；冻结 `bin/mors` SHA256 `0d74c3207eadc15175af0f335f2838e9dbd18cb5f8e41870dae707fe2fba4672`。
- **实际范围**：实现 `current_account_id()` 和 mo_user/mo_role/mo_account 稳定 ID；内建身份使用 MO 保留 ID，普通用户/角色复用持久 ID 加 2 的无损目录映射。mo_columns.att_is_hidden 从当前 Schema 派生，rel_createsql 与 SHOW CREATE 共用 DDL renderer 并回读当前事务定义。mo_table_rows/mo_table_size 在当前租户、同一事务 View 上完整扫描，覆盖多租户同库表名、空表、NULL、未提交写入和 ROLLBACK。八个 Rust 目标 37 通过、0 失败、3 个条件忽略、1 个显式排除；全目标 Clippy、构建、inventory 和静态复核通过。主库最大格式 v71、ABI 14、feature bits 31 不变。
- **保留边界**：mo_table_size 统计 redb 行值字节，不等同 MO 对象存储估算或磁盘占用；完整身份目录和授权目录另列后续块。未修改的 account_directory 格式断言单列排除且不计通过。选定官方文件没有新函数和字段的直接案例，MOI 原形状由 Rust 集成测试验收。真实 Matrixflow 进程留到第 101 块，完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-moi-identity-relation-statistics-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/function/func_builtin.go:1324`、`pkg/sql/plan/function/func_mo.go:133,150` 附近目录函数；目录字段 owner 参考 `pkg/frontend/authenticate.go:1281-1340` 和固定 MO catalog 定义。
- **官方验收**：同一冻结候选串行回放未改 `metadata/information_schema.sql` 与 `metadata/information_schema_statistics.sql`，success/error 均与第 94 块基线逐字一致，新增/丢失成功、新增错误行和共同错误块变化均为 0。statistics 保持 32/0/0/0 严格完整通过；information_schema tester 为 2/0/0/0、exit 0，但基线与候选均保留相同 drop database 权限清理诊断，runner exit 1、状态 blocked，因此 `selected_official_files_accepted=false`。18+18 个证据产物已复核。
- **依赖**：第 82–94 块；目录基础 `13bfbd8dd6194fefc2a462e292a97aa63b8833aa`、`c86be4b7987f31900a8a07ef210b8c7a3dcdc0a0`。

### 第 96 块：授权目录动态 readback（已交付）

- **交付**：提交 `3fc53421765d1f1a74d42f5c63e1088456a268b4`；[ADR 0165](../../../adr/0165-privilege-catalog-readback.md)；冻结 `bin/mors` SHA256 `949c483820dc2ed49c441298fb6bd6bd257ee41cdf6cf02f62d3a8fc3ca71371`。
- **实际范围**：`mo_user_grant/mo_role_grant/mo_role_privs` 在同一事务 `View` 中动态投影既有身份、membership/options、继承和授权事实，使用稳定外部身份 ID、真实 database/Schema `obj_id` 和 MO 权限层级，覆盖撤权、对象/角色删除和损坏 fail-closed。格式 v72 在 ownership marker 保存物理 creator，`mo_database/mo_tables.owner` 映射外部 role ID；无 principal 管理会话保持 NULL owner。13 个 Rust 目标 61 通过、0 失败、7 个条件忽略、1 个显式排除，其中授权目录集中测试 6/6；全目标 Clippy、构建、cargo check、inventory 和静态复核通过。ABI 14、feature bits 31 不变。
- **保留边界**：无持久事实的 creator 用户、授权时间和操作者字段保持 NULL；REFERENCE、INDEX 和 SHOW TABLES grant option 留到第 97 块，真实 Matrixflow 进程留到第 101 块。两个官方文件分别保留 48、5 条失败，首份四个共同错误块仍与官方预期不同，未宣称整文件通过；既有 account_directory 格式断言继续单列排除且不计通过。完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-privilege-catalog-readback-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/frontend/authenticate.go:1281-1340` 的权限目录读写及固定 MO `mo_user_grant/mo_role_grant/mo_role_privs` schema；复用 mo-rust `engine/roles.rs` 的现有存储，不另建第二份授权真相。
- **官方验收**：同一冻结候选串行回放未改 `zz_accesscontrol/grant_privs_role.sql` 与 `tenant/privilege/create_user_default_role.sql`，分别从 162/64/0/0 变为 178/48/0/0、保持 122/5/0/0；新增成功 16，丢失成功、原始/无法配对新增错误行和错误迁移均为 0，18+18 个证据产物已复核。两份 tester/runner exit 均为 1，无 strict complete scope；Matrixflow 权限协调、IAM 和 owner JOIN 原查询由 Rust 集中测试验收。
- **依赖**：第 95 块的稳定身份/对象 ID 和第 82–94 块顺序均保持已交付。

### 第 97 块：REFERENCE、INDEX 与 SHOW TABLES grant option（已交付）

- **交付**：提交 `4b7ec7dd344fe7607dfac81594191b94442cf9a2`；[ADR 0166](../../../adr/0166-extended-grant-options.md)；冻结 `bin/mors` SHA256 `98b910c013d356a3a090409bb02e25263a0b94ae79c6633aa3927b981a4518ca`。
- **实际范围**：表级 REFERENCE、INDEX 与 SHOW TABLES grant option 共用现有授撤权、继承和动态目录事实，支持 Matrixflow 原组合授权、转授、重复授权去 option、非级联撤权、重开及对象/角色/账号清理。INDEX 直接/继承授权可执行 CREATE/DROP INDEX，SHOW TABLES option 可转授真实目录可见性。格式 v73 保存扩展表权限和 SHOW TABLES option，普通 SHOW TABLES 授权不升版；旧格式新位、未知位和孤儿 option fail-closed，真实 v72 reader 拒绝 v73。24 个 Rust 目标 103 通过、0 失败、13 个条件忽略、1 个显式排除，old-reader 另 1/1；全目标 Clippy、构建、inventory 和静态复核通过。ABI 14、feature bits 31 不变。
- **保留边界**：REFERENCE 只交付授权、转授、撤权、继承和目录事实，固定 MO 当前没有独立执行分派。真实 Matrixflow 进程留到第 101 块；grant_privs_role 保留 44 条失败，未宣称整文件通过；既有 account_directory 格式断言继续单列排除且不计通过。完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-extended-grant-options-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/frontend/authenticate.go` 的 privilege 定义、对象级校验和 grant option 持久化；mo-rust 复用 `table_privileges.rs`、`database_privileges.rs` 现有位边界，并补齐普通角色 REFERENCE/INDEX 转授预检。
- **官方验收**：同一冻结候选串行回放未改 `zz_accesscontrol/grant_privs_role.sql` 与 `dml/show/show6.sql`，前者从 178/48/0/0 变为 182/44/0/0，恰好新增第 187、189、192、222 行成功；后者保持 5/0/0/0 严格完整通过且 success/error 逐字一致。丢失成功、原始/无法配对新增错误行、错误迁移和共同错误块变化均为 0，18+18 个证据产物已复核。前者 tester/runner exit 为 1，后者均为 0；Matrixflow 原授权形状由 Rust 集中测试验收。
- **依赖**：第 96 块授权目录和第 82–95 块顺序均保持已交付。

### 第 98 块：ALTER ROLE 行列规则与 remap hint（已交付）

- **交付**：提交 `11858a6a6e766512b3c8f5fd838aef9b344ec098`；[ADR 0167](../../../adr/0167-role-rewrite-rules.md)；冻结 `bin/mors` SHA256 `bea3290ea132ffe12a95b15b513fa79f308d7f02a1003d3ddf5c8280f9355831`。
- **实际范围**：实现 `ALTER ROLE ... ADD/DROP RULE ... ON TABLE ...`、`SHOW RULES`、动态 `mo_role_rule` 和 session-only `enable_remap_hint`。格式 v74 持久化 SELECT-like 规则和秒级授权时间；rewrite 按 primary、直接 secondary 和 BFS 继承角色收集规则，直接和每层继承按 `(granted_time, role_id)` 排序，普通授权与 SET ROLE 保持原顺序。兼容投影使用 `UNION DISTINCT`，其他形状由后规则生效；ADD 覆盖、DROP 清空、撤权、对象/账号删除和故障恢复共用现有事务 owner。28 个 Rust 目标 117 通过、0 失败、15 个条件忽略、1 个显式排除，真实 v73 old-reader 另 1/1，故障/强杀恢复另 1/1；全目标 Clippy、构建、inventory 和静态复核通过。
- **保留边界**：只改写普通 SELECT 表源，DML/DDL 和带 table hints、partitions、table arguments、version、ordinality 或 JSON path 的表源不扩张；规则扫描限每租户 4096 条。真实 Matrixflow 进程留到第 101 块，既有 account_directory 格式断言继续单列排除且不计通过。完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-role-rewrite-rules-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/frontend/rewrite_rule.go:76-80,121,609,671`、`pkg/frontend/types.go:1458-1459`、`pkg/frontend/variables.go:3571-3576`。
- **官方验收**：同一冻结候选串行回放未改 `test/distributed/cases/zz_accesscontrol/role_rule.sql`，从 **94/42/0/0** 变为 **136/0/0/0** 严格完整通过，tester/runner exit 均为 0；新增成功 42，丢失成功、原始及无法配对新增错误行、错误迁移和共同错误块变化均为 0，9+9 个证据产物已复核。Matrixflow 原 DDL、探针和实际行/列结果由 Rust 集中测试验收。
- **依赖**：第 95–97 块的身份、规则目录与授权语义，均保持已交付。

### 第 99 块：S3 Parquet `LOAD DATA URL`（已交付）

- **交付**：提交 `0323f1629175c32735b753eb5baf12e48004b5aa`；[ADR 0168](../../../adr/0168-parquet-load-data.md)；冻结 `bin/mors` SHA256 `6aa36bc508d29c00cd1f075cf49ae016d4aee332d5959ff9ec02220f72d6465e`。
- **实际范围**：专用有界 parser 接受 MOI 多行双引号 S3OPTION、反引号两段表名和 `PARALLEL 'TRUE';`，本地 Parquet option map 与 S3 共用记录转换和原子 INSERT 写事务。授权、ownership、protected_databases 和系统/临时表检查先于 I/O，PREPARE 无文件或网络请求。S3 使用静态凭证、path-style、HEAD/ETag 条件 range GET、禁用重试、5 秒连接与 30 秒请求总超时，10ms 轮询取消；输入、转换行和写集保持 16 MiB，100,000 行、schema 深度/节点和既有 64 列预算不变。覆盖类型/NULL/nested JSON、事务回滚、重复键原子性和脱敏。16 个 Rust 目标 81 通过、0 失败、6 个条件忽略、2 个显式排除，最终原形状 focused 2/2；全目标 Clippy、构建、inventory 和静态复核通过。格式 v74、ABI 14、feature bits 31 不变。
- **保留边界**：单文件 Parquet 之外的 LOAD 来源、独立 STAGE、多文件和其他修饰符未扩张；Parquet page 解压不提供完整压缩炸弹隔离，S3 使用 loopback 兼容服务。两条 time_columns 旧格式断言单列排除且不计通过。官方文件保留 46、180 条失败及后者 2 条官方忽略，共同错误块变化 128 处，完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-parquet-load-data-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/sql/plan/build_load.go:218-262,500-562`、`pkg/fileservice/` 的 S3/file service 抽象。
- **官方验收**：同一冻结候选串行回放两份未改官方文件；Parquet 从 **87/101/0/0** 变为 **142/46/0/0**，新增成功 **55**，通用 LOAD 保持 **183/180/2/0**。丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，两份 tester/runner exit 均为 **1**，18+18 个证据产物已复核；`parquet.go:101-113` 原形状由 Rust 测试直接验收。
- **依赖**：第 82–98 块均保持已交付；新增五个锁定直接依赖，266 个解析包完成许可证、预算、取消和权限隔离复核。

### 第 100 块：Publication / Subscription 与动态目录（已交付）

- **交付**：提交 `76b85831674708646e950da82f570f6803b7d616`；[ADR 0169](../../../adr/0169-publication-subscription.md)；冻结 `bin/mors` SHA256 `ec2e7ba080387df33fcd122cd32d38cc435d92b021bdb2fc2784a407021f4157`。
- **实际范围**：格式 v75 在同一事务保存发布定义和实际订阅，支持 CREATE/ALTER/DROP PUBLICATION、CREATE DATABASE FROM PUBLICATION、固定 8/9 列 SHOW、动态 13/12 列 mo_pubs/mo_subs 和状态 0/1/2。订阅库保留本地数据库身份，schema、表清单、行、普通/IVFFLAT 索引、视图定义和 CLONE 实时读取发布者快照；订阅写入在 mutation/I/O 前拒绝，动态 mo_tables/mo_columns 与 information_schema 合并有效关系。25 个 Rust 目标 124 通过、0 失败、11 个条件忽略、1 个显式排除，故障/强杀恢复另 1/1；全目标 Clippy、构建、inventory 和静态复核通过。ABI 14、feature bits 31、64 列和 16 MiB 扫描/写集预算不变。
- **保留边界**：完整 MO 发布订阅语法、分布式对象复制和全部官方结果差异未接受；真实 Matrixflow 进程留到第 101 块。五份官方文件保留 1、98、12、1、64 条失败，97 处共同错误块变化完整留档，未宣称整文件通过；既有 account_directory 格式断言继续单列排除且不计通过。完整限制见机器审计（历史路径 `../../compatibility/results/2026-11-20-publication-subscription-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：`pkg/frontend/publication_subscription.go:227,429,639,2728` 附近的 DDL、回读和订阅执行；固定 MO catalog 的 pub/sub schema。
- **官方验收**：同一冻结候选串行回放五份未改官方文件，pub_sub、pub_sub2、pub_sub3、pub_sub4、publish_subscribe 分别从 **17/20/0/0、153/201/0/0、36/35/0/0、5/4/0/0、62/193/0/0** 变为 **36/1/0/0、256/98/0/0、59/12/0/0、8/1/0/0、191/64/0/0**；合计新增成功 **277**，丢失成功、原始/无法配对新增错误行和错误迁移均为 **0**，45+45 个证据产物已复核。五份 tester/runner exit 均为 **1**，`selected_official_files_accepted=false`；Matrixflow `data_share.go:573-584,698-725,755-794` 原 SHOW、DDL 和目录查询形状由 Rust 集中测试验收。
- **依赖**：第 82–99 块均保持已交付。

### 第 101 块：fresh schema、真实 MOI 启动与租户链路验收（已交付）

- **交付**：提交 `bc7f5088a610c0d686fe194f476d79866d7b1823`；[汇集回归与限制](../../../mo-regression.md#2026-11-21-fresh-moi-启动租户链路与第-82100-块汇集回放)；冻结 `bin/mors` SHA256 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d`。
- **实际范围**：未修改 Matrixflow revision `86f6cd7fb2bc43a013d68dffa196378ca0309980` 的独立源码、生成资产和新编译测试二进制，在 READ COMMITTED、全新空数据和隔离端口 16101 上完成 focused `TestFeatureSuiteWorkspaceLifecycleUsesProductSDK`，覆盖 fresh system/tenant schema、seed、系统资源、账号/用户/默认角色及运行时停止。8 次重连及重启目录均为 3 accounts、1 user、2 roles、2 user grants、35 role privileges；未修改生产 work-item repository 的 100 条批量、207315 字节单条写入和读回通过。共同机制补齐协议分包、字符集初始化、权限列表、角色成员、目录字段、发布订阅分派、布尔链、ODKU、索引提示及 JSON 等值等缺口；完整 `make check` 和 `make inventory` 均 exit 0，库存为 469 个代码文件、151315 物理行。最高存储格式 v77，ABI 14、feature bits 31 和既有资源预算边界保持登记。
- **保留边界**：接受范围仅为 focused SDK/workspace 生命周期；日志保留 `scope_full=false`、`native_complete=false`、`product_complete=false`、`native_run_passed=false`。`selected_official_files_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。最终官方结果保留 2221 failed、30 ignored、1 abnormal 和两处与基线一致的清理诊断；完整 Matrixflow 产品套件、1009、make experiments、真实断电和满盘恢复未运行。官方 case/result/resources/comparator 与 Matrixflow 源码未改，tester 仅保留既有 `RSMetaData.equals` null/列数防护，补丁与冻结 `tester-pj.patch` 逐字一致。完整限制见最终机器审计（历史路径 `../../compatibility/results/2026-11-21-fresh-moi-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：本块是集成 gate，无新的 MO 执行算法；语义仍引用第 82–100 块 owner。Matrixflow 入口固定为 `moi/pkg/dao/upgrade/registry.go:331-364`、`moi/pkg/components/upgrade/bootstrap.go:40-70`。
- **官方验收**：同一冻结候选串行回放第 82–100 块及 `comment/comment.sql` 共 **47 份**未改官方文件，成功从 **5500** 增至 **5584**，新增成功 **84**，丢失成功、原始及无法配对新增错误行、错误迁移均为 **0**，共同错误块变化 **95** 处。7 份严格完整通过，其余 40 份 runner exit 1；其中 `metadata/information_schema.sql` tester exit 0，清理权限诊断使 runner exit 1。423 个最终及 423 个有效基线证据产物全部复核，`metadata_compared=true`，逐语句结果见机器报告（历史路径 `../../compatibility/results/2026-11-21-fresh-moi-official-macos-arm64.json`）。
- **依赖**：第 82–100 块全部交付。

### 第 102 块：可替换容器镜像与非 6001 Compose（已交付）

- **交付**：提交 `c5dc27440fb3c29ded95e6e7cef8c0ee52d695d7`；[ADR 0170](../../../adr/0170-container-replacement-listener.md)与[容器替换说明](../../../container-replacement.md)。最终镜像 `mors:stage102-c5dc274` 的 Linux arm64 二进制 SHA256 为 `8829dd95b61ec7a4c184a587c3c2a943bb10a253e61647db68be16fa44a37f66`；宿主冻结 `bin/mors` SHA256 为 `bdb0165bbed5f59ed7479548ce6bd6f9abff00992ed818d2c9beff61675ff93b`。
- **实际范围**：固定 Go 1.25.7、Rust 1.97.1 多阶段镜像以 UID/GID 10001 运行；真实 `mors ping` 认证健康检查和显式 `--allow-non-loopback` 保留默认 loopback 安全边界并强制认证。独立 Compose 默认 `mors-mo`、`mors-mo-data`、`mors-moi`、`127.0.0.1:16001` 和 READ COMMITTED；Matrixflow override 复用 `mo` 网络身份。fresh 空卷、双向认证、错误密码拒绝、DDL/DML、8 次重连、重启读回、独立卷挂载、focused fresh MOI 和 override 九项断言均通过；完整 `make check`、`make inventory` exit 0，库存为 469 个代码文件、151419 物理行。两个并行 MO 容器 running/StartedAt 不变，本块合成资源及独立 Colima 隧道已清理。
- **保留边界**：接受范围是容器打包、非 6001 并排运行、配置 override 和 focused MOI 生命周期。完整 Matrixflow 产品套件、1009、make experiments、真实断电、满盘恢复及第 103 块未运行；`selected_official_files_accepted=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`。首次容器验收的 Colima 宿主 2003、首次 override 断言误查网络键及初次回放后未跟踪 `.worktrees/` 均保留真实 exit 1；最终容器与断言 rerun 通过，tracked-only 后续核对 exit 0，`.worktrees/` 来源为 Unverified 且现场保留。window 相对第 101 块新增 181 条成功的因果为 Unverified，不归因于部署提交。完整限制见最终机器审计（历史路径 `../../compatibility/results/2026-11-21-container-replacement-final-audit-macos-arm64.json`）。
- **可复用 MO 机制**：部署块无 MO 内核算法；参考 `optools/matrixflow/docker-compose.yaml:16-20` 的覆盖入口，文件归 mo-rust 所有，Matrixflow compose 和 `matrixflow-mo` 未修改或启停。
- **官方验收**：部署行为没有直接 MO 官方 SQL 文件，直接覆盖保持**未知/待查**。同一宿主冻结候选串行回放第 101 块的 47 份未改官方文件，最终 **5765 success、2041 failed、30 ignored、0 abnormal**；相对原始基线新增成功 265，相对第 101 块新增成功 181。两组丢失成功、原始及无法配对新增错误行、错误迁移均为 0，共同错误块分别变化 144、86 处。7 份严格完整通过，40 份 runner exit 1，其中 39 份 tester exit 1；最终、原始基线及第 101 块各 423 个证据产物全部复核。逐语句结果见机器报告（历史路径 `../../compatibility/results/2026-11-21-container-replacement-official-macos-arm64.json`）。
- **依赖**：第 101 块已交付；本块镜像内容对应上述产品提交和二进制哈希。第 103 块仍需独立完成同机同载评价。

### 第 103 块：同机同负载能力与性能对比框架（c3 已复验，门槛未通过）

- **历史基线**：产品提交 `8420c9836b694fdbd1959e288b9ee48d1bb5c981`；[ADR 0171](../../../adr/0171-same-host-comparison.md)与[冻结对比结果](../../../same-host-comparison.md#6-历史冻结基线8420c98未通过功能门槛)。最终镜像 `mors:stage103-8420c98` 的 Linux arm64 二进制 SHA256 为 `8829dd95b61ec7a4c184a587c3c2a943bb10a253e61647db68be16fa44a37f66`，实际比较器 SHA256 为 `8f0dedfc555563028ab17f86c8307e4788c30e9a78d7c5bc23d51f902e2564d8`。
- **实际范围**：双方使用独立空容器/卷、动态 loopback 非 6001 端口、2 CPU、4 GiB memory、8 GiB memory-swap 和统一 READ COMMITTED 客户端。20 个能力场景覆盖第 82–101 块代表形状，14 份固定输入包含 16 行 MOI 数据、三行 Parquet 和官方 TPCH 小数据集。1071 组配对比较为 `match=1035`、`metadata_mismatch=25`、`row_mismatch=4`、`rust_error=2`、`different_errors=2`、`mo_error=2`、`same_error=1`；所有差异保留原始行值、元数据和错误。
- **性能与资源**：五个查询均通过双方行值及列名 preflight，无跳过。`warmup=2`、`repeat=3`、每 worker 100 次、并发 1/4 形成 15000 次正式操作和 60 个批次，错误为 0、时延均为正。三个 MOI 小查询的 Rust 中位时延较低；TPCH q1/q6 的 Rust 中位时延为 MO 的 **43.01–63.51 倍**。最高 `memory.peak` 为 MO 1,127,612,416 bytes、Rust 28,536,832 bytes；在线存储和 CPU 采样口径及完整表格见对比说明。结果不支持通用 Rust 优势或独立 Go 性能归因。
- **官方验收**：双方均回放未改完整 `benchmark/tpch` scope。MO 为 `1305/1305`、wrapper/tester exit 0/0，`01_create_table.sql`、`10_select_count.sql`、q1、q6 全严格通过；Rust 为 `917 success/388 failed`、exit 1/1，DDL `11/11` 和计数 `8/8` 通过，q1/q6 各 `0/2`。前置 snapshot/restore 未实现导致后续 `unknown database tpch`，独立比较器重载后 q1/q6 原始行值和列名一致；该性能资格不改变官方严格失败。
- **保留边界**：MO quickstart checksum-free DISK-V2 与 Rust redb `Durability::Immediate` 不等价，镜像 commit 与固定 MO 源码完整对应关系为 **Unverified**。`selected_official_files_accepted_for_rust=false`、`full_matrixflow_product_accepted=false`、`user_development_replacement_line_complete=false`、`general_rust_performance_advantage_demonstrated=false`、`equivalent_durability_demonstrated=false`。完整 Matrixflow 产品套件、1009、make experiments、真实断电、满盘、生产规模和分布式场景未验收；未修改官方 case/result/tester/comparator，既有 tester 补丁保持原样。详见最终机器审计（历史路径 `../../compatibility/results/2026-11-21-same-host-comparison-final-audit-macos-arm64.json`）。
- **c3 差异复验**：镜像 `mors:stage103-correction-c3`、Linux arm64 `mors` SHA256 `36f291c30a85c3154f05a5a8a07dac2759a361cd93e9a77ab3fc01004c5f3be4`。统一重放 exit 0，28 项由基线转为 match，最终保留 `2 row_mismatch / 1 rust_error / 2 mo_error / 3 same_error`；1063 个 match 是语句配对数，不是独立能力数。详见[纠偏候选 c3](../../../same-host-comparison.md#8-纠偏候选-c3)。
- **c3 官方复验**：MO `1305/1305`，Rust `1254/1305`、51 failed；四份选定文件双方严格通过，snapshot 前置 `162/162`、cleanup snapshot `73/73`。剩余失败按 17 个独立直接失败、17 个 query-cache 同形失败和 17 个结果读取连带失败登记，缺库/缺表连锁已消失。
- **c3 现成负载**：MO 完成 mysqlslap smoke→tier3，Rust 在 smoke setup 的 `CREATE SCHEMA` 返回 1235，OLTP 不形成性能对照。SF0.05 TPC-H 仅 q1/q6 通过 preflight；q1 因一次 `query interrupted` 取消资格，q6 三次完全一致且 Rust 中位时延为 MO 的 430.87 倍。原始结果见 `target/stage103-correction/benchmark/benchmark-summary-c3.json`。
- **当前边界**：本轮完整 `make check` 按安排取消，`make inventory` exit 0、478 个代码文件。快照专门 crash/fault-injection/format 测试未运行；功能门槛和通用性能门槛仍未通过，等待协调方独立核验，不据 `compare_exit=0` 或 match 数判定功能对齐。

## 5. 执行顺序记录

以下保留历史实施顺序。完整 Matrixflow 产品套件、真实功能门槛和开发替换达标线仍未完成；保留差异和性能回退必须按原始结果验收。

```text
82 LIKE Schema/索引
→ 83 参数化 FULLTEXT
→ 84 IVFFLAT
→ 85 事务访问模式
→ 86 CLONE
→ 87 MODIFY COLUMN
→ 88 外键
→ 89 LIKE ESCAPE
→ 90 JSON_VALID/通配路径
→ 91 UNNEST
→ 92 ROW_NUMBER
→ 93 protected_databases
→ 94 保存查询结果
→ 95 身份/隐藏列/关系统计目录
→ 96 授权目录 readback
→ 97 剩余授权形状
→ 98 行列规则/remap hint
→ 99 S3 Parquet LOAD
→ 100 Publication/Subscription
→ 101 fresh MOI 启动与租户链路
→ 102 非 6001 镜像/Compose
→ 103 同机同负载对比框架
```

## 6. 明确的未知项与放行限制

- **未知/待查**：Matrixflow 默认 `matrixone:4.2.6` 与固定 MO revision 的完整语义差异。
- 第 85 块已确认固定 MO 的 READ ONLY 语法在独立参考实例中不执行只读约束；Rust 的严格只读是已登记的 Matrixflow 需求差异。
- **未知/待查**：`protected_databases` 在固定 MO revision 中的版本来源和直接官方案例；第 93 块已用独立 4.2.6 实例确认参考语义并交付 Matrixflow 所需保护，不再把固定 MO 中不存在的 owner 写成事实。
- **未知/待查**：参数化 MATCH、START TRANSACTION READ ONLY、三个目录函数、部署行为的单一官方直接案例；均需 mo-rust/MOI 原形状补测。
- **未知/待查**：SQL editor 和通用 pipeline 的任意用户输入全集；本达标线不声称完整 MO SQL 替代。
- **已测量但不可外推**：历史小数据 TPCH q1/q6 的 Rust 中位时延为 MO 的 43.01–63.51 倍；c3 SF0.05 q6 在三次结果完全一致时为 430.87 倍，q1 正式重复有错误而不具备性能资格。生产规模、长时、冷缓存、分布式和同持久性保证下的性能仍为 **Unverified**。
- 当前没有生产证据支撑新增 HNSW、独立 STAGE、MO SNAPSHOT、SAVEPOINT、TLS 或实际多语句块。这里只记录本次检索边界，不把它们声明为永久不需要。
- 任一中间块失败时保留未提交工作和真实失败报告，不丢弃成果、不降低验收；只有当前块验证、提交并推送成功后才进入下一块。
