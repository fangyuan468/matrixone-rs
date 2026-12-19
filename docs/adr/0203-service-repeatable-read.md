# ADR 0203 服务事务的可重复读

日期为 2026-12-19。基线为 `7890bcd213f2de733e35c4d8ca5c5c25f1c1a6b2`。本决定修订 [ADR 0181](0181-single-node-pessimistic-rc.md) 的服务隔离选择，沿用 [ADR 0202](0202-confirmed-read-view.md) 的同步读门。

固定 MO `f964de9b` 的两个独立 CN 分别用悲观 RC 和乐观 SI。A 在 BEGIN 后尚未读取数据时，B 将 10 改为 11；A 第一次读后 B 又改为 12。RC 两次读为 11、12，SI 为 10、10。SI 的 FOR UPDATE 使用事务快照，同键的另一写者可以提交。SI 中不同键的两次更新可分别提交，同键竞争的后提交方在 COMMIT 收到 20619/HY000。MO 的变量写入只改变显示，SET TRANSACTION 只处理语法。 [CN 配置](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/cnservice/server.go#L704-L713) · [SET TRANSACTION](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/self_handle.go#L526-L529)

DuckDB 同时在 StartTransaction 固定数据和目录版本，更新使用版本竞争检查。mors 以同步确认后取得的 RocksDB 物理快照覆盖目录、索引和数据，并使用现有读者登记固定冷对象寿命。保持 RC 会违反显式 RR 的读契约。直接升级原生事务需要在原生读写及维护的各个入口保持旧物理快照并重验约束。本决定复用现有 SQL 写集，避免另建版本系统。 [DuckDB 数据与目录读点](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L83-L114) · [DuckDB 更新冲突测试](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/test/sql/update/test_update_snapshot_versions.test#L13-L96)

服务缺省为 RC。启动配置确定新会话默认，SESSION 的两个变量别名共用设置，DEFAULT 还原启动配置。GLOBAL 值反映启动配置，写入拒绝。服务支持 SET SESSION/LOCAL TRANSACTION 的 RC 和 RR，以及无修饰 SET TRANSACTION 为下一笔事务选择级别。正在运行的事务拒绝改隔离。其他级别及组合显式拒绝。原生 `Engine::open*` 保留原事务策略及 SET TRANSACTION 语法契约。

BEGIN 固定 RR 快照。autocommit=0 在首个隐式事务语句建立读点，准备阶段无需创建事务。RC 保留每语句刷新及等待后重验。RR 普通读取、乐观 FOR UPDATE 和首次暂存 DML 共享事务快照并叠加私有写入；权限和对象身份在当前已确认目录检查。CREATE INDEX 保留对象身份，旧查询继续使用原目录，同表暂存写因定义变化在提交时冲突。重建物理表的 ALTER 和同名重建会替换对象身份，旧事务访问该对象返回 20619/HY000。保存点恢复写集，回滚、断连和终态提交释放快照。RR 暂存行首次修改记录物理行逻辑身份及版本。提交独占准入后重验目标表定义、约束、行版本和唯一索引，随后原子同步发布。同键冲突结束事务。即使另一事务插入又删除同一主键，仍用已确认索引墓碑检测该键的变动。显式 COMMIT 的行写冲突返回 20619/HY000，BEGIN 隐式提交旧事务时返回固定 MO 的 20101/HY000。语句失败回退该语句，未知提交沿用现有封锁与重开路径。

需要独占原生写事务的命令仍通过原入口。RR 只有能证明其间无其他 SQL 发布时才可提升；无法证明两个读点等价时显式拒绝，原事务及视图继续有效。现有写纪元仅用于此保守提升保护与原生接口原有契约。持有独占许可期间保留快照语义及原生自读。服务管理写入沿用 RC 等待策略。格式继续为 91。

事务内普通单表行写使用暂存路径，范围包括有主键的 INSERT VALUES、UPDATE、DELETE 及现有支持的部分隐藏行键 DELETE。原生提升保护仍覆盖 DDL、临时表写、批量导入、INSERT SELECT、INSERT IGNORE、REPLACE、去重更新、多表修改，以及暂存路径未支持的隐藏行键写、外键、向量和专用索引写。已读视图过期时返回 1235/0A000，调用方可保留该事务的读取或重新开始事务。
