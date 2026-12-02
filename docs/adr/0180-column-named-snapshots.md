# ADR 0180：列存命名快照与恢复（设计中）

日期：2026-12-02

状态：设计中；尚未实现或验收，不改变当前 SQL 能力声明。

## 背景

MO 固定源码 `pkg/frontend/snapshot.go` 和 `pkg/sql/parsers/tree/snapshot.go` 将命名快照绑定到账户、数据库、表或集群的一致时点；`docs/design/data_branch_protect_snapshot.md` 描述了活跃历史引用须阻止对象 GC。ADR 0172 的现有实现复制旧行表，其 `clone_rows` 不读取权威列布局。ADR 0178 的列读取视图绑定同一个 RocksDB 物理快照、水位和目录根；物理快照不能跨重启恢复。仅保存水位和 `RetentionRoot` 不能重建历史目录和已覆盖的元数据，也不能让旧行复制代码看到列数据。

## 拟定设计与必须满足的不变量

- 创建操作在同一持久写事务中验证权限和完整对象闭包，记录 scope、源租户和对象身份、一致水位、列目录根及受引用的不可变列对象清单。对于每个列存表，持久保存该一致视图必需的目录、schema、块描述、热行、行版本、墓碑、位置和索引状态，且必须包含事务内已提交给该语句可见的私有写入。不能把当前目录当作历史目录，也不能借助进程内 RocksDB 快照实现重开后的历史读。行存表继续使用其事务化副本。
- 具体的快照存储编码须有独立版本门禁、完整性检查和旧读取器 fail-closed 行为；身份映射及其键空间必须由列存 owner 定义，避免将编码或租户映射泄漏到 SQL。快照目录、行版本及所有依赖在提交或回滚时作为整体可见。文件对象发布必须先完成现有持久化顺序，再在同一事务发布可达引用；未引用对象由恢复过程安全回收。
- 每个活跃快照对源列存表持久登记 `NamedSnapshot` 保留根及水位，并对其引用对象做可恢复的可达性登记。注册、删除、GC 的检查及水位推进必须与现有保留锁和 GC 物理门同步。现有 GC 在任意持久根存在时全局保守拒绝回收，可以作为首个正确实现；不能在未扩展可达性检查前放宽。seal、rewrite、compaction 允许发布新版本，但不得删除任何活跃快照需要的冷对象、热历史、墓碑或快照目录；必须审计所有覆盖和清除入口，不能只检查对象 unlink。`DROP SNAPSHOT` 与引用解除同事务；其他快照仍引用时不得回收。崩溃后的孤儿清理必须以已提交根和对象引用为准，缺失或损坏引用时 fail closed。
- 历史绑定必须在原租户和原关系上进行授权，再解析到该快照的不可变目录及数据。多个快照表、实时表、JOIN、聚合和子查询在各自绑定的视图上读取；名称复用、删表和删库不得改变快照身份或越过租户边界。database scope 需实际加入 parser、目录元数据、展示、绑定与恢复，不得退化为 account scope。
- 恢复先在同一事务校验 scope、租户、对象和依赖；随后通过现有目录、对象身份、列写入和索引 owner 重建元数据、可见行及索引，并原子替换目标。恢复后列存表继续使用权威列布局，不能只写旧 `ROWS`。并发维护、DDL、失败和取消不得暴露部分结果；可重复恢复不能修改快照。对象生命周期和序列自治提交的例外须沿用并明确记录 ADR 0172 的边界。
- `save_result` 复用现有结果持久化 owner，针对列存和混合来源保存实际查询输出与来源权限；`result_scan(last_query_id())` 读取对应结果并沿用会话设置、结果过期、空结果与权限校验。具体 MO 4.2.8 行为须以固定版本差分验证，不能由列扫描通过推导全部结果语义。

## Slice 2A 的拟定编码和发布契约

本节是实施前的格式设计，**不是已实现或已验证的能力声明**。以下键长均不包括 RocksDB 物理命名空间 `\x05column/`；多字节键字段使用大端序。列目录表前缀为 `[0x01, 0x01, tenant:u64, table_id:u64]`，共 18 字节。对象 ID 和快照 ID 均不得复用。

| 记录 | 逻辑键 | 值和约束 |
|---|---|---|
| `SnapshotHeaderV2` | 沿用 `snapshots_v1` 的规范化快照名，UTF-8 变长 | 保存快照 ID、`snapshot_order`、scope、创建者、owner tenant、时间、账号闭包（包括空账号）、目标、成员数量及摘要。必须与键中名称一致。 |
| 账号 / 库闭包成员 | 独立成员表，账号键为 `snapshot_id:u64, tenant:u64`，固定 16 字节；库键为 `snapshot_id:u64, tenant:u64, database_id:u64`，固定 24 字节 | 保存原账号名或原库名及其稳定身份，允许没有表的账号和空库。 |
| `SnapshotTableV2` | 独立成员表，`snapshot_id:u64, tenant:u64, table_id:u64`，固定 24 字节 | 保存原库名和稳定库 ID、原表名、源表 ID、SQL schema、主键、普通索引及自增状态。成员类型为 `LegacyCopy` 或 `Column`；前者保存内部副本关系，后者保存 `(S,G,schema_version,manifest_digest,private_delta_count)`。库及账号闭包须另有独立记录以表达空库和空账号，不能从表成员反推。 |
| `PinnedGeneration` | 表前缀 + `0x0b` + `generation:u64` + `segment:u32`，固定 31 字节 | `segment=0` 是冻结的 Head、schema 引用、块数、段数和摘要；后续段按序保存该代次的 BlockMeta 及列位置引用。每段身份、计数和内容必须验证；多个快照可以共用同一表、同一代次。 |
| `PositionBefore` | 表前缀 + `0x0c` + `row_id:u64` + `begin_seq:u64` + `replacement_G:u64`，固定 43 字节 | 保存覆盖或删除位置之前的 `RowPosition`。同一版本按代次升序排列；历史读选择第一个 `replacement_G > G` 的前像，否则读取当前位置。 |
| 冻结私有行 | 表前缀 + `0x0d` + `snapshot_id:u64` + `row_id:u64`，固定 35 字节 | 保存 CREATE 语句可见的该行最终私有值或墓碑；必须核对源表和行身份。 |
| 冻结私有覆盖 | 表前缀 + `0x0e` + `snapshot_id:u64` + `block_id:u64` + `offset:u32`，固定 39 字节 | 保存 CREATE 语句可见的冷块覆盖及源行身份；必须与私有行和冻结目录相互校验。 |
| 私有差量索引 | 表前缀 + `0x0d` 或 `0x0e` + `snapshot_id:u64`，固定 27 字节 | 同事务维护相应行 ID 集或 `(block_id, offset)` 集，供写事务遍历自身尚未提交的记录；不可将其当作行或覆盖记录。 |

本切片的 `MPG1`、`MPR1`、`MPO1` payload 为 UTF-8 JSON，单条 payload 上限 16 MiB，字节数组编码为 JSON 数字数组。`MPG1` 的零段字段依次为 `tenant`、`table`、`head`、`schema`、`segments`、`digest`：`head` 保存 `schema_version`、`generation`、`block_count` 和 `block_indexed_count`；`schema` 是完整的既有 MCAT schema 值。非零段字段为 `tenant`、`table`、`generation`、`segment`、`block`、`references`，每段恰好对应一个块，按块 ID 升序排列。每项引用字段为 `key`、`len`、`digest`、`metadata`；`digest` 是完整原值的 SHA-256，块、schema、对象标记及 MREF 记录的完整原值也存于 `metadata`，inline 列的 `metadata` 为 null，避免复制列载荷。MREF 内的对象 ID、offset、长度、checksum 和目录槽号沿用既有 MCAT 编码。每条引用的身份、长度和摘要均须与当前不可变记录一致。

`MPR1` 行值是 `{tenant,table,snapshot,value:{row_id,sort_key,row}}`，`row=null` 表示墓碑；`MPO1` 覆盖值是 `{tenant,table,snapshot,value:{block_id,offset,row_id}}`。27 字节索引分别使用 `MPR1` / `MPO1`，payload 为 `{tenant,table,snapshot,keys}`，`keys` 为升序行 ID 或升序 `[block_id,offset]` 数组。保留根继续使用 MCAT，在原 `roots` 中登记 `snapshot:<snapshot_id的规范十进制>` 与 `{kind:"NamedSnapshot",read_seq:S}`，并在 `named` 中以相同 ID 绑定 `{read_seq:S,pinned:{generation:G,manifest_digest}}`。根、索引和记录须双向一致；最后一个根解除时同事务清除私有差量和该代次的全部冻结分段。必须在同一事务发布冻结记录与根；无根的冻结段或差量会使 v88 打开失败。`MPB1` 前像的 JSON payload 固定为 `{tenant,table,row_id,begin_seq,replacement_generation,position}`，身份字段与键一致；`position` 是 `{"Hot":{"key":[...]}}` 或 `{"Block":{"block":u64,"offset":u32}}`，其写入与读取留给下一切片。

V2 新值采用独立的版本化封套：4 字节 magic、`version:u16 LE`（首版为 1）、`payload_len:u32 LE`、`crc32:u32 LE`、payload；CRC32 覆盖完整 payload，解码器拒绝未知 magic、版本、超限长度、截断、尾随字节及身份不符。header、表成员、账号成员、库成员、代次、前像、私有行和私有覆盖的 magic 分别为 `MSH2`、`MST2`、`MSA1`、`MSD1`、`MPG1`、`MPB1`、`MPR1`、`MPO1`。目录摘要使用 SHA-256，覆盖按段号升序排列的非零段的完整封套字节；第零段保存该摘要而不参与自身摘要计算，每个 `Column` 成员和根绑定对应数量及摘要。header 的成员摘要覆盖依次按账号、库、表类型及键排序的成员，每项为 `key_len:u32 BE`、完整键、`value_len:u32 BE` 和完整值；header 自身不参与摘要。读取对象内容时仍执行现有对象及列校验；尚未实现的 V2 成员编码须在后续切片实现时定稿并验证。

数据库格式固定为 88，首次提交任一 v88 记录（包括 `0x0b–0x0e` 或 V2 记录）时，与其成员、根和格式版本在同一事务原子发布；包括仅含行存成员的 V2 database 快照。旧库按原格式打开，不因读取而升级；DROP 最后一个快照后不降级。v87 及更旧 reader 必须拒绝 v88。打开 v88 时，在启动维护前检查 `NamedSnapshot` 根、钉住的目录、段数、摘要和对象可用性；缺失或损坏时拒绝打开及回收。快照成员与根的双向校验须在后续 V2 成员实现时补齐。旧 v1 记录继续按原路径绑定、删除和恢复，不转换成列快照。

旧列保留记录若包含没有冻结目录的 `NamedSnapshot` 根，不能安全升级成 v88，升级必须拒绝并保留原格式；不能凭现有水位猜测其历史代次。普通 PITR、branch 等根不受此限制。

创建在独占写事务中以同一基线确定 `S` 和 `G`，按 `(tenant, table_id)` 的顺序取得根锁，冻结语句之前可见的私有写入；之后同事务写入不能改变已创建的快照。事务中新建表仅在验证身份及事务内目录后允许以 `G=0` 表示空 committed base。行存成员继续走事务化内部副本，列存成员绝不调用 `clone_table`。快照记录、成员、保留根、私有差量、行存副本及版本门禁同生共死。

seal 和 compact 在发布新代次前复验原位置及根，原子暂存所需前像和新目录。历史关系独立绑定源租户、源身份、`S/G`、保存的 schema 和私有差量；在原身份上授权，不能用同名重建表的表级授权访问旧身份。历史扫描不依赖当前 `HOT_INDEX`、实时 typed 二级索引或自行读取当前头的并行聚合路径。`PREPARE` 每次执行重新绑定和授权。

GC 的 `Retention.floor` 表示仍可新登记普通历史保留根的最低水位；命名根依靠其冻结代次和摘要独立保留，可以早于该下界。GC 在无其他类型根时可将普通历史下界推进至当前水位，防止后续普通根登记已被裁剪的代次；其他类型根存在时按其最早水位保留全部表历史。现有 v88 旧实现会因命名根低于 `floor` 而拒绝打开该数据，因此此变化不允许旧实现静默误读；命名根仍须满足其冻结清单和对象校验。

GC 在解除现有全实例持久根阻断之前，必须先实现并验证实时目录、全部命名根和 pending 发布的完整可达性标记及表级历史裁剪；独占写事务和物理读保护门下提交裁剪后，再以新视图重新标记才能 unlink，并保持 WAL sync、缓存驱逐及目录 fsync。缺根、缺页、缺对象、损坏或无法证明对象归属时 fail closed。活跃物理读仍使用现有短期全局保护；有根的表首版可保留全部热版本和覆盖，其他表及最后一根释放后的历史必须可回收。删除最后一张实时表后维护循环仍须调度 GC。

新列存实例的 MVCC 标记、水位和根目前由首次列存建表在该 DDL 事务中初始化；GC 的 `ReadView` 则要求水位和根已存在。因此不能只移除维护循环中的空表判断：必须在同一保护视图中区分三项均不存在的未初始化实例与部分缺失或已有列目录的损坏实例；前者安全跳过或经已有 owner 原子初始化，后者拒绝 GC。已初始化但删除了最后一张实时表的实例仍须执行 GC。测试须分别覆盖全新空实例、部分元数据缺失及删最后一表。

Slice 2A 的列存 RESTORE 和列快照分支输入必须明确拒绝，不能转到旧行复制路径。四级原子列存 RESTORE、结果保存来源及官方 TPCH 验收属于 Slice 2B。

`named` 根还保存 `private_row_count`、`private_overlay_count` 和 `private_digest`。摘要为 SHA-256：先按行 ID 顺序处理行，再按块 ID、偏移顺序处理覆盖；每项依次输入类别字节（行 0、覆盖 1）、JSON 值长度的 u64 大端编码及该值的紧凑 JSON 字节。空集摘要为 SHA-256 空串。读取和重开均校验计数和摘要；绑定根后只有解除根的同一事务可以删除私有差量。覆盖必须与冻结目录中对应冷块槽位的隐藏 `ROW_ID` 一致。尚不支持前像记录，v88 打开遇到任何 `0x0c` 记录均拒绝。

## 放行条件

实现前须完成以上对象清单、事务内私有写入、维护锁序和格式升级方案的代码级验证。验收覆盖热、冷及冷热墓碑混合布局，四种 scope、跨租户拒绝、更新删除和 DDL 后的历史读与恢复、多来源查询、回滚、重开、压实与 GC 共存、故障注入、提交前后进程强杀、格式损坏及保存结果重扫。进程强杀不等同于真实断电；未完成测试前不宣称持久化或 MO 兼容。
