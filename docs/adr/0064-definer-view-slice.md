# ADR 0064：事务目录中的定义者视图子集

日期：2026-11-11。状态：已实施有限子集，完整视图及安全模式未完成。

后续调用者视图和视图 SELECT 有限转授分别见 [ADR 0065](0065-invoker-views.md) 和 [ADR 0075](0075-view-select-grant-option.md)；本记录其余内容保留当时状态。

固定 MO [`build_ddl.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L47-L180) 保存视图查询、创建时数据库和安全身份；[`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5263-L5355) 对嵌套视图逐层选择定义者或调用者权限。原始 `view/view.test`、`zz_accesscontrol/grant_view.sql` 和 `grant_view_nested_security.sql` 覆盖查询、底层对象、角色、元数据与安全模式。继续参考 [MySQL CREATE VIEW](https://dev.mysql.com/doc/refman/8.0/en/create-view.html) 和 [PostgreSQL CREATE VIEW](https://www.postgresql.org/docs/current/sql-createview.html) 对视图和底层对象分别授权的做法；MO 的具体创建时校验不能机械套用任一竞品。

隔离 MO 4.2.8/JDBC 实验表明，没有底表 SELECT 的角色可以创建视图，但有视图 SELECT 的读取者要受定义角色当前底表权限约束：撤权立即拒绝，恢复后再次可读；底表更改即时可见。定义角色删除后读取拒绝，同名重建不会恢复旧授权；删除创建用户本身不删除其角色的视图。视图创建者没有独立 DROP VIEW 授权时不能删除。单独实验还确认精确 `ON TABLE db.view` 可授权该视图，而表和视图的通配范围互不混同。镜像和固定源码是否同版 Unverified；这些实验不比较完整元数据，不是官方原始 case 的替代。

复用 redb 事务、现有绑定/执行器及角色继承，不引入 SQL 解析器、存储引擎或权限库。库和表共用的目录里记录视图列定义，独立表保存查询、创建时当前库及不可重用的定义角色 ID；另存视图 SELECT 授权，避免表通配授权误放行视图。创建、删除以及角色、库、租户清理和权限记录都在同一写事务中；读取在同一快照逐层展开并重新检查定义角色当前权限，保留动态数据。系统或租户管理员定义的视图沿用该租户管理员身份；不依赖已删除的创建用户。嵌套深度上限 32；依赖列名或类型变化时明确拒绝，避免静默返回错误结果。查询及表达式仅覆盖现有执行器可绑定的部分。

首次有效创建视图或授予视图 SELECT 将存储升级至 v34；启动时检查定义、角色、租户、目录和授权的对应关系，损坏或缺失时拒绝打开。真实 v33 程序生成的数据经新版读取、建视图、授权、重启查询，旧 v33 程序拒绝打开 v34。升级前需要一致备份；不支持在线降级，也未验证通用迁移/回退。创建和删除的提交前后注入故障及子进程强杀通过；首次故障恢复测试发现 redb 写事务重复打开同一表，修复为复用已打开的表后通过。实际断电、磁盘满和大规模数据未测。

隔离 42 步完整行值对照在先前基线有 24 处差异，本阶段余 1 处：删除底层视图后，上层查询返回的错误码和文本不同；28 步范围和 19 步定义角色生命周期对照无差异。无未执行；后两组仅比较状态、错误码、SQLSTATE 和首值，均不比较元数据。初次 `make check` 因写入模块反向引用引擎形成依赖环失败，已把格式升级调用交还引擎并复测；初次 clippy 的优先级告警也已修复。详细原始回归和机器记录见[原始回归](../mo-regression.md#定义者视图对象阶段复测)。

目前不支持 `view_security_type` 的 INVOKER/显式 DEFINER 设置、视图 ALL、视图 grant option 和非管理员转授、ALTER VIEW、完整 SELECT（包括 JOIN）、SHOW CREATE VIEW、依赖变更后的完整重绑定及全部结果元数据。未支持的功能不作为成功处理；原始三份视图用例仍失败，不能据此宣称完整视图或 MO 替代已完成。
