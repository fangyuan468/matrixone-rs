# ADR 0166：REFERENCE、INDEX 与 SHOW TABLES 转授选项

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 将 REFERENCE、INDEX 和 SHOW TABLES 作为独立权限，允许分别携带 `WITH GRANT OPTION`。INDEX 与 TABLE ALL、TABLE OWNERSHIP 共同控制 CREATE/DROP INDEX；SHOW TABLES 与 DATABASE ALL、DATABASE OWNERSHIP 共同控制目录可见性。Matrixflow 的角色初始化会组合授予 SELECT、INSERT、UPDATE、DELETE、TRUNCATE、REFERENCE、INDEX，数据权限路径会按配置为 SHOW TABLES 添加 grant option。

本块复用第 74、96 块的单项表权限转授和动态目录机制，不建立第二份授权真相，不扩张 CREATE DATABASE、CONNECT 等没有当前生产证据的 grant option。

## 持久格式与执行决策

主库最大格式升至 v73。`table_extended_grants_v1` 的低位 1、2、4 分别表示 TRUNCATE、REFERENCE、INDEX，对应本地作用域位仍为 `bit << 4`；公开授权位依次保持 32、64、128。`table_data_grant_options_v1` 直接使用同一组公开位保存各权限的转授选项。v42–v72 只允许 TRUNCATE 位，v73 才允许 REFERENCE/INDEX 及其本地位；未知位、无实际授权的 option 和错误作用域继续 fail-closed。

数据库非 account 作用域的位 128 表示 SHOW TABLES grant option，依赖实际 SHOW TABLES 位 2；account 作用域不使用该位。只有首次写入 SHOW TABLES grant option 或 REFERENCE/INDEX 授权形状时升至 v73，普通 SHOW TABLES 和既有授权保持原格式路径。写 v73 前通过第 96 块的完整格式初始化入口准备所有早期 reader 依赖；v72 及更早 reader 拒绝新格式。

SQL 分类、普通角色转授预检、授撤权持久化、角色继承和动态 `mo_role_privs` 共用这些位。CREATE/DROP INDEX 接受直接或继承的 INDEX，保留 TABLE ALL 和物理 ownership；REFERENCE 在固定 MO 当前执行分派中没有独立语句判权入口，本块交付其授权、转授、撤权和目录事实。SHOW TABLES 继续由既有执行授权控制真实表目录结果，不用静态成功回复代替。

普通角色只能转出自己直接或继承获得且带 option 的权限，或由 TABLE/DATABASE ALL、ownership 获得的等价授权；组合权限缺少任一项时整句失败。REVOKE 清实际权限及其 option，不级联撤销已经转出的授权。对象、角色和账号删除沿用现有同事务清理。

第 101 块 fresh MOI 验收将同一组合规则扩展到数据库作用域的逗号权限列表：`CREATE/DROP/ALTER TABLE`、`CREATE/DROP/ALTER VIEW` 和 `SHOW TABLES` 与单项授权共用分类和位图。全部目标角色、权限、数据库存在性和调用方权限在任何授权写入前完成校验，随后在同一 redb 事务逐项写入并只提交一次；任一权限失败不留下部分授权。具体数据库、`*` 和 `*.*` 使用既有作用域，`ON ACCOUNT` 与单权限形状不变。

无新增依赖、wire、ABI 或 spill；ABI 14、feature bits 31 不变。

## 验证要求

集中测试覆盖 Matrixflow 原组合授权、REFERENCE/INDEX/SHOW TABLES 独立及组合转授、继承角色、重复授权去除 option、撤权、重启、真实 CREATE/DROP INDEX 和 SHOW TABLES 可见性、目录 ID/层级/option、对象及角色清理、多租户隔离。格式测试覆盖 v73 重开、v72 新位拒绝、未知位、孤儿 option 和旧 reader 条件测试；共享检查点故障/强杀回归继续覆盖授权事务原子性。

最终运行受影响 Rust 测试、相邻 role/index/catalog 回归、全目标 Clippy、release build、inventory 和静态检查；以第 96 块冻结二进制为基线，用同一冻结候选串行回放未修改的 `zz_accesscontrol/grant_privs_role.sql` 与 `dml/show/show6.sql`，逐语句比较成功行和完整错误块，保留所有独立失败。
