# ADR 0069：租户密码历史与用户 host 子集

日期：2026-11-11。状态：单机有限子集已实施，完整密码管理及目录兼容未完成。

固定 MO 的[密码历史校验、裁剪和写入](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/password_management.go#L315-L560)、[变量定义](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/variables.go#L3891-L3906)、[用户写入](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go#L9770-L9825)及[目录表定义](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/predefined.go#L24-L40)是本阶段的外部行为参考。[MySQL 密码管理](https://dev.mysql.com/doc/refman/8.0/en/password-management.html)和[密码轮换设计 WL#6595](https://dev.mysql.com/worklog/task/?id=6595)采用历史次数和时间间隔并强调历史信息敏感；[PostgreSQL `pg_roles`](https://www.postgresql.org/docs/current/view-pg-roles.html)对公开角色目录隐藏密码。复用项目已有 redb 事务、认证验证器及租户策略，不引入第二套身份存储或密码管理服务；MO 的租户作用域、root/dump 豁免及 host 归一化按源码和隔离实验处理，并不将 MySQL 的每用户策略视为已实现。

`password_history` 和 `password_reuse_interval` 为租户全局设置，默认均为 0。创建和改密在原有授权写事务中读取策略并校验，受保护时保存验证器历史；两个策略均关闭时不新增记录。拒绝改密不改变当前凭据或历史，用户和租户删除清理历史；持久化策略和历史在重启后继续生效。`root`/`dump` 改密豁免遵循已核对的 MO 路径；已支持的 `PASSWORD HISTORY DEFAULT` 组合按原始用例返回不支持。其他用户级选项、随机密码、过期管理及全部边界仍未完成。

历史复用现有 MySQL native password 双 SHA-1 验证器，未保存密码明文、未新增加密库；这种无盐快速摘要**不能视为现代抗离线猜测密码哈希**，读取存储文件或备份者可能进行离线字典攻击。密码历史和当前验证器同属敏感数据，需要保护文件及备份；SQL 系统目录不公开历史验证器。MO 原始用例中的 `mo_user.password_history` 查询因此仍明确报未知列，24 条不一致不能当通过，也没有伪造值或修改预期。每个用户最多保留 4096 条、序列化最多 1 MiB，超限显式失败而非静默丢失；这是与 MO 的资源上限差异。时间间隔基于系统时钟，时钟回退不会提前放行；跨节点时间与分布式密码管理未验证。

`CREATE USER name@host` 将非默认 host 与用户同事务持久化；空 host 和 `%` 规范为 `localhost`，其他值保留，`ALTER`/`DROP` 的 host 不改变身份匹配或保存值。只读 `mo_user.user_host` 从真实用户状态投影，已有记录和内置身份的默认 host 为 `localhost`；未实现字段及 `SELECT *` 仍明确拒绝。host 是 MO 的目录元数据，此处未新增 MySQL 式基于来源地址的访问控制。旧物理 `mo_catalog` 不被覆盖或迁移。

首次设置历史变量或创建带非默认 host 的用户会在同一事务准备依赖表并升级至 redb v39；默认 host 不单独触发升级。真实 v38 数据分别走历史和 host 升级，数据、新版重启及旧版拒读均通过；升级前必须一致备份，不支持在线降级。授权、策略、历史与凭据写入提交前后注入错误和进程强杀已测；真实断电、满盘、全量迁移及回退未测。无新增 ABI 或依赖。

隔离 MO 4.2.8 和 Connector/J 的密码历史探针 26 步差异从 16 降至 0；扩展 host 探针 19 步差异为 0。只比较执行状态、错误码、SQLSTATE 和首值，未覆盖完整元数据；镜像与固定源码是否同版 Unverified。未修改官方原始 case/result 的 23 份回归、失败/忽略/异常及未执行项见[回归记录](../mo-regression.md#密码历史与-host-阶段复测)和[机器证据](../../experiments/results/2026-11-11-password-reuse-macos-arm64.json)，探针不能替代原始验收。
