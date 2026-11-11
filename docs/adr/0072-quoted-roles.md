# 0072：带引号的角色名子集

状态：已实现当前角色目录支持的 ASCII 字母、数字和下划线范围；完整角色标识符未完成。

MO 固定源码的 [`mysql_sql.y` 中 `role_name` 和授撤语法](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y#L2194-L2268)以及[角色名产生式](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y#L8100-L8155)允许字符串形式，角色定义走 `CStr.Compare()`；[`CStr`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/tree/cstr.go#L21-L46)将角色折叠小写，[`authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L2855-L2935)执行名称规范化和验证。角色授予的接收方使用用户名称语法，不能把字符串形式的大小写一律当成角色名处理。官方 `zz_accesscontrol/inner_object.sql` 的系统和普通租户均使用单引号建角色，再建立指定角色的真实连接。

[MySQL 角色文档](https://dev.mysql.com/doc/refman/8.4/en/roles.html)同样支持字符串角色名和将角色授予用户、角色，但其角色和 host 的身份模型不同；[PostgreSQL 角色成员](https://www.postgresql.org/docs/current/role-membership.html)也将继承与会话角色选择放在权限边界中，而其引号规则与 MO 不同。本实现只借鉴复用已有身份和成员授权边界的原则，对外语法及大小写以 MO 源码、原 case 和隔离实例为准，不引入另一套用户/角色存储，也不照搬 MySQL host 模型。

在角色定义、删除、改名、权限授撤的角色目标、角色授撤的来源和 `SET ROLE` 中，复用现有 tokenizer 接受单引号、双引号与标识符形式，裁剪首尾空白并折叠 ASCII 大写；角色授撤的接收方仍走现有用户规则，使带引号的 `CaseUser` 不被改为 `caseuser`。仍使用既有角色 ID、事务、角色继承、租户、撤权和会话授权检查；默认角色语法保持 MO 对应的标识符规则，未将 `DEFAULT ROLE 'name'` 伪装为成功。没有新增依赖、磁盘格式或 ABI。

隔离 MO 4.2.8/JDBC 合成实验中，37 个参考步骤的差异由 32 降至 10；修改前有 4 个参考步骤因连接失败未执行，另记录 1 个连接错误，修改后 37 个参考步骤均执行。实验仅比较成功/错误码/SQLSTATE或首个结果值，不比较完整元数据及错误文字，镜像与固定源码是否同版 **Unverified**。余下差异包括 MO 支持的 `$`、点与 Unicode 角色名、部分错误码、系统管理员 `SET ROLE` 和无效名称错误；当前角色目录仍限制最长 128 字节且只接受小写 ASCII 字母、数字及下划线，不能声称完整角色名对齐。登录时显式角色大小写和普通用户凭证分别按现有路径处理。初次扩展实验在旧服务连接失败时未捕获异常而中断，补齐异常记录后重跑；相关原始用例及差分明细见[回归](../mo-regression.md#带引号角色阶段复测)和[机器证据](../../experiments/results/2026-11-11-quoted-roles-macos-arm64.json)。

原始 `inner_object.sql` 的两处建角色和后续指定角色会话不再造成测试器 52 条连接异常；其余系统目录、`information_schema`、故障注入函数等原始不一致仍未实现。相关失败、忽略和前置阻塞在回归记录单独列出。完整 MO 套件、迁移回退和同负载资源比较未执行。
