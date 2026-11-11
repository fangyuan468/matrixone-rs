# ADR 0065：调用者视图与角色链

日期：2026-11-11。状态：已实施有限子集；完整视图与授权尚未完成。

固定 MO [`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L5263-L5355) 在视图链中分别使用调用者和定义者身份；[角色集合检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L7044-L7270)按候选角色验证权限。参考 [MySQL CREATE VIEW](https://dev.mysql.com/doc/refman/8.0/en/create-view.html) 的 SQL SECURITY 与 [PostgreSQL CREATE VIEW](https://www.postgresql.org/docs/current/sql-createview.html) 的 security_invoker 概念；采用 MO 会话设置和角色行为，而不引入新执行器或机械复制竞品的用户身份模型。

隔离 MO 4.2.8/JDBC 实验中，即使启用副角色，把视图权限和底表权限分别授给两个角色也不能读取；初版 mo-rust 错误返回数据。现改为针对每个活跃角色完整检查视图链，定义者视图切换至其持久化角色；全部检查与读取共享事务快照，不缓存嵌套对象授权。修正后 19 步实验状态、错误码、SQLSTATE 和首值对照无差异。镜像与固定源码是否同版 Unverified；实验不替代原始 case。

支持会话级 `view_security_type` 的 DEFINER/INVOKER 和 DEFAULT，创建时将模式持久化；不同会话独立，非法值不改变会话状态。默认定义者视图继续读取 v34 数据，首次有效创建调用者视图在同一事务升级为 v35。真实 v34 二进制创建的数据经新版回滚创建、旧版重开、新版创建及重启验证；旧二进制拒绝打开 v35。升级前需一致备份，在线降级和通用迁移回退尚未实现。格式与视图状态的提交前后故障注入及进程强杀由恢复测试覆盖；实际断电与磁盘满未测。

另一个 64 步隔离对照余 8 差异：4 条依赖未实现的 `mo_catalog.mo_role_privs`，另外 4 条是 MO 在直接视图授权已撤销、但该角色仍有同库其他视图及底表授权时允许读取；本实现逐对象拒绝。关闭权限缓存及新建连接后现象仍在，根因 Unverified，不为匹配计数复制该可能越权行为。其余限制包括 JOIN、视图 ALL/转授、ALTER VIEW、完整重绑定和结果元数据；三份视图官方文件仍失败。详细回归与实验源码见[原始回归](../mo-regression.md#调用者视图阶段复测)。
