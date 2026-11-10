# ADR 0025：普通用户默认角色与建库权限子集

日期：2026-11-11。状态：有限实现；不是完整 RBAC，不能用于宣称 MO 权限兼容。

## 依据与实验

固定 MO 的 [`pkg/frontend/authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 有账号、用户、角色身份解析和权限判断；其 [`owner.sql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/tenant/privilege/owner.sql) 通过新账号管理员创建角色、授权建库、创建默认角色用户，再建立新连接。这是本阶段选择的真实连接阻塞，不复制 MO 的系统表或服务拓扑。

参考 [PostgreSQL 角色成员](https://www.postgresql.org/docs/18/role-membership.html)与[对象权限](https://www.postgresql.org/docs/18/ddl-priv.html)区分身份、角色和对象权限；其默认权限及继承规则并不自动等同 MO。参考 [SQLite `sqlite3_set_authorizer`](https://www.sqlite.org/c3ref/set_authorizer.html)，它在编译语句时回调。Python SQLite 3.53.3 在同 SQL 语句缓存被复用且外部策略从允许改为拒绝后仍读取到 42，回调次数保持 1；单靠该回调不能保证动态撤权。隔离的 MO 4.2.8/JDBC 实验中，同一连接直接查询及已预处理的表查询在撤权后均失败；该镜像与固定源码是否同版 **Unverified**。逐步结果、未执行分支和可复现脚本见[实验记录](../../experiments/results/2026-11-11-default-role-macos-arm64.json)。

## 决定与限制

- 重用现有 redb 事务和 native-password 摘要认证，未引入生产依赖。非系统账号的初始管理员可执行单角色 `CREATE ROLE r`、`CREATE USER u IDENTIFIED BY 'password' DEFAULT ROLE r` 和 `GRANT/REVOKE CREATE DATABASE ON ACCOUNT * TO/FROM r`。实际语法及标识符范围由代码限制；事务内和预处理这些角色 DDL 明确拒绝。
- Go 在密码验证成功后通过 ABI 3.3 创建绑定账号、用户 ID、默认角色 ID 的受限 Rust 会话，支持 `account:user[:role]` 和 `#` 分隔。角色目录及用户摘要只经受信任的进程内接口访问，不允许客户端提供内部 ID。当前仅默认角色可登录；未授权角色错误码与参考不同。
- 普通用户仅可执行无 FROM 的已支持常量 SELECT、事务及部分会话命令；建库必须有该角色权限。在实际建库的 redb 写事务内检查当前身份和授权，而不是只在准备时检查。其他表读写、切库及管理命令默认拒绝；因此即使建库成功，用户尚不能像 MO 所有者一样使用该库。当前不支持从连接字符串指定初始数据库的普通用户登录。
- 角色、用户、单调主体 ID 和新格式号在同一写事务中提交；账号删除时同事务删除角色与用户。首次角色操作提升 redb 格式至 v10，旧读取器拒绝；重启校验角色引用、租户、ID 与摘要记录，发现损坏拒绝启动。使用事务内临时表检验 ID 唯一，新增启动写入和磁盘需求；大规模账号启动成本未测。系统单身份而未使用角色不会因本功能升级格式。
- 表/库所有权、更多对象权限、系统租户角色、`public`、角色继承/切换/GRANT ROLE、`DROP/ALTER USER/ROLE`、重置密码和 TLS 均未实现。当前不存在改密；将来添加时须解决认证摘要查询与会话建立之间的并发更改，不能只检查旧 ID。账号删除使后续会话命令失效，但不主动关闭空闲连接。尚未验证多节点或长期事务的完整 MO 授权语义。通用 RBAC 后续应基于 MO 原始用例与成熟授权方案重新评估，避免在这个有限实现上无界叠加特例。

## 验证与复现

未改的 MO 原始 case/result 是主验收，结果和剩余连接阻塞见[原始回归](../mo-regression.md#默认角色连接子集阶段复测)。真实 Go/MySQL 驱动覆盖登录、隔离、撤权后直接/SQL/二进制预处理与账号重建；Rust 测试覆盖提交前/后进程强杀、重启、损坏元数据及 v9 读取器拒绝 v10。这些补充测试不能代替原始 case，也不证明磁盘故障或断电安全。

```sh
python3 scripts/role_probe.py --mo-source /path/to/pinned/matrixone \
  --reference-image matrixorigin/matrixone:4.2.8 --output /tmp/role-probe
```

脚本需要已构建的 `bin/mors`、固定测试器 JDBC 驱动和本机镜像，使用无挂载临时参考容器与隔离端口，不触碰已有 MO 容器或数据。
