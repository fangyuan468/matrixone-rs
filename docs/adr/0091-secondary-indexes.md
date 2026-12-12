# ADR 0091：建表时声明的有限二级索引

日期：2026-11-12。状态：有限子集，完整索引能力未完成。

固定 MO 源码 [`pkg/sql/plan/build_ddl.go::buildUniqueIndexTable`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L2019) 为唯一索引构造独立索引表、校验列及其类型；[原始全量回归聚类](../mo-regression.md#2026-11-12-json-二进制全量与隔离复跑)中普通索引建表错误涉及 80 份文件、唯一约束错误涉及 48 份，两类可重叠且不等于可通过文件数。参考 MO 的对外语义和独立条目，而不移植其分布式表、优化器或执行计划。复用已锁定的 sqlparser 0.53、serde_json 和 redb 4.5：redb 的单写事务覆盖目录、行及索引项，条目键使用租户/表/索引名、带类型的编码值及稳定行标识；不引入新依赖或 ABI 变化。[已有组件实验](../../experiments/README.md)比较了 redb 与 SQLite WAL 的事务和恢复。补充实测 SQLite 3.53.3 在两行唯一值交换的 `UPDATE` 中报唯一约束错误，隔离 MO 接受并交换；因此不能直接复用 SQLite 的该语义，且引入第二个存储引擎不能与已有 redb 写入共同提交。

支持 `CREATE TABLE` 内有限 `KEY`/`INDEX`、`UNIQUE [KEY|INDEX]` 及列级 `UNIQUE`，允许复合索引和包含 NULL 的多个唯一键；批量增删改先验证完整语句再与行一起提交或回滚。已验证交换两个唯一键、重复更新失败时保留原值、删除/截表/删表/删库/删账号后的条目清理；加列时调整索引列位置而不重建值。权限由已有表权限检查，索引条目按租户隔离。`DESCRIBE` 和 `SHOW CREATE TABLE` 展示该子集。单表最多 16 个二级索引、每项 1–16 列，索引写入及清理受 16 MiB/10 万条预算限制；超过预算明确报错。JSON、TEXT、向量索引被拒绝。

条目当前只用于唯一性与生命周期维护；优化器不使用它加速查询，编码也未承诺数值范围排序。独立 `CREATE INDEX`、`DROP INDEX`、`SHOW INDEX`、ALTER 增删索引、索引注释或类型、前缀索引、全文/向量索引、外键和完整主键/约束仍未实现，不能把建表成功当成完整索引支持。`ALTER TABLE ADD COLUMN` 带列级 UNIQUE 也明确拒绝，不能丢弃约束后成功；该错误不会改变已有数据或事务内写入。完整 collation、所有类型及边界值的唯一性语义仍需官方用例与同版本参考服务验证。

首次提交含索引的表时，在同一事务建立二级索引表并提升最低存储格式至 v58；提交后的格式不降级。真实 v57 旧二进制对最终版本提交的 v58 拒读，最终版本再次打开后数据和唯一约束仍有效；普通表、失败建表、回滚建表及被拒的加唯一列均不提升至 v58，旧二进制可启动。验证客户端仅为此门禁绕过尚未实现的 `SET NAMES`，使用 ASCII 合成 SQL；真实客户端预处理/参数、权限和恢复另有测试。更新前需一致备份，真实断电、满盘、迁移及回退未验证。

独立 MO 4.2.8 与 Connector/J 8.0.15 的两组差分分别为 46 步中 40 步和 40 步中 38 步完全一致，差异是尚未支持的独立索引 DDL、SHOW INDEX、索引注释及其后续结果。对照覆盖普通/唯一索引、复合 NULL、批量失败、交换更新、回滚、名称冲突、DECIMAL/日期/布尔/浮点/文本和时间精度；所测 DOUBLE 唯一索引允许分别插入 `0` 和 `-0.0`，两端行为一致。另一组 PyMySQL 差分显示，将正零更新为负零后两端仍保留原值和唯一性，但 MO 返回影响行数 1、本实现返回 0；该探针对照的是修复 `ADD COLUMN UNIQUE` 前的候选二进制。镜像与固定源码是否同版 **Unverified**。完整 SQL、两端输出、二进制及镜像摘要和旧读取器实验见[机器证据](../../compatibility/results/2026-11-12-secondary-index-probe-macos-arm64.json)。不由补充探针推断整类索引或官方全量用例通过。

## 第 101 块补充：匿名 ALTER FULLTEXT 使用实际生成名

匿名 `ALTER TABLE ... ADD FULLTEXT(column)` 在 SQL 绑定层以首列名作为名称基准，同时保留 `generated` 标记；共同 `index_definitions` 命名器可因此分配 `column_2` 等实际名称。CREATE INDEX 写入路径在压入 Schema 前保存这个已绑定名称，并用它定位后续回填、IVFFLAT 初始化、格式校验及目录提交所需的新定义，避免继续按原始基准名查找并把可实现 DDL 错报为 fatal 存储故障。显式索引名、匿名 SHOW CREATE 渲染、格式与预算不变。

`fulltext.rs` 以官方 `ALTER TABLE posts ADD FULLTEXT(content)` 同形语句先复现 `new index definition is missing`，修复后覆盖 INSERT、MATCH、匿名 SHOW CREATE 和 DROP；完整 `fulltext` 目标 6/6 通过。最终 SHA256 `91a46b46f37a50323cece0d3f01ceeffaa9af1d0a9313615a984d15023765f7d` 的同一冻结候选完成完整 `make check` 与 47 份官方文件串行回放；`fulltext2.sql` 从 **177/44/3/0** 变为 **181/40/3/0**，新增成功 4、丢失成功 0，仍保留 40 条失败，`selected_official_files_accepted=false`。详见[逐文件结果](../../compatibility/results/2026-11-21-fresh-moi-official-macos-arm64.json)。

## 第 101 块补充：MySQL 索引提示的目录校验

固定 MO `mysql_sql.y` 支持 SELECT 表源后的 `USE/IGNORE/FORCE INDEX|KEY`、可选 `FOR JOIN/ORDER BY/GROUP BY`、多个连续提示、空索引列表及 `PRIMARY`。sqlparser 0.53 原生 table hints 只覆盖 MSSQL 形状，因此 MO dialect 在 token 层把上述 MySQL 语法规范化为仅 canonical shape check 能解析的内部函数 marker；关系绑定严格校验 marker，普通 MSSQL `WITH(NOLOCK)`、DUAL、非 SELECT 和关系重写下的提示显式拒绝。

有效 SELECT/JOIN 在表可见性和授权之后按当前 Schema 校验索引名；`PRIMARY` 对应主键，其余名称必须命中真实二级索引，未知名称返回 MySQL 1176。提示目前只表达并校验目录约束，执行器继续选择既有序扫描、主键或专用 FULLTEXT/IVFFLAT 行源，不据此宣称通用二级索引查询加速。普通执行和二进制/SQL PREPARE 共用同一校验，失败不改变原行；存储格式、ABI、16 MiB 扫描/写集和 64 列预算不变。

## 列存和可暂存 DML 的大语句索引写集

固定 MO 将普通及唯一二级索引加入语句写计划（`pkg/sql/plan/build_dml_util.go` 的 `buildPreInsertRegularIndex`），隔离实测接受 10 万行单索引和 6 万行混合索引写入。两连接的可见性遵循原事务边界，尾部唯一冲突撤销整条语句。

列存和可暂存 DML 共用普通/唯一索引的增量写入。小语句沿用内联预检；达到内联计划预算时，在该语句已有的 RocksDB 保存点或事务私有工作区撤除全部旧键，再校验并写入新键，支持跨行交换唯一值。失败交给原语句回滚，索引和行仍随同一个事务提交。索引增量有独立的按键计费预算，暂存工作区继续计费其键和值及撤销记录。索引键编码、格式版本、DDL 回填和 RESTORE 有界准备维持原规则。

## 完整主键上的唯一索引

固定 MO 的 `pkg/sql/plan/build_ddl.go::buildUniqueIndexTable` 以索引列组成非空唯一键，另存主键以定位行，保留名称、列顺序及注释，不为 UNIQUE 写入 BTREE 算法名。若两组键完全相同，已有主键提供同一唯一性证明和行定位。参考 SQLite `src/build.c::sqlite3CreateIndex` 对等价 UNIQUE/PRIMARY KEY 约束复用索引的做法。这里仍为每个 SQL 名称分配独立目录 ID，允许独立显示、授权校验、引用和删除。

仅对新建、无前缀、完整同序且每列为非空整数或 CHAR/VARCHAR 的主键等价 UNIQUE 共享主键。原有物理索引继续维护。查询走主键或原有可见性扫描，DML 保持主键冲突检查和事务锁。ALTER 使等价条件失效时，先按原回填限制生成独立条目，和行、目录在同一写事务发布，失败整体回滚。禁止放大扫描、写集、回填预算。

目录及快照沿用原 JSON 字段。此前 algorithm 是省略或字符串，新增共享表示为对象 `{"primary":{}}`，旧读取器无法按字符串解码。新读取器重验主键等价条件。物理主键、二级键和 WAL 格式无变化。发布前中止恢复旧目录，提交后按同一目录恢复。回退须恢复变更前的隔离目录或用新程序导出并重建，不能让旧程序直接打开包含新表示的目录或快照。

## 可空唯一键的物理条目

固定 MO 的 `pkg/sql/colexec/preinsertunique/preinsertunique.go` 对单列使用 CompactSingleIndexCol，对多列使用 SerialWithCompacted，再按同一位图压缩定位主键。任一键列为 SQL NULL 时不参与唯一检查。相同原则可见 PostgreSQL 的部分唯一索引，仅对满足谓词的行检查唯一性。此处只覆盖新建的可空 UNIQUE，物理条件为所有索引列 IS NOT NULL。普通索引和旧 UNIQUE 继续维护原条目。

沿用目录的类型区分，新增对象 `{"nonnull":{}}`，旧读取器拒绝对象。新读取器检查 UNIQUE 身份，保留原算法展示、前缀投影、错误以及预算。点查仅用于非空全键等值谓词，IS NULL 仍按可见性扫描。回填、语句写集、更新前后键、重塑、恢复和快照保持同一条件，跨 NULL 边界的删除或新增与行原子提交。列存流式插入仅在每个这样的索引都至少一列由显式 SQL NULL 常量填充、原字段及主键约束均成立时才可省去索引写入。失败时私有块和目录随原事务放弃，恢复与回退同上一节。

## 空列存表的序列插入与普通二级索引

固定 MO 的 buildPreInsertRegularIndex 与 PreInsertSecIdx.Call 从同一批输入得到普通索引键和定位主键。这里采用 RocksDB Transaction 同一写批次原子提交的做法。对已有显式主键、目标为空、来源独立且能证明主键单射的自动提交序列，在目标类型转换后逐批生成现有二级条目。每次写入沿用原主键编码、前缀规则、取消和冲突检查，整条语句累加原有索引写集预算。唯一键只保留已有主键等价和已证明整批缺项的情况，IGNORE、外键、显式事务及不满足条件的输入保留原路径。

索引条目随原生写事务与目录一同发布。发布前失败丢弃写事务和未引用对象，强杀后由原回收流程处理孤块。提交结果未知时保留对象，重开按同一提交恢复索引和列块。目录、索引、WAL 格式不变，回退可关闭该入口并使用原写路径。

空目标的唯一二级键可在每个唯一键都能证明缺项或包含一个完整的单射整数列时一并处理。与固定 MO 的 PreInsertUnique 和原有大写集规则一致，仍逐键在同一个事务中检查唯一前缀并报告冲突。只接受可精确表示的整数序列原值，取余、常量及前缀截断不能独立证明唯一。已有数据、预算、快照发布、故障与回退边界同上。对于整批确定缺项的稀疏唯一键，仍不生成条目。

## 单列整数二级键的紧凑等值编码

固定 MO 在 `pkg/sql/colexec/preinsertsecondaryindex/preinsertsecondaryindex.go:99–121` 对单列直接使用类型化的 CompactSingleIndexCol，多列才串行化组合键。这里参照 SQLite 记录格式将整数类型与值分开表示。原来把整个 Cell 数组的带标签 JSON 转为十六进制，每个键重复保存字段名，复合主键和两项索引的 10 万行插入会超过 32 MiB 事务写集。

新建默认单列整数普通或唯一索引在目录写入对象 `{"packed":{"sparse":true}}` 或 sparse 为 false。沿用完整主键等价优先规则。sparse 只允许用于唯一索引，表示 NULL 缺项。只改变等值前缀的值段，有符号和无符号分别使用 i 和 u 加 16 位十六进制，NULL 用 n。它们与旧十六进制串互斥，不承诺数值范围顺序。重塑为其他值类型时继续使用原值段编码。表和租户前缀、索引名、定位主键、计费常量、语句与事务资源上限均不变。显式 BTREE、组合键和旧目录沿用原编码，克隆物理条目要核对相同编码及缺项规则。

目录和条目与行共用原发布和 WAL，提交前中断丢弃未发布改动，提交后重开按目录标记读写。无需迁移存量表。旧程序拒绝未知枚举，回退须恢复变更前的隔离目录，或通过新程序导出重建。验证覆盖旧编码共存、负数与无符号边界、重复键、回滚、重开、故障注入和原件回放。

### 2026-12-13 单整数等值键长度

新建 Packed 键记 compact=true，以 i 或 u 加不填前导零的十六进制值和原分隔符保存，负数仍以补码表示。仅用于等值前缀，不能依赖跨值的字典序。NULL、稀疏唯一约束与写集计费规则不变。目录缺少 compact 时沿用十六位编码，旧读者按未知字段拒绝新目录。键与目录仍由原事务原子提交，不迁移旧数据。回退写入策略时保留双读，回退到不识别新目录的二进制需恢复改前隔离副本。
