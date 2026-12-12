# ADR 0169：Publication / Subscription 与只读订阅目录

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/frontend/publication_subscription.go` 中把发布定义、候选订阅和实际订阅记录在共享目录中，并把订阅数据库解析到发布者的实时表。Matrixflow 使用 CREATE/ALTER/DROP PUBLICATION、CREATE DATABASE FROM PUBLICATION、8 列 SHOW PUBLICATIONS、9 列 SHOW SUBSCRIPTIONS ALL，以及 `mo_database`、`mo_account`、`mo_subs`、`mo_tables` 的联合目录查询。

本块交付同一事务快照内的发布定义、实际订阅、动态候选订阅、跨账号实时 schema/行读取和订阅库只读边界。仅账户管理员可以执行发布订阅 DDL；禁止自订阅、发布系统库或订阅库。`ACCOUNT ALL` 在读取时覆盖之后创建的账户。发布删除后保留实际订阅并显示状态 2，取消授权显示状态 1，重新发布或授权可恢复状态 0；未绑定本地数据库的候选记录在发布删除或取消授权后消失。

## v75 持久格式与事务

主库最大格式升至 v75，新增 `publications_v1` 与 `publication_subscriptions_v1` redb 表。发布记录按发布租户和规范化发布名索引，保存源库、表列表、目标账户、注释及创建/更新时间。实际订阅按订阅租户和本地数据库名索引，保存发布租户、发布账号名、发布名和订阅时间。本地数据库仍拥有现有 DATABASES/DATABASE_IDS 身份，发布者表和行不复制到订阅租户。

首次发布或订阅通过现有完整格式初始化链升至 v75。旧格式没有这两张表并返回空目录；v75 校验表存在性、记录大小、键、租户、名称、时间和记录形状，损坏记录 fail-closed。DROP DATABASE、DROP ACCOUNT、ALTER、显式事务 COMMIT/ROLLBACK 和自动提交均修改同一 redb 事务；旧 reader 由现有版本门禁拒绝 v75。ABI 14、feature bits 31、64 列和 16 MiB 扫描/写集预算不变，无新增依赖。

## 读取、写入与目录边界

`View` 只在 schema、表清单和行读取边界解析订阅映射。订阅解析所需的事实类型和只读 helper 位于不依赖 `engine` 的 `publication_storage`，租户键由独立 `keys` owner 生成，避免底层存储反向依赖 SQL 引擎。解析成功后在当前 Read/WriteTransaction 中使用发布租户键，因此 RC/RR、未提交发布者变更和回滚保持原事务语义。写路径仍使用本地键，订阅库中的 DML、DDL 和 LOAD 在目标分类阶段统一拒绝，LOAD 不开始文件或网络 I/O。DROP SUBSCRIPTION DATABASE 复用普通 DROP DATABASE，并在同一事务删除映射。

`mo_pubs`、`mo_subs` 使用动态 13/12 列投影。SHOW 从同一事实生成固定 8/9 列；非正常状态隐藏源库、表、注释和发布时间。`mo_database` 保留订阅库的本地账号和数据库 ID；`mo_tables` 为有效订阅追加发布者当前表身份，以本地订阅库名和订阅账号投影。全库订阅的表列表保持 `*`，Matrixflow 可继续使用发布者表指纹。源表新增、删除和数据变化不经过缓存。

## 第 101 块分派补充

Matrixflow 租户连接器在 SQL 主体前添加 `/* cloud_nonuser */`。自定义分派器与账号、授权入口使用同一词法边界：主体前注释不参与语句识别，主体开始后的注释继续返回 1235。该变化只修复语句归属，不放宽发布订阅语法、PREPARE、参数、权限或存储格式。

## 验证要求

集中测试覆盖 DDL/readback、8/9 列形状、动态 `mo_pubs/mo_subs`、Matrixflow 原 JOIN/聚合查询、跨租户实时读取、表子集、事务快照与回滚、只读拒绝、状态 0/1/2、ACCOUNT ALL 后建账户、重开、DROP 清理、损坏格式和旧 reader 拒绝。验证故障注入及子进程强杀后的原子性，保留真实失败。

最终运行受影响 Rust 目标、扩大 Clippy、release build、inventory 和静态检查；在同一冻结二进制上串行回放五份未修改的 publication_subscription 官方文件并逐语句比较。真实 Matrixflow 进程启动留到第 101 块，容器与性能验收分别留到第 102、103 块。

### 2026-12-13  订阅库列表示图

固定 MO 的 pkg/sql/plan/build_show.go 在构造订阅库 SHOW TABLES 时排除视图。只对列名清单应用这个条件，源库的 SHOW TABLES、订阅映射、直接关系解析及其权限检查保持独立。沿用当前事务快照、发布表范围与本地列名。撤回该显示过滤无需修改持久数据。
