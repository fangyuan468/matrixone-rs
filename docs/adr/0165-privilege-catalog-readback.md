# ADR 0165：同事务授权目录与物理 creator

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `mo_user_grant`、`mo_role_grant`、`mo_role_privs` 是授权执行与 Matrixflow 权限协调共同读取的目录。Matrixflow 还分别通过 `mo_database.owner`、`mo_tables.owner` JOIN `mo_role.role_id` 识别物理 owner。目录必须读取当前事务中的既有身份、membership、角色继承、授权位图和对象 ID，不能维护第二份授权真相。

## 决策

三个目录作为虚拟系统表投影现有 redb 表。用户目录合并持久用户默认角色、显式 membership、public 隐式授权及实际存在的 root/账号管理员；显式 `false` membership 抑制默认角色。角色继承目录直接读取既有边和 grant option。权限目录按 MO 固定 ID、名称和占位层级解码 account/database/table/view/ownership 与 VIEW SELECT 位图；`granted_time` 和操作者 ID 没有持久事实，保持 NULL。account 与 `*.*` 对象的 `obj_id=0`；table/view 的裸 `*` 和 `d.*` 使用数据库 ID，精确数据库使用 `DATABASE_IDS`，精确表或视图使用 `Schema.id`。

第 101 块 fresh MOI 验收补充初始管理员的自定义角色授权。普通用户和角色的持久 ID 从 1 开始，因此非系统租户的 membership 以保留用户 ID 0 表示该账号唯一初始管理员；目录仍投影 MO 外部用户 ID 2，并始终保留内建 `public/accountadmin` 行。自定义角色及其 grant option 直接读取同一 membership/options 事实，撤销、DROP ROLE 和 DROP ACCOUNT 沿用既有清理。系统租户 ID 0 与普通用户目录语义不变，管理员登录和角色切换边界不扩张。

新形状由格式 v77 门控。首次给初始管理员授撤自定义角色前，在同一写事务准备 v76 及更早全部格式依赖并升级；v76 或更早版本中的保留键、缺少对应 `account_admins_v1` 身份的 membership、无效角色和 grant time 均在重开时拒绝。普通用户授权不触发 v77。角色目录和 grant-time 校验共享同一 redb 管理员表句柄，避免重复可变打开。

`ownership` 授权与物理 creator 是两种事实。格式 v72 在 `object_owners_v1` 的 marker 中增加 bit3（值 8）表示 creator；新 DDL 在已有 authenticated role 时写入 `1|8`。后续显式 ownership grant 保留 creator 位，撤销时只清 grant/origin/option 位，creator-only `8` 合法但不表示 ownership 权限。精确数据库、表和视图记录允许 creator 位，通配和显式 view/table alias 记录不允许；v71 及更早版本出现该位、同一对象出现多个 creator 均按损坏拒绝。旧记录没有 creator 位时 owner 保持 NULL，不按角色 ID 猜测。内部无 principal 的管理会话继续写入 NULL owner。

`mo_database.owner`、`mo_tables.owner` 从 creator 位映射到第 95 块稳定外部 role ID；`creator` 用户字段没有对应持久事实，保持 NULL。public 内部哨兵映射为外部 role ID 1，普通持久角色继续通过 `roles::catalog_id` 加 2。对象及角色删除沿用既有同事务清理。

本块不增加授权副本、外部依赖、wire/ABI 或 spill。REFERENCE、INDEX 和 SHOW TABLES 的普通角色 grant option 留到第 97 块；本块只投影已存在的执行事实和内建角色固定权限。真实 Matrixflow 进程验收留到第 101 块。

## 验证要求

集中测试覆盖三类目录的 schema、默认/显式/撤销 membership、角色继承及 option、account/database/table/view/ownership 的 ID 和层级、同一事务未提交与 ROLLBACK、重启、多租户、对象及角色删除、MOI JOIN/聚合/owner 查询。格式与故障测试覆盖 creator-only、撤权保留 owner、旧格式 bit3、未知位、重复 creator、无 principal 和崩溃原子性。

最终运行受影响 Rust 测试、相邻 ownership/role/relation 回归、全目标 Clippy、release build、inventory 和静态检查；以第 95 块冻结二进制为基线，用同一冻结候选串行回放未修改的 `zz_accesscontrol/grant_privs_role.sql` 与 `tenant/privilege/create_user_default_role.sql`，逐语句比较成功行和完整错误块，保留所有独立失败。
