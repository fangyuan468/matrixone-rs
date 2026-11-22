# ADR 0172：系统账号、集群与表的持久关系快照

- 日期：2026-11-21；2026-11-22 补充恢复范围
- 状态：已决定（有界集群与表级恢复已复验，持久故障验收保留）
- 范围：官方 TPCH 与快照恢复前置所需的 `CREATE/DROP/SHOW SNAPSHOTS`、单表 `{snapshot=...}` 读取、`RESTORE DATABASE/TABLE`，以及账号拓扑不变时的 `RESTORE CLUSTER`

## 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/frontend/snapshot.go` 中用一致时间戳保留库表目录和行版本，并只允许系统账号创建集群快照。官方 `benchmark/tpch/02_LOAD/11_select_count_snapshot.sql` 在删表、删库后重复读取 account/cluster 快照并两次恢复 `sys.tpch`；此前 Rust 缺少该前置机制，后续缺库、缺表是连带失败。

Rust 已有单写事务、`Durability::Immediate`、统一对象 ID、Schema/行/索引克隆及自增序号 owner。快照必须保留独立目录和行，不能只记录名称或依赖已经删除的源对象。

## 决策

`CREATE SNAPSHOT name FOR ACCOUNT sys`、`FOR TABLE database table` 与 `FOR CLUSTER` 在现有主库写事务中复制明确用户持久表。副本使用保留内部 tenant，复用现有 `CATALOG`、`ROWS`、`DATABASES`、对象 ID 和索引表；独立 `snapshots_v1` 元数据记录名称、范围、owner、创建时间、表级目标以及原库到内部库的映射。内部 tenant 不写入 `TENANTS`，普通账号与目录查询不能枚举副本；`mo_database`、`mo_tables`、`mo_columns`、`mo_indexes` 和 information schema 的所有全量物理目录投影统一跳过该命名空间。

每份副本和每次恢复都分配新的 database/relation/index/IVFFLAT/sequence 身份，复用有界行、普通索引和 IVFFLAT 克隆。数据库恢复通过现有 DROP/CREATE DATABASE 清理与授权元数据 owner 替换目标库；表恢复只 DROP/CREATE 目标表，目标库不存在时先创建。集群恢复先校验快照后的账号 tenant 集合未变化，再在每个既有 tenant 内删除非内建用户库并从快照重建；`default` 与虚拟系统库不按普通用户库删除。实际删除的数据库继续推进对应 tenant 的临时库代际，避免恢复后引用旧对象。快照本身保留，允许重复读取和恢复。主库目录、行、索引及快照元数据在同一 redb 事务提交或回滚。序号 sidecar 继续自治提交，失败可留下不可达序号对象且 ID 不复用，不宣称两个文件组成原子备份。

新快照元数据由格式 v78 门控，创建任一新快照前在同一写事务升级格式。v77 及更早记录缺少的创建时间与表目标使用 serde 默认值继续读取；新记录会让旧二进制在统一版本检查处明确拒绝。副本 Schema 沿用原格式；打开数据库时校验快照名称、映射、ID 唯一性、高水位、时间戳和表级目标。该机制是完整物理副本，不宣称 MVCC 保留/GC、PITR、跨实例备份或低成本 Data Branch。

仅允许系统 tenant 的 `moadmin` 执行快照 DDL 与 `SHOW SNAPSHOTS`，支持系统 account/table/cluster 快照、系统数据库和表恢复，以及账号拓扑不变的集群恢复。快照读取仅接受一个持久表来源：先按原库表做系统目录与角色 SELECT 鉴权，再绑定当前事务中的内部副本。删表、删库不改变已保存副本。`RESTORE TABLE` 接受匹配的 table 快照或 account 快照；`RESTORE CLUSTER` 只接受 cluster 快照。账号在快照后新增或删除时明确拒绝集群恢复，因为当前记录没有账号认证和角色目录副本，不能伪造完整账号拓扑恢复。

存储视图、外键、订阅库、临时表、JOIN、子查询、derived/CTE、混合实时与快照来源、快照 DML/CTAS/CREATE VIEW、database-scoped 快照、account restore、账号拓扑变化的 cluster restore 和跨账号 restore 明确拒绝。后续扩展必须另行处理依赖闭包、权限和一致点。

## 验证结果与边界

2026-11-22 的冻结候选 `72a0f4fa33da494bce2ea91f5472e0ef04827682bdb24940ef5d93c0e6a41936` 在固定 MO/tester 和 READ COMMITTED 下完整回放未修改的官方 `restore_cluster_simple.sql`，runner/tester exit 0/0，报告 **420/420**，failed/ignored/abnormal、未报告、未执行和基础设施诊断均为 0。`relation_snapshots` 五测覆盖 account/table/cluster 创建与读取、表恢复保留兄弟表、缺表/缺库恢复、跨租户同名库恢复、显式事务、自增分配块、目录隔离及重开；该目标 5/5，通过 tenant、保护库、发布订阅、ownership、角色继承、PREPARE 和事务快照的七个相邻目标另有 31 通过、4 个既有条件忽略。

真实 PyMySQL 探针在同一冻结二进制上完成 30 个记录步骤：创建表级和集群快照、读取表级历史、恢复目标表并保留兄弟表、自增继续分配，然后正常停止进程并用同一数据目录启动新进程。重启后的系统目录、information schema、在线行、新连接及 table/cluster 快照读取均通过，两个服务进程均 exit 0。证据及复现命令见 `compatibility/results/2026-11-22-snapshot-restore-final-audit-macos-arm64.json`。

此前 c3 的两项集中集成测试覆盖 account/cluster 创建、删表删库后的读取、两次恢复、源与恢复库写入隔离、重复快照名、快照删除、普通目录隐藏、显式事务回滚、重开、独立对象身份、不支持的来源与权限拒绝。相同冻结镜像回放未修改的官方 TPCH：snapshot 前置文件 `162/162`、cleanup snapshot `73/73` 严格通过，完整 scope 的缺库/缺表连锁已消失；其余 51 项查询及 query-cache 失败仍保留，与本快照前置范围分开登记。

当前结果只接受上述 SQL 功能与正常重开范围。完整官方表级文件未回放；account restore、跨账号恢复和账号拓扑变化仍未实现。本轮没有运行专门针对快照的 crash recovery、fault-injection、断电和格式迁移测试，因此不声明完整持久化或故障恢复验收。MO DISK-V2 与 redb `Durability::Immediate` 的保证也不等价。
