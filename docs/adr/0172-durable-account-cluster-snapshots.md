# ADR 0172：账号、集群与表的持久关系快照

- 日期：2026-11-21；2026-11-22 补充恢复范围；2026-11-23 补充租户权限与账户恢复
- 状态：已决定（四份官方恢复文件已在本地 v5 候选完整通过，独立核验待执行）
- 范围：官方 TPCH 与快照恢复前置所需的 `CREATE/DROP/SHOW SNAPSHOTS`、单表 `{snapshot=...}` 读取、`RESTORE DATABASE/TABLE`、账号拓扑不变时的 `RESTORE CLUSTER`，以及 account 快照对既有账户的原地或跨账户 `RESTORE ACCOUNT`

## 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/frontend/snapshot.go` 中用一致时间戳保留库表目录和行版本，并只允许系统账号创建集群快照。官方 `benchmark/tpch/02_LOAD/11_select_count_snapshot.sql` 在删表、删库后重复读取 account/cluster 快照并两次恢复 `sys.tpch`；此前 Rust 缺少该前置机制，后续缺库、缺表是连带失败。

Rust 已有单写事务、`Durability::Immediate`、统一对象 ID、Schema/行/索引克隆及自增序号 owner。快照必须保留独立目录和行，不能只记录名称或依赖已经删除的源对象。

## 决策

`CREATE SNAPSHOT name FOR ACCOUNT sys`、`FOR TABLE database table` 与 `FOR CLUSTER` 在现有主库写事务中复制明确用户持久表。副本使用保留内部 tenant，复用现有 `CATALOG`、`ROWS`、`DATABASES`、对象 ID 和索引表；独立 `snapshots_v1` 元数据记录名称、范围、owner、创建时间、表级目标以及原库到内部库的映射。内部 tenant 不写入 `TENANTS`，普通账号与目录查询不能枚举副本；`mo_database`、`mo_tables`、`mo_columns`、`mo_indexes` 和 information schema 的所有全量物理目录投影统一跳过该命名空间。

每份副本和每次恢复都分配新的 database/relation/index/IVFFLAT/sequence 身份，复用有界行、普通索引和 IVFFLAT 克隆。数据库恢复通过现有 DROP/CREATE DATABASE 清理与授权元数据 owner 替换目标库；表恢复只 DROP/CREATE 目标表，目标库不存在时先创建。集群恢复先校验快照后的账号 tenant 集合未变化，再在每个既有 tenant 内删除非内建用户库并从快照重建；`default` 与虚拟系统库不按普通用户库删除。实际删除的数据库继续推进对应 tenant 的临时库代际，避免恢复后引用旧对象。快照本身保留，允许重复读取和恢复。主库目录、行、索引及快照元数据在同一 redb 事务提交或回滚。序号 sidecar 继续自治提交，失败可留下不可达序号对象且 ID 不复用，不宣称两个文件组成原子备份。

新快照元数据最初由格式 v78 门控；租户 owner、非系统 account 名称和既有账户恢复语义由 v79 门控，创建新快照时在同一写事务升级格式。v78 的系统快照与更早记录的 serde 默认字段继续读取；v79 数据会让旧二进制在统一版本检查处明确拒绝。副本 Schema 沿用原格式；打开数据库时校验快照名称、映射、ID 唯一性、高水位、时间戳、owner/scope 组合和表级目标。该机制是完整物理副本，不宣称 MVCC 保留/GC、PITR、跨实例备份或低成本 Data Branch。

快照 DDL 与 `SHOW SNAPSHOTS` 复用 MO `doCheckRole` 的角色边界：系统 tenant 需要 `moadmin`，普通 tenant 需要 `accountadmin`。普通 tenant 只能创建、读取、删除和恢复自己账户的 account/table 快照，只有系统 tenant 可以创建或恢复 cluster 快照及为其他账户创建 account 快照。系统账户不能用其他账户的 account 快照执行 `RESTORE DATABASE/TABLE`；表级恢复始终在快照所属账户内发生。

`RESTORE ACCOUNT source{snapshot=...}` 接受与 source 匹配的 account 快照。普通账户只能原地恢复自己；系统 `moadmin` 可以原地恢复既有账户，或用 `TO ACCOUNT target` 将源账户用户库复制到另一个既有账户。恢复以源记录中的 owner tenant 和库映射为读取边界，以目标账户当前 tenant 为写入边界：先删除目标账户的全部非内建用户库，再从源快照重建，保留目标账户认证、用户和角色目录。跨账户恢复保留源账户数据，所有恢复对象继续分配新身份，并按目标 tenant 发布实际删除库的临时库代际。账户记录没有认证与角色目录副本，因此目标账户必须已经存在；本阶段不伪造已删除账户的认证记录，也不把 cluster 快照扩展为账户恢复输入。

快照读取仅接受一个持久表来源：先按原库表做系统目录与角色 SELECT 鉴权，再绑定当前事务中的内部副本。删表、删库不改变已保存副本。`RESTORE TABLE` 接受匹配的 table 快照或本账户 account 快照；`RESTORE CLUSTER` 只接受 cluster 快照。账号在快照后新增或删除时明确拒绝集群恢复，因为当前记录没有账号认证和角色目录副本，不能伪造完整账号拓扑恢复。

存储视图、外键、订阅库、临时表、JOIN、子查询、derived/CTE、混合实时与快照来源、快照 DML/CTAS/CREATE VIEW、database-scoped 快照、已删除账户恢复、cluster 快照的 account restore 和账号拓扑变化的 cluster restore 明确拒绝。后续扩展必须另行处理依赖闭包、权限和一致点。

## 验证结果与边界

2026-11-22 的冻结候选 `72a0f4fa33da494bce2ea91f5472e0ef04827682bdb24940ef5d93c0e6a41936` 在固定 MO/tester 和 READ COMMITTED 下完整回放未修改的官方 `restore_cluster_simple.sql`，runner/tester exit 0/0，报告 **420/420**，failed/ignored/abnormal、未报告、未执行和基础设施诊断均为 0。`relation_snapshots` 五测覆盖 account/table/cluster 创建与读取、表恢复保留兄弟表、缺表/缺库恢复、跨租户同名库恢复、显式事务、自增分配块、目录隔离及重开；该目标 5/5，通过 tenant、保护库、发布订阅、ownership、角色继承、PREPARE 和事务快照的七个相邻目标另有 31 通过、4 个既有条件忽略。

真实 PyMySQL 探针在同一冻结二进制上完成 30 个记录步骤：创建表级和集群快照、读取表级历史、恢复目标表并保留兄弟表、自增继续分配，然后正常停止进程并用同一数据目录启动新进程。重启后的系统目录、information schema、在线行、新连接及 table/cluster 快照读取均通过，两个服务进程均 exit 0。证据及复现命令见 `compatibility/results/2026-11-22-snapshot-restore-final-audit-macos-arm64.json`。

此前 c3 的两项集中集成测试覆盖 account/cluster 创建、删表删库后的读取、两次恢复、源与恢复库写入隔离、重复快照名、快照删除、普通目录隐藏、显式事务回滚、重开、独立对象身份、不支持的来源与权限拒绝。相同冻结镜像回放未修改的官方 TPCH：snapshot 前置文件 `162/162`、cleanup snapshot `73/73` 严格通过，完整 scope 的缺库/缺表连锁已消失；其余 51 项查询及 query-cache 失败仍保留，与本快照前置范围分开登记。

2026-11-23 承接的独立核验确认冻结提交 `412d2d2f50617f88a69316de551fe61234e6badb` 的官方集群恢复保持 **420/420**，完整官方表级恢复为 **170/207、37 failed**。完整 `report.txt`、`error.txt`、`first-mismatches.json`、`summary.json` 与 `tester.log` 位于 `target/mo-regression/stage104-restore-table-indep-20261122-2236`；失败共同根因是租户角色边界、account 快照 owner 解析和 `RESTORE ACCOUNT` 缺失，后续数据差异为这些失败的连带结果。本地 v5 冻结候选 `23e132b5c7945f4bc5606f7266d3a1d74626f4036f1b2ac79210885c03dccfbc` 已在同一 MO/tester 与 READ COMMITTED 下完整通过未修改的官方表级 **207/207**、账户级 **457/457**、数据库级 **213/213** 和集群级 **420/420** 文件，四份 tester/runner exit 均为 0/0，所有失败、忽略、异常、超时及基础设施诊断均为 0。真实服务 34 步探针另覆盖恢复后与重启后的系统目录、历史读取、主键和唯一键点查，两次服务 exit 0。证据及复现命令见 `compatibility/results/2026-11-23-snapshot-restore-followup-final-audit-macos-arm64.json`。这些是本地候选结果，独立核验尚未执行；内核全目标 `cargo check` 通过，inventory、全 workspace Clippy、Go race 的未通过项及完整 workspace 测试的 `_dyld_start` 环境停滞保留在审计中，不记聚合 `make check` 或 workspace 全量测试通过。

此前结果只接受已记录的系统 SQL 功能与正常重开范围。本轮仍没有专门针对快照的 crash recovery、fault-injection、断电和格式迁移测试，因此不声明完整持久化或故障恢复验收。MO DISK-V2 与 redb `Durability::Immediate` 的保证也不等价。
