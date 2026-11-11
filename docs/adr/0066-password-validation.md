# ADR 0066：租户密码强度策略子集

日期：2026-11-11。状态：已实施有限子集；密码重试另见 [ADR 0067](0067-login-retry.md)，历史子集另见 [ADR 0069](0069-password-history.md)，有效期等仍缺失。

固定 MO 的[密码校验实现](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/password_management.go#L88-L308)按租户变量校验用户名、长度、字母占比和 LOW/MEDIUM 字符要求；[用户 DDL 路径](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L3110-L3155)调用校验。[MySQL validate_password](https://dev.mysql.com/doc/refman/8.0/en/validate-password-options-variables.html)也是在设置或修改密码时使用全局策略，但其默认值及部分调整规则不同；[PostgreSQL passwordcheck](https://www.postgresql.org/docs/16/passwordcheck.html)也将检查放在用户凭据写入入口。选择 MO 已核实的租户语义和默认值，复用现有身份事务、角色授权及 redb，不引入独立认证服务，也不照搬 MO 的 SQL 系统表实现。

仅已支持用户创建和改密语法接入此策略：`validate_password` 默认关闭；开启后，按真实租户的八个变量校验，支持 LOW/MEDIUM、范围检查和 DEFAULT。读取策略、授权、验证、写入验证器处于同一写事务，批量失败不提交；不持久化明文。变量写入仅允许现有管理员身份，独立租户隔离并持久化。数值在内核仍是整数以支持表达式计算；独立变量投影的文本及预处理结果元数据按实测 MO 返回。十进制字符判断复用 Apache-2.0 的 [`unicode-general-category` 1.1.0](https://github.com/yeslogic/unicode-general-category)，避免自行维护 Unicode 表；Rust/Go 使用的 Unicode 版本是否完全一致尚未核实。

隔离的 MO 4.2.8 与 Connector/J 进行 30 步状态、错误码、SQLSTATE 和首值比较；本阶段变更前 19 差异，变更后 5 差异，均属于当时未实现的连接重试变量、临时锁和系统目录计数；后续重试子集的结果见 ADR 0067。镜像与固定源码是否同版 Unverified。强度校验错误不回显候选密码，因此不同于 MO 原始错误文案；这是明确的对外差异，不修改原始预期。完整历史/重用目录、有效期、随机密码、更多 ALTER USER 选项和策略字段间所有边界仍未完成；历史策略子集见 [ADR 0069](0069-password-history.md)。

首次有效设置在同一 redb 事务写入策略和格式 v36，启动校验损坏、非法值及孤儿租户并拒绝打开。真实 v35 数据经新程序读取后仍可由旧程序读取；设置策略后，新程序重启保留，新程序创建/改密受策略约束，旧程序拒读 v36。提交前后注入失败和进程强杀已测；升级前需要一致备份，在线降级不支持，真实断电、磁盘满及完整迁移回退未测。无 ABI 改动。原始官方用例、夹具和完整限制见[回归记录](../mo-regression.md#密码强度策略阶段复测)。
