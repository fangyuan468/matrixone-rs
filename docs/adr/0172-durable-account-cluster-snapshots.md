# ADR 0172：系统账号与集群的持久关系快照

- 日期：2026-11-21
- 状态：已决定（有界实现已复验，持久故障验收保留）
- 范围：官方 TPCH 前置所需的 `CREATE/DROP SNAPSHOT`、单表 `{snapshot=...}` 读取及 `RESTORE DATABASE`

## 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/frontend/snapshot.go` 中用一致时间戳保留库表目录和行版本，并只允许系统账号创建集群快照。官方 `benchmark/tpch/02_LOAD/11_select_count_snapshot.sql` 在删表、删库后重复读取 account/cluster 快照并两次恢复 `sys.tpch`；此前 Rust 缺少该前置机制，后续缺库、缺表是连带失败。

Rust 已有单写事务、`Durability::Immediate`、统一对象 ID、Schema/行/索引克隆及自增序号 owner。快照必须保留独立目录和行，不能只记录名称或依赖已经删除的源对象。

## 决策

`CREATE SNAPSHOT name FOR ACCOUNT sys` 与 `FOR CLUSTER` 在现有主库写事务中复制明确用户持久表。副本使用保留内部 tenant，复用现有 `CATALOG`、`ROWS`、`DATABASES`、对象 ID 和索引表；独立 `snapshots_v1` 元数据记录名称、范围、owner 以及原库到内部库的映射。内部 tenant 不写入 `TENANTS`，普通账号与目录查询不能枚举副本。

每份副本和每次恢复都分配新的 database/relation/index/IVFFLAT/sequence 身份，复用有界行、普通索引和 IVFFLAT 克隆。恢复通过现有 DROP/CREATE DATABASE 清理与授权元数据 owner 替换目标库；快照本身保留，允许重复读取和恢复。主库目录、行、索引及快照元数据在同一 redb 事务提交或回滚。序号 sidecar 继续自治提交，失败可留下不可达序号对象且 ID 不复用，不宣称两个文件组成原子备份。

快照格式保持 v77。独立元数据表可被旧读取器忽略，副本 Schema 沿用原格式；打开数据库时校验快照名称、映射、ID 唯一性和高水位。该机制是完整物理副本，不宣称 MVCC 保留/GC、PITR、跨实例备份或低成本 Data Branch。

首轮仅允许系统 tenant 的 `moadmin` 执行快照 DDL，且只支持系统 account/cluster 快照和系统数据库恢复。快照读取仅接受一个持久表来源：先按原库表做系统目录与角色 SELECT 鉴权，再绑定当前事务中的内部副本。删表、删库不改变已保存副本。

存储视图、外键、订阅库、临时表、JOIN、子查询、derived/CTE、混合实时与快照来源、快照 DML/CTAS/CREATE VIEW，以及 table/account/cluster restore 和跨账号 restore 明确拒绝。后续扩展必须另行处理依赖闭包、权限和一致点。

## 验证结果与边界

c3 的两项集中集成测试覆盖 account/cluster 创建、删表删库后的读取、两次恢复、源与恢复库写入隔离、重复快照名、快照删除、普通目录隐藏、显式事务回滚、重开、独立对象身份、不支持的来源与权限拒绝。相同冻结镜像回放未修改的官方 TPCH：snapshot 前置文件 `162/162`、cleanup snapshot `73/73` 严格通过，完整 scope 的缺库/缺表连锁已消失；其余 51 项查询及 query-cache 失败仍保留，与本快照前置范围分开登记。

本轮没有运行专门针对快照的 crash recovery、fault-injection 和格式兼容测试，因此这些结果只接受上述 SQL 功能与重开范围，不声明完整持久化、断电或故障恢复验收。MO DISK-V2 与 redb `Durability::Immediate` 的保证也不等价。
