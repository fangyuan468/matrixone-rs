# ADR：Data Branch 表创建的物理历史基点

状态：实现中；范围仅为同租户当前数据库内的 `DATA BRANCH CREATE TABLE dst FROM src`。

参考 MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/frontend/data_branch.go::dataBranchCreateTable`、`clone.go::updateBranchMetaTable`、`data_branch_snapshot.go::createBranchProtectSnapshot` 和 `docs/design/data_branch_protect_snapshot.md`（Apache-2.0）。MO 在同一后台事务中克隆、按表 ID 记录父子边及时间点、创建不可见的保护快照。此实现用内部命名空间中的独立物化表保存创建时源内容，不依赖旧表名存活；每条边持有自己的副本，不暴露为用户快照。保护副本不回收，直到未来实现子树生命周期管理。

单个主存储写事务包含目标目录、行和索引、副本及边记录；自增序号仍按 ADR 0172 使用独立自治 sidecar，失败可能留下不可达序号。边记录包括租户、父子表 ID、语句开始时钟时间和保护表的位置；该时间仅是记录标签，不等同 MO 的事务物理 clone timestamp，历史内容以事务内的物理副本为准。表删除重建不改变旧边身份。分支元数据使用格式 v81，并在启动校验边和保护表。若从旧库直接创建分支，同一事务初始化 v80 全文索引的元数据。单独创建全文索引仍只升到 v80；格式 v80 无需分支元数据。显式事务及关闭自动提交时在写入前拒绝；目前仅管理员、普通持久主键表可用。无跨库、跨账号、历史时间、diff、PITR、保护副本回收或完整 MO 兼容承诺。

固定 MO `pkg/frontend/feature_limit.go` 还检查可配置的账号分支额度，普通账号默认 50；本阶段没有实现该额度或 `mo_branch_metadata`/`mo_snapshots` 的对外目录投影，是明确的兼容差异。

## 直接父子 MERGE（2026-11-25）

在同一个自动提交写事务中，根据源、目标表 ID 查找直接父子边，核对租户及保护表 ID，以创建时物化的保护表作为三方差分基点；名称只用于解析当前表，不能代替身份。双方独立变化的主键分别保留，双方最终行不同且均偏离基点时在任何行写入前报冲突；双方最终行相同视为无操作。差分经现有写入 owner 检查唯一索引并共同维护行、索引及 Rocks 派生列目录。冲突或执行中失败回滚整笔主存储事务。

当前限制：仅当前数据库、管理员、自动提交、直接父子、完全相同的字段与普通索引、单整数主键及整数／文本字段；明确拒绝临时表、订阅、外键及被外键引用、自增、特殊索引、预备语句、其他冲突选项和复杂类型。自增计数器位于自治 sidecar，不能与主存储一同回滚。尚无多层或兄弟 LCA、无 LCA、DIFF 和历史变更流语义；按最终状态比较可能不同于 MO 对中间写入／删除事件的处理。使用分支已有的 v81，未新增格式版本。

对照固定 MO `pkg/frontend/data_branch.go::handleBranchMerge` 默认 `CONFLICT_FAIL`、`diffMergeAgency`、`decideLCABranchTSFromBranchDAG`，及 `data_branch_hashdiff.go::diffDataHelper` 和官方 `test/distributed/cases/git4data/branch/merge/merge_1.sql` 直接父子用例；非完整 MO 兼容。
