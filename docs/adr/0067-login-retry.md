# ADR 0067：认证失败次数与临时锁子集

日期：2026-11-11。状态：单机子集已实施；完整密码生命周期和分布式认证未实现。

固定 MO 的[变量声明](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/variables.go#L3907-L3921)和[握手检查](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L1530-L1650)定义阈值、毫秒锁定时长与持久用户状态；[锁定更新](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L2240-L2338)和[超级用户名判断](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L10873-L10877)也已核对。[MySQL connection-control 插件](https://dev.mysql.com/doc/refman/8.4/en/connection-control-plugin-installation.html)使用失败后延迟，不能直接提供 MO 的临时锁、持久化与解锁语义；借鉴在认证入口处理失败，复用本项目 redb 事务和现有 MySQL 握手，不引入新服务或库。

两个变量按租户持久化，默认阈值 3、时长 0；两者均大于 0 才累计。失败次数在成功但未锁定时不清零，到达阈值后临时拒绝，过期后的正确密码解锁并清零，错误密码刷新锁定时间；手动永久锁优先，手动解锁清零。`root`、`dump` 按 MO 超级用户名规则豁免累计。锁状态只阻止新连接，不主动断开已建立会话；`mo_catalog.mo_user` 的已支持投影增加真实 `login_attempts`，不声称其他字段可用。锁定时间按 MO 存储精度使用 UTC 秒，时长使用毫秒。

网关只在确认为密码不匹配时通知内核；错误角色、未知用户及协议中断不累计。内核从同一快照重核租户、用户 ID、当前摘要和锁定状态，失败计数及状态更新在单个写事务提交；用户或租户删除、手动解锁同事务清除对应记录。启用策略时，正确和错误密码均需取得单写者许可；无法记录失败时也不允许正确密码绕过竞争。认证检查的线性化点在该快照或写事务内，会话创建是后续独立调用。启用策略后长写事务可能导致新连接返回 1205，这与 MO 不同，是本地单写者限制；未实现多进程或分布式协调。

首次有效设置重试变量同事务升级 redb 到 v37，并创建认证状态表；启动检测非法记录、孤儿及缺失表并拒绝打开。真实 v36 数据读取、新版设置、重启及旧版拒读已验证；写入前后注入失败和进程强杀验证原子结果，真实断电、磁盘满及完整迁移/回退未验证。上线升级前必须一致备份，不支持在线降级。Go/Rust ABI 升至 5.0，旧网关不会调用新的认证钩子；4/5 双向交叉链接均拒绝，不能混用。无新增依赖。

隔离 MO 4.2.8 与 Connector/J 的 49 步状态、错误码、SQLSTATE 和首值对比只有 1 处差异：不存在角色时 MO 返回 20101，当前返回 1449；镜像与固定源码是否同版 Unverified。另一既有 30 步密码探针由 5 处差异降为 0。原始 `password_retry.sql` 仍有 1 处失败，涉及 RANDOM PASSWORD 的拒绝语义；密码历史、重用、有效期、完整系统目录、其他会话选项及完整认证仍缺失。完整原始用例、夹具和边界见[回归记录](../mo-regression.md#认证重试阶段复测)，合成步骤和摘要见[机器证据](../../experiments/results/2026-11-11-login-retry-macos-arm64.json)。
