# ADR 0063：无前缀系统用户名的认证入口

日期：2026-11-11。状态：普通系统用户名登录子集已实施。

固定 MO 的 [`GetTenantInfo`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L391-L415) 接受无租户前缀的用户，[原始解析测试](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate_test.go#L62-L100)确认其默认租户为 `sys`。视图原始权限用例使用这种登录；此前测试器首次连接普通系统用户失败，后续语句发生连接异常，无法比较视图行为。

[MySQL 的连接验证](https://dev.mysql.com/doc/refman/8.0/en/connection-access.html)先确定登录账号再验证凭证和锁定状态。这里仅把没有 `:`/`#` 的用户名归一到现有 `sys:user` 入口，复用已有账号查找、密码、锁定和角色会话路径；不遍历其他租户、不设新的管理员后门、不引入认证库或存储格式。启动用户仍走既有专用入口。MO 的 URL 编码、代理标签等其他用户名格式不在此子集；未证明完整连接协议兼容。

隔离 MO 4.2.8/JDBC 11 步实验覆盖普通用户名登录、错误密码、永久锁定/解锁、删除和显式 `sys:` 登录：改动前 5 处差异，改动后剩 1 处，即删除用户后的错误码仍不同；其余步骤的状态、错误码、SQLSTATE 和首列值相同。镜像与固定源码是否同版 Unverified，实验不比较完整元数据。首轮实验漏编译握手探针而在 SQL 前超时，修正后运行；中间版本用 mors 尚不支持的 `CURRENT_ROLE()` 检查连接，最终改为 `SELECT 1`。网关 race 测试额外覆盖同名跨租户隔离、不可取得启动用户权限、重启及锁定持久性；握手与用户删除/锁定的并发边界仍未验证。

未改原始视图用例的阻塞变化和其余失败见[回归记录](../mo-regression.md#无前缀系统用户连接阶段复测)，实验输入、前后明细见[机器记录](../../compatibility/results/2026-11-11-unqualified-system-user-macos-arm64.json)。
