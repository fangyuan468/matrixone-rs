# ADR 0015：认证成功后再选择初始数据库

状态：单身份本地网关已实现；不表示多租户认证或授权已完成。

## 事实和参考

固定版本 MO 的 [`Session.AuthenticateUser`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L1578) 在校验口令后才[检查初始数据库](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go#L1646)。升级前，临时实例的错误口令搭配存在的初始库返回 1045，搭配不存在的初始库返回 1049，暴露库是否存在。

[go-mysql v1.16.0 `readDb`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/handshake_resp.go#L128) 仍在口令校验前调用 `UseDB`；其 [`OnAuthSuccess`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/conn.go#L117) 则在认证成功之后、握手 OK 包之前调用，允许返回错误。复用这个现有钩子解决顺序问题，不复制 MO 的会话与系统表实现，也不为此重写 wire 协议。

## 决策

- 保留客户端握手携带的初始库名称，但暂不访问内核目录；认证成功钩子才切库。切库失败仍在握手返回数据库错误，且不发送成功包。已认证会话的 `COM_INIT_DB` 仍直接执行。
- 将现有 go-mysql 由 v1.13.0 升至 v1.16.0，显式指定原来的 `mysql_native_password` 插件；适配新版本预处理参数的 [`TypedBytes`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/stmt.go)，继续向内核传原始字节。协议输入预算、连接上限和截止时间由网关维持。
- 真实 Go MySQL 驱动与 mysql CLI 的临时实例实验验证错误口令、正确口令、初始库以及正常切库；还须跑固定的 MO 原始用例。上游忽略、预备/清理失败和未执行分别记录，不能以这些测试宣称全部协议兼容。

## 取舍和限制

v1.16.0 默认的 [`Credential`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/authentication_handler.go) 仍接收原始口令，且连接随机数未作为认证器公开接口提供；本阶段仍只使用进程配置中的单一合成/用户提供身份，不持久化原始口令，不能据此实现持久摘要认证。未知用户当前返回 1449，与目标 MO 行为是否一致仍未验证。Native password、无 TLS 和固定资源上限只适用于现有 loopback local-alpha；不能代表生产级认证或资源隔离。

隔离实验中直接升级会改变默认认证插件并破坏长度编码预处理参数；显式指定原插件并转换参数后已有网关 race 测试通过。二进制体积变化只是构建产物大小，不能推断 CPU、RSS 或同负载收益。完整依赖版本由 `go.mod`/`go.sum` 固定；go-mysql 为 MIT，新引入的 go-semver 为 Apache-2.0，发布仍须包含所有传递依赖的许可证及 notice。

## 有效登录名的目录缺失错误

固定源码 session.go 的 AuthenticateUser 依次查租户、用户和所选角色。实际 MySQL 握手在任一项缺失时返回 20101/HY000，并在消息中指出对应名称。MOI 的 ActorSessionProvider 仅在精确收到缺用户错误后执行已有的成员配置流程。网关使用同一次目录快照给出的缺失原因，保留后续独立的口令与角色授权校验。内部可选身份查询继续以空结果表示未找到。

## 初始管理员显式选择受限角色

固定 MO 用 mo_user_grant 检查显式角色，初始管理员也可选择 public 或已授予的自定义角色。现有私有目录分开保存初始管理员和普通用户的校验值，成员边以已有的租户内管理员 ID 记录。选择受限角色时以该成员身份建立普通受限会话，在同一快照中核对真实用户、角色和成员关系；每次语句继续检查撤销，二级角色沿用同一身份。默认 accountadmin 的已有入口继续处理管理员会话。该实现只读取已有记录。

原生适配在非系统租户显式选择角色、返回的用户和角色均匹配请求时，接受现有初始管理员的保留成员 ID 0。网关仍以受限主体开会话，登录尝试按原租户管理员校验口令。
