# ADR：Data Branch 表创建的物理历史基点

状态：实现中；范围仅为同租户当前数据库内的 `DATA BRANCH CREATE TABLE dst FROM src`。

参考 MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/frontend/data_branch.go::dataBranchCreateTable`、`clone.go::updateBranchMetaTable`、`data_branch_snapshot.go::createBranchProtectSnapshot` 和 `docs/design/data_branch_protect_snapshot.md`（Apache-2.0）。MO 在同一后台事务中克隆、按表 ID 记录父子边及时间点、创建不可见的保护快照。此实现用内部命名空间中的独立物化表保存创建时源内容，不依赖旧表名存活；每条边持有自己的副本，不暴露为用户快照。保护副本不回收，直到未来实现子树生命周期管理。

单个主存储写事务包含目标目录、行和索引、副本及边记录；自增序号仍按 ADR 0172 使用独立自治 sidecar，失败可能留下不可达序号。边记录包括租户、父子表 ID、语句开始时钟时间和保护表的位置；该时间仅是记录标签，不等同 MO 的事务物理 clone timestamp，历史内容以事务内的物理副本为准。表删除重建不改变旧边身份。分支元数据使用格式 v81，并在启动校验边和保护表。若从旧库直接创建分支，同一事务初始化 v80 全文索引的元数据。单独创建全文索引仍只升到 v80；格式 v80 无需分支元数据。显式事务及关闭自动提交时在写入前拒绝；目前仅管理员、普通持久主键表可用。无跨库、跨账号、历史时间、diff、PITR、保护副本回收或完整 MO 兼容承诺。

固定 MO `pkg/frontend/feature_limit.go` 还检查可配置的账号分支额度，普通账号默认 50；本阶段没有实现该额度或 `mo_branch_metadata`/`mo_snapshots` 的对外目录投影，是明确的兼容差异。

## 直接父子 MERGE（2026-11-25）

在同一个自动提交写事务中，根据源、目标表 ID 查找直接父子边，核对租户及保护表 ID，以创建时物化的保护表作为三方差分基点；名称只用于解析当前表，不能代替身份。双方独立变化的主键分别保留，双方最终行不同且均偏离基点时在任何行写入前报冲突；双方最终行相同视为无操作。差分经现有写入 owner 检查唯一索引并共同维护行、索引及 Rocks 派生列目录。冲突或执行中失败回滚整笔主存储事务。

当前限制：仅当前数据库、管理员、自动提交、直接父子、完全相同的字段与普通索引、单整数主键及整数／文本字段；明确拒绝临时表、订阅、外键及被外键引用、自增、特殊索引、预备语句、其他冲突选项和复杂类型。自增计数器位于自治 sidecar，不能与主存储一同回滚。尚无多层或兄弟 LCA、无 LCA、DIFF 和历史变更流语义；按最终状态比较可能不同于 MO 对中间写入／删除事件的处理。使用分支已有的 v81，未新增格式版本。

对照固定 MO `pkg/frontend/data_branch.go::handleBranchMerge` 默认 `CONFLICT_FAIL`、`diffMergeAgency`、`decideLCABranchTSFromBranchDAG`，及 `data_branch_hashdiff.go::diffDataHelper` 和官方 `test/distributed/cases/git4data/branch/merge/merge_1.sql` 直接父子用例；非完整 MO 兼容。

## 多层路径的保守合并（实现中，2026-11-26）

沿持久表 ID 的父边寻找最近共同祖先；仅在两条路径上的所有边保护表具有相同字段、普通索引定义和逐行内容时，以该共同内容作为基点执行现有三方合并。沿途任一保护副本不同则拒绝，因为祖先在不同 clone 点的变化不能由单一基点安全表达；无共同祖先也仍拒绝。该限制包括某些 MO 能合并的分支。保护表继续保留，未新增格式或回收；调用现有事务及行写 owner，不单独提交。逐行最终状态比较仍不能证明与 MO 变更流完全等价。

依据固定 MO `pkg/frontend/databranchutils/branch_dag.go::FindLCA`、`pkg/frontend/data_branch.go::decideLCABranchTSFromBranchDAG` 与 `pkg/frontend/data_branch_types.go::tarLCASnapshot`/`baseLCASnapshot`（Apache-2.0）；MO 对两条路径分别使用 LCA 的 clone 时间，不能将较晚 clone 的内容当作两侧共同基点。

## 复合键和 DIFF 候选（实现中）

合并与差异共用目录校验、主键编码、共同祖先和受保护基点的行比较；复合主键按已有 `primary_row_key` 生成身份，写回仍使用既有写事务与索引 owner。DIFF 走同一读视图，按主键输出两侧 INSERT/UPDATE/DELETE；无共同祖先按双方现存行做 INSERT 差异。仅支持可安全按现存行比较的相同表结构；历史事件、不同 clone 基点、快照限定符、其他输出选项和不支持的类型明确拒绝。该最终状态子集并不覆盖 MO CollectChanges 的所有历史事件或冲突语义。

参考固定 MO `pkg/frontend/data_branch.go::handleBranchDiff`、`data_branch_hashdiff.go::hashDiff`/`hashDiffIfHasLCA`/`hashDiffIfNoLCA`、`data_branch_output.go::satisfyDiffOutputOpt`（Apache-2.0）。

## 无共同祖先的合并（实现中）

无共同祖先时沿用空基点比较：源表独有行插入目标，相同行不重复写，目标独有行保留；同主键不同值按照默认冲突策略整笔拒绝。删表重建后的新表按新身份处理，不沿用旧表的分支关系。源和目标均无可用共同保护基点时，此规则对应固定 MO `data_branch_hashdiff.go::hashDiffIfNoLCA` 和 `checkConflictAndAppendToBat` 的默认 `CONFLICT_FAIL`；沿用当前最终状态与类型边界，不能推断完整历史流等价。所有写入仍由既有单事务 owner 执行。

## 行冲突策略与 DIFF 输出（实现中）

在已有同一事务视图的有界最终状态差分上，对双方均有不同变化的主键按默认 FAIL、SKIP 保留目标、ACCEPT 应用源端变化处理；其余键继续处理，所有 delta 仍先计算后由现有写 owner 在同一事务提交。冲突信息使用表名、行操作和主键值，复用存储键类型的值格式；不将内部编码暴露给 SQL。快照时点不同、更新后还原和重复写入等历史事件仍无法由最终状态判定，维持拒绝或限制说明，不能声称完整 MO 事件冲突兼容。

DIFF 的 COLUMNS、OUTPUT COUNT、SUMMARY 和 LIMIT 使用同一次行比较的结果，SUMMARY 按来源侧而非表名计数；投影保留所选列顺序并去重，排序使用完整主键。LIMIT 当前排序后截断，固定 MO 在流式收集时截断后排序，子集选择与零值行为仍有差异。历史输入保留管理员门槛；普通现态输入按下节检查两侧表权限。未支持的文件输出仍显式拒绝。按固定 MO `pkg/frontend/data_branch_hashdiff.go::hashDiffIfHasLCA`、`checkConflictAndAppendToBat` 及 `data_branch_output.go::satisfyDiffOutputOpt`、`resolveProjectedIdxes`（Apache-2.0）核对；无新增持久格式或事务 owner。

## 普通现态表的只读 DIFF

固定 MO `pkg/frontend/data_branch_privilege.go:205–224,460–505` 检查两侧表的 SELECT 权限。普通 DIFF 在同一个租户读视图内解析可选库名、校验两侧可见性和角色授权、扫描并比较行；普通输出的标签使用短表名，SUMMARY 使用显式限定名以区分跨库同名表。列存服务中已开始的事务拒绝 DIFF；`autocommit=0` 时第一条 DIFF 按普通读取规则打开事务，后续 DIFF 要等提交或回滚。旧行存路径保留现有事务快照行为。

列存扫描复用存储层读接口，两侧物化共用扫描字节预算，并保留取消检查。历史绑定继续沿用已有身份、授权及读边界；临时表、订阅、系统库、列存 CREATE/MERGE 和输出文件仍在本批范围之外。公开比较仍以最终状态为准。固定 MO `data_branch_output.go:582–617` 直接构造协议字段，合成文字列为 VARCHAR，表字段用现有类型转换，宽度和字符集为零，数值保留 unsigned 标志。Rust 通过现有 JSON 结果列传可选的直接输出元数据样式，Go 执行字段映射；普通 SQL 列和单元格编码保持原样。旧网关忽略可选字段且仍能编码相同的行值，继续返回此前的元数据。持久格式、提交和写入路径保持原样。

## 各分叉点的有界状态比较（实现中）

沿表身份分别寻找从最近共同祖先到两个端点的第一条边；各边的保护表分别是对应侧 LCA 克隆点状态。若一侧就是 LCA，两侧均使用另一侧第一条边；若两条边不同，按边子表持久 ID 确定先后并以较早副本作为共享前缀，分别读取并校验两个副本后，当前比较只保留较早的共享前缀；尚未保留 MO 按侧的 tombstone 历史探针。此顺序仅适用于 v81 当前创建契约：子表 ID 由主存储写事务分配，目标、保护表及边在同一单写者事务提交，既有对象 ID 不重用；不使用墙钟推测顺序。所有沿途保护表仍在同一视图内按 ID、schema 检查，缺失或损坏直接失败。端点与共享前缀的最终状态比较覆盖可观察的继承变化，但不是逐事务事件流，不能判定中间修改后还原或重写等事件。不可证明这些条件的其他历史格式仍需拒绝；不引入新存储版本或 GC。

参照固定 MO `data_branch_types.go::{tarLCASnapshot,baseLCASnapshot}`、`data_branch.go::{decideCollectRange,buildSideCollectRange}` 与 `data_branch_hashdiff.go::hashDiffIfHasLCA`（Apache-2.0）。现有行写、索引、提交与历史捕获 owner 不变；命名快照需要源表身份和时点绑定，另行验证。

## 命名快照来源（实现中）

命名快照在物化事务中记录各表的源租户和持久表 ID，并从全局对象 ID 序列显式预留快照顺序标记；该标记只表示单写者事务顺序，不表示墙钟或通用历史时间。分支边持有实际来源的标记，保护表复制指定快照的内容，不能使用当前同名表或新分支 ID 代替来源。v81 直接克隆边升级到 v83 时，在同一事务中将其单写事务内 child ID 顺序显式写回；v83 缺顺序字段则拒绝，不能误当作旧边；缺来源身份或顺序的旧快照不能用于分支，已有 SELECT 和恢复仍可读取。新增字段由格式 v83 门控，旧二进制须拒绝；启动时验证字段及副本映射，删除快照不删除已创建分支的保护表。每侧快照独立解析，租户隔离与已有 bind 共用。按最终状态比较仍无法还原中间变更或 MO 按侧事件，不承诺完整历史冲突语义。PITR policy、codec、事务提交和版本回收不在此处复制。

## 无共同祖先的无主键 DIFF（候选）

固定 MO `data_branch_hashdiff.go::hashDiffIfNoLCA`、`diffDataHelper`（Apache-2.0）将 fake PK 表按所有可见列逐项配对；相等重复行逐个抵消，而非去重。对于无共同祖先、结构等价且字段限整数和 VARCHAR 的无主键表，本候选在同一读视图中比较行的多重集，输出每侧未配对的 INSERT；快照沿用原身份和租户检查。此路径不推断行身份、更新或删除事件，也不写入数据。无主键 CREATE、MERGE 和有共同祖先 DIFF 仍拒绝：现有本表局部隐藏键会在克隆后跨表碰撞，尾部删除后也可复用，不能作为持久跨分支身份或替代 MO 的 fake PK 与 tombstone。其他类型保守拒绝；不新增存储格式或事务 owner。

## 无主键身份与事件的设计约束（未实现）

固定 MO `data_branch.go::getTableStuff` 对 fake PK 暴露可见列，`data_branch_hashdiff.go::hashDiffIfHasLCA` 分别使用 `tarLCASnapshot` 和 `baseLCASnapshot` 查找两侧 tombstone 的历史行，并保留删除是否由更新展开的区别；无共同祖先的可见行多重集不能用于判断共同祖先行身份。MO 的克隆按源快照建立关系，`disttae` 的 change handle 提供 rowid、提交版本与 tombstone。本树的 `storage::clone_rows` 复制局部键，`next_row_id` 则按各表尾部分配且尾部删除后可重用。仅在克隆时保存局部键，或用当前值与基点相等推断未修改，均不能证明跨分支身份或逐侧事件。

候选需要在主写事务内为每个存活行建立不可重用的稳定身份，并在更新、删除和重插入时保留可区分的事件；克隆、保护副本和命名快照必须在同一一致性视图复制身份与对应 fork 标记。恢复、重建、批量导入、ALTER、TRUNCATE 和分支 delta 也须经同一 owner 或在写前拒绝。比较和应用须使用身份定位目标实际物理键，不能把源物理键当作目标键；按侧 fork 的事件范围、不可读历史和 GC 截断均须显式校验，不能从端点恢复事件。对旧库可在受控的单写事务内为当前行建基，但此前产生的快照或分支若没有可证明的源身份和序位，不能通过同名表、相同行值或复用的物理键迁移，必须拒绝有关操作。

身份设计还须区分逻辑行与行版本：固定 MO `data_branch_hashdiff.go::buildHashmapForTable` 说明 fake PK 每个行版本唯一，更新产生旧版本 tombstone 和新版本；`findDeleteAndUpdateBat` 调用 `handleDelsOnLCA` 按各侧 fork 状态解析删除，且使用 rowid 区分相同值的不同物理行。候选不能把一个永久逻辑行 ID 当成充分的版本或事件记录；至少须能关联更新前后版本、区分更新产生的删除与独立删除，并在各侧已证明完整的范围内有序读取这些记录。提交顺序及事件记录须由既有事务和历史 owner 原子维护；同事务多次写入的折叠规则须对照实际 MO 行为验证，而非由本 ADR 推定。未能证明历史连续或 fork 引用可读时必须在计算 delta 之前失败。

当前可定位的遗漏入口包括 `write::execute_generation_load` 的 generation 发布、`write::execute` 的 TRUNCATE 范围删除、`storage::clone_rows` 和 `snapshots::clone_table` 的副本复制；仅在 `write::apply_referential_writes` 记录不能覆盖它们。保护副本及快照持有的版本和事件范围必须计入未来 GC 引用；若恢复、导入或 DDL 无法维护同一契约，应在任何副作用之前拒绝受保护表的操作。此处不指定新持久 key 编码或已分配格式号，待双后端事务与 PITR 生命周期合流时据实确定。

如需要持久格式，暂以本隔离树 v84 为候选编号，并非已分配版本：旧 reader 必须拒绝，启动须校验版本、身份唯一性、映射和引用；升级、身份分配、目录和行变更必须原子提交且有失败及强杀证据。内存与事件扫描应有 `MAX_SCAN` 等明确预算、取消检查及超限失败，保护副本、命名快照、分支边和 PITR 保留引用须先定义可达性，不能在任一消费者仍需历史时回收。不得复用或覆盖并行 PITR e45569e 的 v5 生命周期及 branch_metadata owner；合流前协调版本号、迁移顺序、事务写入与历史捕获、GC 和恢复接口。以上为待验证约束，不开放 SQL 形状，也不声明新的持久格式已实现。

分支边的记录类型与表定义统一由 `branch_metadata` 拥有；保留现有 v81 字段及 v83 `clone_order` 的严格解码和校验，持久字节和升级门槛不变。并行 PITR e45569e 同名 owner 的严格解码器尚无 v83 字段，合流时须保留这里的 v83 字段与校验，再将其保护 DDL 调用并入同一 owner。此整理不引入无主键身份、事件、PITR codec 或新存储版本。
