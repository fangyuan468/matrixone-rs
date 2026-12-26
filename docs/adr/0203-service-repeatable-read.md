# ADR 0203 服务事务的可重复读

日期为 2026-12-20。基线为 `7890bcd213f2de733e35c4d8ca5c5c25f1c1a6b2`。本决定修订 [ADR 0181](0181-single-node-pessimistic-rc.md) 的服务隔离选择，沿用 [ADR 0202](0202-confirmed-read-view.md) 的同步读门。

固定 MO `f964de9b` 的两个独立 CN 分别用悲观 RC 和乐观 SI。A 在 BEGIN 后尚未读取数据时，B 将 10 改为 11；A 第一次读后 B 又改为 12。RC 两次读为 11、12，SI 为 10、10。SI 的 FOR UPDATE 使用事务快照，同键的另一写者可以提交。SI 中不同键的两次更新可分别提交，同键竞争的后提交方在 COMMIT 收到 20619/HY000。MO 的变量写入只改变显示，SET TRANSACTION 只处理语法。 [CN 配置](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/cnservice/server.go#L704-L713) · [SET TRANSACTION](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/self_handle.go#L526-L529)

DuckDB 同时在 StartTransaction 固定数据和目录版本，更新使用版本竞争检查。mors 以同步确认后取得的 RocksDB 物理快照覆盖目录、索引和数据，并使用现有读者登记固定冷对象寿命。保持 RC 会违反显式 RR 的读契约。直接升级原生事务需要在原生读写及维护的各个入口保持旧物理快照并重验约束。本决定复用现有 SQL 写集，避免另建版本系统。 [DuckDB 数据与目录读点](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L83-L114) · [DuckDB 更新冲突测试](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/test/sql/update/test_update_snapshot_versions.test#L13-L96)

服务缺省为 RC。启动配置确定新会话默认，SESSION 的两个变量别名共用设置，DEFAULT 还原启动配置。GLOBAL 值反映启动配置，写入拒绝。服务支持 SET SESSION/LOCAL TRANSACTION 的 RC 和 RR，以及无修饰 SET TRANSACTION 为下一笔事务选择级别。正在运行的事务拒绝改隔离。服务接受单项 READ ONLY 或 READ WRITE，以及一个访问模式和一个受支持隔离级别的组合。访问模式沿用 [ADR 0154](0154-transaction-access-mode.md#2026-12-02-决策修订mo-428-事务访问模式)，写权限和独立的只读变量沿原规则处理。重复或冲突的特征、其他隔离级别和 GLOBAL 设置显式拒绝。原生 `Engine::open*` 保留原事务策略及 SET TRANSACTION 语法契约。

BEGIN 固定 RR 快照。autocommit=0 在首个隐式事务语句建立读点，准备阶段无需创建事务。RC 保留每语句刷新及等待后重验。RR 普通读取、乐观 FOR UPDATE 和首次暂存 DML 共享事务快照并叠加私有写入；权限和对象身份在当前已确认目录检查。CREATE INDEX 保留对象身份，旧查询继续使用原目录，同表暂存写因定义变化在提交时冲突。重建物理表的 ALTER 和同名重建会替换对象身份，旧事务访问该对象返回 20619/HY000。保存点恢复写集，回滚、断连和终态提交释放快照。RR 暂存行首次修改记录物理行逻辑身份及版本。提交先按写集获取逻辑锁，再取得独占原生发布许可。持有两者期间重验目标表定义、约束、行版本和唯一索引，随后原子同步发布。同键冲突结束事务。即使另一事务插入又删除同一主键，仍用已确认索引墓碑检测该键的变动。显式 COMMIT 的行写冲突返回 20619/HY000，BEGIN 隐式提交旧事务时返回固定 MO 的 20101/HY000。语句失败回退该语句，未知提交沿用现有封锁与重开路径。

需要独占原生写事务的命令仍通过原入口。RR 只有能证明其间无其他 SQL 发布时才可提升；无法证明两个读点等价时显式拒绝，原事务及视图继续有效。现有写纪元仅用于此保守提升保护与原生接口原有契约。持有独占许可期间保留快照语义及原生自读。服务管理写入沿用 RC 等待策略。格式继续为 91。

事务内普通单表行写使用暂存路径，范围包括有主键的 INSERT VALUES、符合暂存目标准入的普通 INSERT SELECT、UPDATE、DELETE 及现有支持的部分隐藏行键 DELETE。原生提升保护仍覆盖 DDL、临时表写、批量导入、暂存准入之外的 INSERT SELECT、INSERT IGNORE、REPLACE、去重更新、多表修改，以及暂存路径未支持的隐藏行键写、外键、向量和专用索引写。已读视图过期时返回 1235/0A000，调用方可保留该事务的读取或重新开始事务。

## 普通 INSERT SELECT 的暂存接入

保持现状会在其他表的提交也使写纪元变化后拒绝普通 INSERT SELECT；取消原生提升的纪元检查则不能证明原生事务仍读取原 RR 快照。选择在同一暂存视图中绑定和物化来源，再交由现有暂存写入口处理目标，提交仍先取逻辑锁、再取得发布许可并重验。来源必须在本语句写目标前稳定，缓存及转换内存需有界计费，失败仅回退本语句。实际支持范围仍受现有暂存目标准入限制。

固定 MO 的 [txnTable.Write](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/txn_table.go#L1860-L1878) 将插入批交给事务工作区，[Commit](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/txn.go#L1992) 汇总发布请求；[RC 分支](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/types.go#L675-L695) 单独刷新语句快照。DuckDB 的 [PhysicalInsert](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/operator/persistent/physical_insert.cpp#L604-L625) 使用事务本地追加，[提交边界](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L419-L439) 再发布。mors 沿用自身的 RC 逻辑锁与同步发布顺序。


## 暂存写的提交准入

全局逻辑排他会让只持有独立键锁的 RC 事务阻塞 RR COMMIT。RR 从冻结目录和写集定位旧键、新键和两侧的唯一索引变更，按 RC 的逻辑行键和唯一键获取锁。行锁使用表 ID 与列存主键排序字节。RR 直接使用写集中的键，包含主键移动两端、删除旧键与隐藏 RowId。RC 对可证明的完整主键字面量等值使用相同编码，整数范围沿用有序 rank，扫描得到的锁从实际行编码，包含视图、CTE 和派生表的物理行追踪。作用域不明的条件保留保守范围。唯一键保留原有等值前缀及命名空间，锁不新增间隙检查。

原生发布许可内的版本重验可发现已提交的行变动、同键墓碑、目录和唯一性冲突。RC 暂存写或锁定读可以在持有逻辑锁时不持有发布许可，因此单用版本重验或意向锁会跨过其行锁与范围锁。DDL 沿现有独占逻辑准入，与表内请求冲突。RR 先等待逻辑锁，再进入原生发布区，阻塞方可在等待期间结束事务。重试保留原快照与私有写，失败回收本次 COMMIT 获取的锁和预算。版本或唯一性冲突仍结束事务。

DuckDB 在目标行检查版本冲突，并在提交互斥区内完成发布。mors 在本地复用已有逻辑锁处理 RC 与 RR 的交互，原生发布区继续承担重验、同步和未知结果封锁。 [DuckDB 行冲突](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/table/chunk_info.cpp#L476-L505) · [DuckDB 提交](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L419-L439)

固定 MO 以表身份及带类型编码的主键发出点锁，对请求去重，超出单批限制可用最小与最大键形成范围，锁服务要求升级时重申表范围。DuckDB 用批内位置和位集去重，连续且版本一致的行共用版本检查，在提交互斥区前预处理本地追加数据。mors 继续在逻辑锁之后进入发布区，以尊重 RC 已持有的锁。 [MO 点锁和范围](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/lockop/fetch.go#L646-L715) · [MO 去重](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/lockop/lock_op.go#L508-L535) · [MO 升级](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/lockop/lock_op.go#L815-L844) · [DuckDB 批内去重](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/table/chunk_info.cpp#L424-L505)

原方案会重复复制长库表名前缀与请求向量，且对同一事务的已持锁做逐项查重。缩短行键后内存仍随行数和唯一索引值增长。RR 在分配请求前按表估算点请求和持有锁成本，超过单事务锁预算的 1/32 时选用表行范围，同时覆盖该写集涉及的唯一键命名空间。同表未改动键可能等待，其他表仍可独立提交。表内行范围用表前缀和排序字段的首字节边界，不依赖键间密度或类型。申请向量原地排序去重后按确定次序移交。空持锁事务申请这样的批次时，无需逐项查找刚加入的锁。现有事务及实例预算约束临时向量、等待和持有锁，多个表合计或并发资源不足仍可返回资源错误并释放本次申请。

## 批量 INSERT SELECT 的工作区

整句累加源行、转换行和序列化的预留会在 32 MiB 上限下拒绝原来能写入的批次。完全取消临时记账会把内部查询结果、转义后的编码和查重容器留在事务及实例预算之外。选择按持有量记账。源行完成物化后原位转换为目标行，编码逐行消费目标输入并释放其额度，编码结果和查重状态分别计费。暂存安装期间，借用编码结果检查主键和普通索引，独立的暂存 payload 由写集计费。索引检查结束后释放临时编码，随后安装列写及 undo。存活的副本各自计费，临时的扩张预留只保留到相应分配完成。事务 32 MiB、实例 128 MiB 和独立锁预算沿用现有限额。

固定 MO 按保留的 [插入批大小](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/txn.go#L175-L180) 计量，在[批次移出工作区时扣减](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/txn.go#L716-L756)。DuckDB [校验列块后追加到事务本地存储](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/data_table.cpp#L1037-L1057)，[估算实际保留的结构](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/local_storage.cpp#L110)。mors 沿用自己的暂存写集与回滚边界，复用该所有权原则。

## JSON 赋值的暂存预算

固定倍率会把 JSON 文本的每个字节当成解析树开销。300,002 字节的合法 JSON 字符串因此在解析前被预留约 38.4 MiB，超过事务 32 MiB 上限并返回 1037/HY001。完全取消这项预留又会把规范化文本、`serde_json::Value`、解码字符串和渲染缓冲移出预算。选择在 JSON 赋值边界做一次线性 token 扫描，识别容器、标量、字符串和容器分隔符，按文本复制、节点结构、字符串解码和渲染扩张的上界计费。扫描识别引号、转义引号和反斜杠的生命周期，不构造第二棵解析树，语法校验仍由现有解析器完成。

该估算通过现有 `Charge` 作为暂存预留传入 `write.rs`。行的源值和转换结果继续由行持有方计费，`Charge::replace` 在结果容量安装后归还重叠期额度。密集短节点会随节点数增加结构费用，长字符串不会再按固定倍率扩张。事务 32 MiB 和实例 128 MiB 上限保持不变。正常预算内的非法 JSON 仍在执行期返回 20301/HY000，并只回滚当前语句，先前私有写和事务状态保持有效。

取舍依据是固定 MO 文本转换入口按 token 解析并构建节点，DuckDB 将转换临时分配绑定到局部生命周期。mors 继续使用 `serde_json` 和现有规范化输出，不引入 ByteJSON 存储布局变化，也不改变重复键、键长度、Unicode、转义、负零和诊断语义。内核集成测试验证 300,002 字节字符串的 RR 快照复制，真实 MySQL 客户端覆盖普通语句、SQL PREPARE 和二进制 PREPARE。

## RC 的 SELECT FOR SHARE

顶层持久单表查询可在 RC 下使用无修饰 FOR SHARE。执行器追踪经过过滤和排序的物理行键，覆盖有声明主键的列存表，含字符串主键和普通二级索引等值访问。准备期只绑定、授权和描述结果。执行时按表身份和行键申请共享锁，刷新 RC 视图并重新授权、绑定和核对身份。行集合变化时回收本语句新增的锁再申请。查询只接受可安全重验的表达式。锁以事务为生命周期，隐式单语句事务在查询结束时释放。回滚到保存点恢复私有写，已成功语句的锁继续持有到事务结束。单次追踪沿用最多 65,536 次行身份扫描和 1,024 个匹配键的上限，暂存键与持有锁计入事务和实例预算。超限返回 1037/HY001。未证明身份或语义的形态（包括视图、临时表、子查询、CTE、连接、聚合、LIMIT/OFFSET 和锁修饰）返回 1235/0A000。RR 及本地快照模式下 FOR SHARE 返回 1235/0A000，既有 FOR UPDATE 遵循本 ADR 的快照契约。

共享行锁允许其他共享读者，与同键独占、覆盖该键的写范围、逻辑全局独占冲突。写者、独占读和共享转独占使用同一个等待队列、预算和死锁检测。升级追加可回退的独占申请，失败仍保留事务此前取得的锁。已有独占可覆盖同键共享请求。当前语句刷新期间保留现有逻辑意向，防止目录写入跨越身份重验。RR 写集沿现有锁准入参与冲突判断。

与工作区表同形的字符串主键等值写入可沿用点锁，即使表有自动更新时间列。只有能证明该次操作不会自动改动主键和唯一键、也无需在准入时重算自动更新时间，才放宽原有整表范围。删除只计旧唯一键，更新非唯一列时唯一键维持原值。可能改变这些键并依赖自动更新求值的写入继续使用保守范围。

[固定 MO 查询规划](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L2982) 只处理 FOR UPDATE，[锁服务测试](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/lockservice/lock_table_local_test.go#L1212) 验证独占挡住共享请求。[较新上游](https://github.com/matrixorigin/matrixone/blob/6411de3c9adcb520db4a052072aeb22ef314c5ac/pkg/sql/plan/query_builder.go#L6605-L6615) 将模式传给最终锁目标。固定 4.2.9 镜像在直接语句、SQL PREPARE 和二进制 PREPARE 上支持普通共享读。显式事务竞争者探针有 7 项升级冲突异常，自动提交竞争者有 4 项。保持 [InnoDB 共享及独占冲突规则](https://dev.mysql.com/doc/refman/8.4/en/innodb-locking.html)，以 MySQL 8.0.46 对相同显式事务探针的结果为独立对照，升级差异单列。[DuckDB](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L419-L439) 的乐观提交检查不能提供读者持锁等待，mors 沿用 RC 等待与同步发布。对照证据见主仓同级 `matrixone-rs-evidence/e14-moi/share/acceptance.md`。
