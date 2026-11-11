# ADR 0062：视图权限与视图对象的边界

日期：2026-11-11。状态：库级授权已实施，视图对象未完成。

固定 MO [`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6150-L6250) 将 CREATE、DROP、ALTER VIEW 作为数据库级权限，[`build_ddl.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L47-L180) 保存视图查询、创建时数据库和安全身份，[授权链](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5263-L5355)逐层处理定义者或调用者。原始 `tenant/privilege/role.test`、`role3.sql` 覆盖三种权限的合法和非法对象类型、通配级别及撤销；`zz_accesscontrol/grant_view.sql` 和 `grant_view_nested_security.sql` 还覆盖视图、底表、角色及多层视图。

[MySQL 视图](https://dev.mysql.com/doc/refman/8.0/en/create-view.html)和 [PostgreSQL 视图](https://www.postgresql.org/docs/current/sql-createview.html)均区分视图权限与底表权限，并支持定义者/调用者安全身份；不直接采用 PostgreSQL owner 转移模型或假定 MySQL 的创建时检查就是 MO 语义。隔离 MO 4.2.8 的 42 步 JDBC 实验中，拥有 CREATE VIEW 的角色在没有底表 SELECT 时仍能建视图；给定义角色底表 SELECT、给另一角色视图 SELECT 后，后者能读取实时底表变化；撤销定义角色的底表 SELECT 后读取被拒，恢复后重新可读。MO 接受嵌套视图，删除底层视图后上层读取失败。镜像与固定源码是否同版 Unverified；实验仅比较状态、错误码、SQLSTATE 和行值，不能代替官方原 case。

现有数据库授权记录的位空间已用完。新增独立的、按租户/库范围/角色键控的视图 DDL 权限记录，复用现有角色继承、对象所有权、转授校验和事务提交，分别保存权限与 grant option；不引入第二套权限引擎。有效授撤在同一事务首次写入时升级存储格式，删除角色、库或租户须同步清理，启动时校验格式、目标和权限位；旧程序须拒读新格式，升级前需备份，不支持在线降级。独立 redb 4.5.0 代码实验验证了提交后重启可见、放弃的批量写不可见、撤权同时去除转授权。实验首次因工作区声明、第二次因 redb 4 的 trait 导入缺失编译失败，修正后通过；它不证明生产代码的崩溃或损坏恢复。

单独 32 步隔离 MO/JDBC 实验验证三种权限的错误对象拒绝、指定库的有限转授、无选项拒绝、上游撤权及已转授权限继续有效，结果无差异、无未执行；并不覆盖所有范围、所有用户/角色及结果元数据。真实 v32 程序创建数据后，新程序读取并完成授撤，重启后数据和转授权仍可用，旧程序拒绝读取 v33。独立用户登录升级实验首次因 JDBC 将合成 Unicode 用户名显示为错误编码而失败，改用 ASCII 登录用户后通过；是否为驱动或网关问题未核实，不把该失败算作 Unicode 登录通过。批量授撤在记录、提交前后分别注入故障并强杀，恢复符合提交边界；首次测试误用了 public 默认角色，显式选择角色后通过。实际断电、磁盘满及完整在线回退未测。原始用例与补充实验结果见[原始回归](../mo-regression.md#视图数据库权限阶段复测)和[机器记录](../../experiments/results/2026-11-11-view-ddl-grants-macos-arm64.json)。

视图对象本体与数据库级授权是不同能力，授权记录本身不代表 CREATE VIEW 可执行。对象实现必须保留真实动态查询、共享命名空间、依赖和定义者授权，不能物化旧结果或只返回成功。尚未完成和验证的安全模式、视图类型、跨角色或嵌套情形必须明确拒绝；不能以默认为调用者的权限检查冒充 MO 定义者语义。
