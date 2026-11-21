# ADR 0020：账号创建与初始管理员登录子集

日期：2026-11-11。状态：子集已实施；MO 原始用例整体仍失败，账号生命周期与授权未完成。

后续 [ADR 0021](0021-account-deletion.md) 增加了有限账号删除路径，[ADR 0022](0022-explicit-account-admin-role.md) 支持初始管理员显式角色；下文保留本阶段的决定与验证。

2026-11-20 后续：固定 MO `GetTenantInfo` 在没有原始 `:` / `#` 时把大写 `%3A` 还原为账号分隔符，原始分隔符优先。网关复用同一认证入口支持 Matrixflow `url.QueryEscape(account + ":" + user)` 及显式角色形状；小写 `%3a` 和混合原始/转义分隔符不隐式解码。启动身份的直接匹配保持不变。新增真实 Go 驱动回归先复现 1449，再覆盖账号管理员、显式角色及上述拒绝边界。

## 依据和取舍

固定 MO 的 [`CREATE ACCOUNT` 语法](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y)、[`InitGeneralTenant` 和 `GetTenantInfo`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 说明：系统管理员创建账号，账号与管理员初始化在事务中完成，连接名包含账号和用户。沿用 Rust 已有的同事务账号目录和租户存储隔离，Go 负责挑战认证并仅在成功后打开对应内核会话；SQL 创建由内核执行。不复制 MO 系统表或 CN/TN 拓扑，也不把客户端传入的租户 ID 当作认证身份。

隔离实验验证已有 [sqlparser 0.53.0 tokenizer](https://github.com/apache/datafusion-sqlparser-rs/blob/v0.53.0/src/tokenizer.rs) 可以区分原始语法中的名称、引号、转义和状态。仅接受完整识别的创建子集，拒绝注释、`SUSPEND`、`COMMENT` 和其他尚未实现的选项，避免悄悄改变含义。密码双重 SHA-1 复用 [RustCrypto sha1 0.10.6](https://docs.rs/sha1/0.10.6/sha1/)（MIT OR Apache-2.0），新增间接依赖见 Cargo.lock；没有自行实现哈希。协议侧沿用 [ADR 0019](0019-native-hash-protocol.md) 的 go-mysql 受限分支。传统摘要仅为 `mysql_native_password` 兼容，不提供抵御离线密码猜解的保护。

## 决定与边界

- 系统启动身份可执行 `CREATE ACCOUNT [IF NOT EXISTS] name ADMIN_NAME [=] admin IDENTIFIED BY 'password' [OPEN]`。账号名、未引用或反引号引用的管理员标识按 ASCII 小写处理，字符串管理员名去除首尾空白；密码不能为空。账号和初始管理员及默认租户空间同事务创建；已存在时 `IF NOT EXISTS` 不改变密码或空间。租户管理员、事务中或关闭自动提交时，以及预处理/参数形式的创建明确拒绝。
- 仅支持 `account:admin` 与 `account#admin` 两段用户名认证；账号名查找按小写处理，管理员名按目录中保存的值匹配。密码挑战成功后才打开对应租户会话并选择初始数据库。启动用户名不得含 `:` 或 `#`，防止与租户身份碰撞。尚不支持角色段或完整身份语法。
- ABI 3.2 增加仅受信任进程内调用的管理员摘要查询，Go 查询前检查 minor，Rust 返回租户 ID 和固定长度摘要；引擎句柄关闭后拒绝查询。摘要随有所有权的短生命周期 JSON 缓冲跨边界复制并释放，不暴露给 SQL；未承诺从所有内存副本安全擦除。不能由客户端直接提供租户 ID。现无删除或改密，因此后续实现这些操作必须设计认证与会话撤销并发语义。
- SQL 首次创建账号使用既有 v8 存储格式升级；旧读取器拒绝 v8，不能降级。既有目录/租户初始化在一个 redb 事务完成；当前无法从 MO 原生文件迁移，也未完成可用备份与回退方案。
- 仍无 `DROP/ALTER ACCOUNT`、状态变更、普通用户、角色、权限、授权撤销、系统表或 TLS；只有每个账号的初始管理员，不能作为完整多租户安全或 MO 兼容能力。对未实现的安全语义不返回成功。

## 验证与限制

真实 Go 驱动测试覆盖两个账号的认证及错误密码、大小写、转义、隔离、事务拒绝、重启和初始选库；跨语言测试核对 Rust 摘要与 go-mysql 一致，并测试并发查询和关闭。`make check`、`make inventory` 通过。旧 Go 3.1/新 Rust 3.2 和新 Go 3.2/旧 Rust 3.1 实际交叉链接，系统会话 `SELECT 1` 通过，后者的新查询被 minor 门禁拒绝；仅证明所测范围。

固定 MO 原始账号、配置、改密、PREPARE、密码及自动提交六组均仍失败；实际通过/不一致/忽略/异常及测试器预备/清理错误见[原始回归](../mo-regression.md#账号创建与初始管理员登录阶段复测)。连接阻塞减少并不等于权限及后续查询全部正确。Linux、存储满/断电、通用安全审计、完整 MO 兼容与同负载资源收益均未验证。
