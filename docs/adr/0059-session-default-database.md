# ADR 0059：客户端会话的初始数据库

日期：2026-11-11。状态：客户端初始库子集已实施。

固定 MO 源码在[握手携带非空库名时才设置会话数据库](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/server.go#L495-L497)，并在[删除当前库后清空会话状态](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go#L3181-L3184)。[MySQL 8.4 的 USE](https://dev.mysql.com/doc/refman/8.4/en/use.html)同样把当前库限定在会话内；但其 [DATABASE()](https://dev.mysql.com/doc/refman/8.4/en/information-functions.html#function_database) 无当前库时返回 NULL，隔离 MO 4.2.8 实测返回空字符串，因此采用 MO 的外部行为，不照搬 MySQL 的返回值。

实施前的 33 步隔离 JDBC 实验发现九处差异：新连接错误地选中 `default`，无当前库的 `SHOW TABLES` 错误地返回空结果。MO 在普通用户没有 SHOW 权限时先返回权限错误；授权 SHOW 之后才返回 1046/3D000。握手带库名、成功/失败 USE、创建库、不同连接和删除当前库均纳入探针；仅比较首值、状态、错误码与 SQLSTATE。参考镜像与固定源码是否同版 Unverified。

使用受信任的现有会话打开请求增加可选 `no_database` 标志，Go 网关认证后请求空库，再由已有的握手选库路径验证并选择客户端指定的库；内部既有会话默认值维持不变。这个标志只传递会话初始状态，不允许客户端自选租户或绕过认证；没有新依赖、持久化格式或新一轮跨 FFI 往返。`SHOW TABLES` 在既有授权之后检查当前库。ABI 次版本提升到 4.1，新 Go 在启动时拒绝旧内核；旧请求省略字段仍可被新内核读取，其他混用能力以实验为准。

主验收使用未修改的 MO 原始 case/result；隔离实验和真实客户端测试仅为补充。本阶段只在管理员路径差分握手显式选库。[ADR 0037](0037-connect-and-show-grants.md) 已记录普通用户无 CONNECT 时，MO 接受握手携带初始库而当前服务拒绝的差异，本阶段未修复或重新差分；本决策不覆盖所有会话变量、所有权限路径或完整数据库能力。

原始 `create_user_default_role.sql` 从 109/18/0/0 改为 110/17/0/0，仍失败，后续首处缺失为 `mo_catalog`；隔离 JDBC 33 步差异从 9 降为 0。旧 Go/新 Rust 的版本及系统、租户管理员、普通用户 JDBC 查询通过，新 Go/旧 Rust 在启动时拒绝；其他混用路径未验证。[完整回归与机器记录](../mo-regression.md#客户端会话缺省库阶段复测)列出失败、阻塞和未执行。
