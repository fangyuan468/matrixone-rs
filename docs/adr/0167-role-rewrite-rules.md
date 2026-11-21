# ADR 0167：角色行列规则与 remap hint

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/frontend/rewrite_rule.go` 中按当前 primary role、直接 secondary roles 及继承角色收集表级 SELECT 改写规则。Matrixflow 在数据权限变更时执行 `ALTER ROLE ... ADD/DROP RULE ... ON TABLE ...`，连接初始化执行 `SET ROLE` 和 `SET enable_remap_hint = 1`，能力探针读取 `@@enable_remap_hint`、`current_role()` 和 `mo_catalog.mo_role_rule`。

本块交付真实规则持久化、目录回读和查询执行，复用第 95–97 块的身份、角色继承、授权及同事务 `View`。`enable_remap_hint` 默认关闭且只属于当前会话；GLOBAL 读写明确拒绝。旧会话、未认证管理会话及 stored SQL 不启用改写。

## 持久格式与事务边界

主库最大格式升至 v74，新增 `role_rewrite_rules_v1` 和 `role_rewrite_grant_times_v1` redb 表。规则键包含租户、稳定角色 ID 和规范化 `database.table` 规则名，值保存原始规则 SQL；时间表复用角色到用户/角色的授权键，值保存秒级 Unix 授权时间。同一角色同一表的 ADD 覆盖旧规则；DROP 缺失角色或规则返回错误。规则只接受无参数 SELECT-like 查询，其他语句在写入前拒绝。

首次 ADD 通过完整早期格式初始化链升级至 v74，并为既有显式授权写入时间 0，保持无法恢复历史时间时的角色 ID 确定性顺序。新增授权及 grant option 变化刷新时间，未变化的重复授权保留原时间，撤权及对象清理删除时间。旧格式没有规则并返回空目录，DROP 最后一条规则不降版。v74 校验规则表和时间表存在性、键和记录形状、租户、角色外键、规则名、SQL 及授权对应关系；缺表、缺失或孤儿时间、旧版本遗留表、坏 SQL 和孤儿角色均 fail-closed，真实 v73 reader 拒绝 v74。DROP ROLE 和 DROP ACCOUNT 在各自事务中清理规则和时间，ALTER ADD/DROP 复用提交前后故障及子进程强杀检查点。

规则及目录扫描沿用取消和本地读预算，每租户最多接受 4096 条。无新增依赖、wire、ABI 或 spill；ABI 14、feature bits 31 不变。

## 角色顺序、合并与查询改写

改写角色顺序为 primary、直接 secondary、继承关系的广度优先遍历并去重。直接 secondary 和每层继承分别按授权时间、角色 ID 排序，与固定 MO 的 `ORDER BY granted_time ASC, role_id ASC` 一致；该顺序只用于 rewrite，不改变既有授权深度优先语义。规则读取与调用方查询编译使用同一 `Session::with_view` 快照，因此 SET ROLE、secondary role 变化、GRANT/REVOKE 和规则变更不经过独立缓存。

同表规则按角色顺序处理。输出列名称和表达式均兼容、没有 DISTINCT/GROUP BY/HAVING/ORDER BY/LIMIT、通配投影、聚合、窗口或子查询等不可合并形状时，使用 `UNION DISTINCT` 合并；其余情况由后一条角色规则生效。表名别名保留，外层排序、分页和过滤继续作用于改写后的派生查询。

实现只改写 `Statement::Query` 中的普通 `TableFactor::Table`，在 Bind 前替换为规则派生表；新引入的规则子查询不再次递归 remap。带 partitions、table arguments、version、ordinality 或 JSON path 的表源保持原状，DML/DDL 不由本块扩张。第 101 块新增 MySQL index hint 后，启用 remap 的表源若带 hint 会在 AST 规范化后显式返回不支持错误，避免把目录提示静默带进规则派生表或绕过既有改写边界；其他 partition 等形状仍沿用第 98 块原行为。目录 `mo_role_rule` 动态投影当前租户、当前事务快照中的真实规则，不使用静态空表或第二份规则副本。

## 验证要求

集中测试覆盖 DDL/SHOW、动态目录及 Matrixflow 原探针和反引号语句、真实行过滤与列投影、primary/secondary/inherited 角色、SET ROLE、成员和继承撤权、ADD 覆盖、DROP 清空、规则合并边界、PREPARE 元数据、重开、多租户和对象清理。角色创建顺序与授权顺序相反、grant option 变化、无变化重复授权、撤权后重新授权及继承授权覆盖 MO 时间优先级。格式测试覆盖 v74 重开、损坏 fail-closed 和真实 v73 reader；共享故障/强杀矩阵覆盖 ADD/DROP 的记录后、提交前和提交后原子性。

最终运行受影响 Rust 测试及角色、目录、授权、会话变量和 PREPARE 相邻回归、全目标 Clippy、release build、inventory 和静态检查；以第 97 块冻结二进制为基线，用同一冻结候选串行回放未修改的 `zz_accesscontrol/role_rule.sql`，逐语句比较成功行和完整错误块，保留所有独立失败。

## 最终验证

冻结 `bin/mors` SHA256 为 `bea3290ea132ffe12a95b15b513fa79f308d7f02a1003d3ddf5c8280f9355831`。28 个 Rust 目标 117 通过、0 失败、15 个条件忽略、1 个既有显式排除；真实 v73 reader 拒绝 v74 的条件测试 1/1，故障/强杀恢复 1/1。全目标 Clippy、release build、inventory、cargo check 和静态检查通过。

官方 `zz_accesscontrol/role_rule.sql` 从 94/42/0/0 变为 136/0/0/0，tester/runner exit 均为 0，达到该选定文件的严格完整通过。新增成功 42，丢失成功、新增错误行、错误迁移和共同错误块变化均为 0。真实 Matrixflow 进程验收仍属第 101 块；完整证据和未运行项目见 `compatibility/results/2026-11-20-role-rewrite-rules-final-audit-macos-arm64.json`。
