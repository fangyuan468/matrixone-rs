# ADR 0046：ALTER ROLE 授权与角色改名

日期：2026-11-11。状态：有限子集已实施，最终验证以回归记录为准。

固定 MO 的 [`doAlterRole`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L4596) 在事务内校验内置角色、名字冲突并保留角色 ID；[`ALTER ROLE` 鉴权](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L6087)要求对应账号级权限。[PostgreSQL 的角色改名](https://www.postgresql.org/docs/current/sql-alterrole.html)同样保持角色身份，但其权限模型和密码行为不同；对外语义以 MO 为准。继续使用现有 redb 角色目录及事务，不引入新的鉴权系统。

隔离 MO 4.2.8/JDBC 基线实验确认，授予权限后普通用户可改名，撤销或解除继承后再次拒绝；默认角色关联、继承的授权、已连接会话和新连接均按角色 ID 保留。镜像与固定源码是否同版 Unverified；实验只比较首行及错误码/状态，不替代原始用例。

增加 ALTER ROLE 授权位和有限的 `ALTER ROLE [IF EXISTS] old RENAME TO new`。在同一写事务校验操作人、改名并更新以名称冗余存储的用户默认角色和继承边；授权和成员关系保持角色 ID。活跃会话在旧名称失效后按同租户的不可复用 ID 查找当前角色，防止旧名称被复用造成越权。仅受影响会话走回退查找，该路径须扫描租户角色目录且没有规模性能数据；角色规则、转授此权限及完整 ALTER ROLE 语法不在此切片。

ALTER ROLE 新权限位首次授撤将格式提升到 v24，旧读取器拒绝；旧格式中出现新权限位按损坏拒读。格式升级前准备所有旧版必需目录；不提供在线降级，升级前需一致备份。改名四个事务检查点与权限授撤三个事务检查点的故障与强杀、跨租户、改名并发查询、旧名复用、260 个默认用户分批更新、重启及真实 v23 读取器拒读已测。真实断电、满盘及生产规模未测。

隔离 MO/JDBC 扩展实验共 47 步、无未执行：46 步相同，旧角色名重连均拒绝但 MO 返回 20101、当前实现返回 1449。只比较首行及错误码/状态；镜像与固定源码同版 Unverified。未改原始 case 仍失败，见[回归记录](../mo-regression.md#角色改名与授权阶段复测)。
