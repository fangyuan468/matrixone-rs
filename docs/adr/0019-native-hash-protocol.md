# ADR 0019：使用原生密码摘要认证的协议基础

日期：2026-11-11。历史状态：本阶段仅实施单身份协议基础；后续 [ADR 0020](0020-account-login-slice.md) 已接入账号创建和初始管理员登录子集，完整授权尚未完成。以下保留当时的决定与验证。

## 参考、实验和取舍

固定版本 MO 的 [`GetTenantInfo` 和 `TenantInfo`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 将账号、用户和角色作为身份语义的一部分；[`InitGeneralTenant`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 在事务内初始化账号。这里只为将来绑定该身份准备认证能力，不复制 MO 的服务拓扑，也不把客户端自报的租户 ID 当作已认证身份。

已有 [go-mysql v1.16.0 的 server](https://github.com/go-mysql-org/go-mysql/tree/v1.16.0/server) 实现现有网关命令、预处理和认证成功回调，但公开的 `Credential` 只接受原始密码，`Conn.salt` 私有，不能仅通过其公共认证接口用已存储的摘要验证原始挑战。[Vitess v0.22.4 的摘要认证](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/auth_server.go) 支持保存双重 SHA-1，但[先前真实握手实验](../../experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)发现其短响应可能 panic、超长有效前缀可能被接受，需要在边界校验；直接迁移整个网关还须重新验证预处理、包预算和生命周期，本阶段不切换。协议摘要只为兼容 `mysql_native_password`，不能视为抵御离线口令猜解的密码存储方案。

最小隔离实验复用 go-mysql 原有 server：扩展摘要凭据并为初始握手和认证插件切换生成加密随机挑战。真实 go-sql-driver 对两个合成身份验证成功，交叉密码和未知身份被拒绝，二进制预处理成功；畸形响应及一次插件切换也经过握手验证。实验初次将默认插件设为 `caching_sha2_password` 时，因原库要求 RSA 密钥或 TLS 而失败；补入仅在内存生成的合成测试密钥后通过。它只证明组件路径，不能证明账号生命周期或 MO 兼容。

## 决定

- 在 `internal/gateway/mysqlproto` 保留 go-mysql v1.16.0 的 13 个服务端源码文件和上游 MIT 许可证，只有 `auth.go`、`authentication_handler.go`、`conn.go`、`resp.go` 有针对性的改动，另增一个安全挑战文件；其余 `mysql`、`packet` 等仍使用锁定的现有依赖。没有新增 Go 模块依赖。选择这一受维护的局部分支，是因为原库接口未暴露所需挑战，直接重写完整协议或换整套网关的验证范围更大。
- 原有网关启动时对唯一配置身份计算双重 SHA-1，协议凭据保存固定 20 字节摘要，不再为每条连接构造明文密码凭据。非空原生响应必须严格为 20 字节，比较复用上游 [`mysql.CompareNativePassword`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/mysql/util.go)，摘要凭据与非原生插件的组合直接拒绝。空密码语义没有接入摘要路径；网关本身仍拒绝空启动口令。
- 原库初始连接和插件切换的 [`RandomBuf`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/mysql/util.go) 使用 `math/rand`。局部分支改用 `crypto/rand`、拒绝采样生成原有非 NUL 字节范围的 20 字节挑战，随机源失败则结束握手。真实客户端及原始 case 的当前结果见[回归记录](../mo-regression.md#原生密码摘要协议阶段复测)。
- 摘要仍是敏感认证材料；环境变量、`Serve` 参数和 Go 字符串生命周期未改变，不能声称进程不再包含明文。当前没有 TLS，服务仍限制 loopback；此项不是完整安全审计，也不改变 ABI、磁盘格式、授权或已有数据。实际网关依然只有启动身份，不会从内部账号目录查询摘要。
- 升级 go-mysql 时须对照固定 v1.16.0 的 13 个上游源文件及其安全更新，重新审查本地差异、许可证和相关调用，运行真实握手/预处理/资源边界测试及受影响 MO 原始用例；此 fork 带来持续的上游同步和安全维护成本。将来若上游提供可用摘要接口，应重新评估移除本地分支。

下一步仍需让受信任的认证结果映射到内核已有的账号与租户会话，并实现账号 SQL、权限、撤销和连接生命周期；实现后立即重跑账号、密码和多会话原始用例。单个摘要校验成功不足以解除租户阻塞，更不满足容器替换门槛。
