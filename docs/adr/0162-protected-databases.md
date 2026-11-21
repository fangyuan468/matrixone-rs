# ADR 0162：按账号持久化的 protected_databases 写保护

- 日期：2026-11-20
- 状态：Confirmed（有界变量与保护机制；最终验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 没有 `protected_databases` 定义或直接官方案例。本块以 Matrixflow 默认 `matrixone:4.2.6` 镜像的独立空实例实测和 Matrixflow 调用为事实源，不把该行为归到固定 MO 源码 owner。

独立参考实例确认：变量默认空字符串，GLOBAL 值按账号保存；SHOW 返回 `Variable_name`、`Value` 两列。GLOBAL 写入立即约束已有连接的普通角色，已有连接的 SESSION 回读仍保持连接建立时的快照，新连接读取新 GLOBAL。原始列表保留大小写和空格，数据库匹配 trim 且大小写不敏感。SET SESSION、无作用域 SET 和普通角色 SET GLOBAL 返回 20101；非空列表不能直接通过空串或 DEFAULT 清空。普通角色即使拥有 ALL 也只能读取保护库，管理身份仍可执行 DDL/DML 和管理探针。GLOBAL 值、账号隔离和保护效果经重启保持。参考容器已停止并删除。

Matrixflow `moi/pkg/components/database/account.go` 与 `moi/pkg/dao/upgrade/v1_0_0/upgrade.go` 使用 SHOW 读取原列表、查重后追加，再 SET GLOBAL 写回并回读验证。`menu_workspace_users_test.go` 要求普通产品角色可读保护库、写入被拒绝，普通库仍可写，管理连接可创建和删除探针表。

## 决策

`engine/protected_databases.rs` 同时负责变量 SQL、租户持久值、内存 GLOBAL 快照和写保护鉴权。独立 redb 表 `protected_databases_v1` 以 tenant ID 为键保存非空原始列表，首次非空 SET 将最大存储格式升至 v71。空实例和空赋值保持原格式；打开时校验表存在性、格式版本、非空值、长度和租户归属，损坏、降版或孤儿值拒读。首次升版复用现有格式初始化 owner，保证后续账号、索引和 IVFFLAT 读取所需元数据完整。

SET GLOBAL 在一个写事务内更新租户值和格式版本，提交后发布 Engine 的 GLOBAL map；故障注入和子进程强杀覆盖 commit 前后恢复。并发 SET GLOBAL 在等待数据库写许可时不持有 GLOBAL map 锁；取得许可后重新读取并校验当前值，提交后在同一写许可内发布 map。该顺序避免持写者读取 GLOBAL 的会话与等待写者的 SET 形成循环等待，同时保证缓存发布顺序与提交顺序一致。DROP ACCOUNT 在同一账号删除事务清理持久值，提交后清理内存值，重建账号不会继承旧保护列表。普通执行的 SHOW/SELECT 变量和 SQL PREPARE 使用同一 Session 快照与最新 GLOBAL 事实源。仅接受 Matrixflow 使用的精确 SHOW LIKE 和 GLOBAL 字符串列表赋值；SHOW/SET 共用首个有效 token 分派，允许语句主体前的 `/* */`、`--`、`#` 注释，prepare/参数、主体中的注释和显式事务中的 SET 明确拒绝。

保护检查接入现有普通角色 `roles::authorize` 路径，在临时 CREATE 豁免之后执行。CREATE/ALTER/INDEX/VIEW/DROP/TRUNCATE、INSERT/UPDATE/DELETE 和 DROP DATABASE 都以解析后的真实数据库名为目标；多目标 UPDATE/DROP 继续由原鉴权 owner 分解。零行 UPDATE/DELETE 也在执行前拒绝。SELECT、临时 CREATE 和 CREATE DATABASE 保持原权限语义。管理身份的 principal 为空，沿用现有管理员鉴权边界。

无新增依赖、wire、ABI 或 spill；ABI 14、feature bits 31 不变，最大存储格式为 v71。

## 保留边界

本块不实现通用 GLOBAL 变量持久化框架，也不扩张其他变量。保护列表是 Matrixflow 所需的数据库名列表，不承诺任意表达式、完整 MySQL SET 语法、跨 Engine 进程协调或列表内容的额外规范化。固定 MO revision 与该变量的版本来源仍未确定，4.2.6 实测差异单独留档。

## 验证要求

集中测试覆盖 MOI 两条读改写路径、重复添加、账号隔离、已有/新连接回读、SESSION/GLOBAL 标题、拒绝清空、普通角色与管理探针、普通库写入、零行写入、DROP ACCOUNT 清理、重开和损坏元数据。库内测试覆盖 READ COMMITTED 写者占用期间 SET GLOBAL 的缓存锁边界，以及 commit 前后的可恢复故障和子进程强杀。

最终运行相邻账号/角色/变量/PREPARE 回归、全目标 Clippy、release build、inventory 和静态检查；以第 92 块冻结程序采集 `system_variable/system_variables_new.sql` 基线，再用本块同一冻结候选串行回放并逐语句比较成功 SQL 与完整错误块。官方文件没有直接 protected_databases 案例，MOI 原形状由 Rust 集成测试验收。
