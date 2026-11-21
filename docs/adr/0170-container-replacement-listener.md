# ADR 0170：可替换容器与显式非 loopback 监听

- 日期：2026-11-21
- 状态：已实现
- 范围：第 102 块的 Linux 镜像、独立 Compose、Matrixflow override、健康检查和空卷初始化

## 背景

现有 `cmd/mors` 与 `internal/gateway` 都拒绝非 loopback 地址。容器进程监听 `127.0.0.1:6001` 时，其他容器和宿主机端口发布无法访问该 socket，因此仅映射宿主端口不能形成可替换服务。

Matrixflow 的 Compose 入口允许 `MATRIXONE_IMAGE`、`MO_CONTAINER_NAME` 和 `MO_HOST_PORT` 覆盖，但原服务还声明了 MO 专用配置和 `/mo-data` 卷。替换配置必须改变进程命令和数据目录，同时避免挂载原 MO 数据。

## 决策

### 监听与认证

`gateway.Serve` 保持 loopback 默认。`ServeWithOptions` 增加 `AllowNonLoopback`，只有调用方显式设置时才接受其他 TCP 地址；CLI 对应参数为 `--allow-non-loopback`。CLI 在打开数据目录前校验地址，网关在宣告就绪前再次执行同一安全边界。

所有监听模式都要求非空 bootstrap 用户名和 `MORS_PASSWORD`。握手继续使用既有目录认证、密码校验、角色解析和登录控制；非 loopback 选项只改变地址检查，不改变认证或授权。

当前没有新增 TLS。独立 Compose 默认把宿主发布地址绑定到 `127.0.0.1:16001`，容器网络内使用服务名 `mo` 和端口 `6001`。需要跨主机或不可信网络部署时，必须另行提供经过验收的安全传输与网络策略。

### 健康检查

`mors ping` 使用现有 MySQL 客户端完成真实握手和 `PING`，凭证只从 `MORS_PASSWORD` 读取。镜像和 Compose 的 healthcheck 均调用该命令；进程存在或 TCP 端口开放本身不算 ready。

### 镜像与空卷

多阶段构建使用 Rust 1.97.1、Go 1.25.7 和 Debian bookworm 运行时。Go 二进制静态链接本仓库 Rust bridge，运行镜像不包含源码、Rust/Go 工具链或 MO 文件。

容器以 UID/GID 10001 运行，数据目录固定为 `/var/lib/mors`。镜像只创建空目录并设置所有权；首次启动由既有 bootstrap 路径创建数据库目录和持久凭证，命名卷在重启时保留这些事实。没有 MO 数据导入或卷复制。

镜像通过 `org.opencontainers.image.revision` 记录 mo-rust 提交，并保存 `/usr/local/share/mors/mors.sha256`。交付证据同时记录 Linux 镜像内二进制与宿主机回归二进制的 SHA256；不同平台的字节哈希分别报告。

### Compose 归属

`deploy/docker-compose.yaml` 是独立并排入口，默认资源为：

| 资源 | 默认值 |
|---|---|
| 镜像 | `mors:local` |
| 容器 | `mors-mo` |
| 卷 | `mors-mo-data` |
| 网络 | `mors-moi` |
| 宿主地址 | `127.0.0.1:16001` |
| 容器地址 | `0.0.0.0:6001` |
| 隔离级别 | `READ-COMMITTED` |

`deploy/matrixflow-mo.override.yaml` 用于 Matrixflow 的 `mo` 服务切换。它用 Compose `!override` 完整替换端口和卷声明，保留 Matrixflow 的网络归属和 profile。该模式复用 Matrixflow 的 `mo` 网络身份；并排验证使用独立 Compose。两个文件都归 mo-rust 所有，不要求修改 Matrixflow compose。

容器默认 `READ-COMMITTED` 与第 101 块 fresh MOI 验收配置一致；宿主机 CLI 默认 `REPEATABLE-READ` 不变。

## 验证与边界

- Go 测试覆盖默认拒绝 wildcard、显式开启、空密码拒绝、错误密码拒绝和成功认证/PING。
- Compose 配置展开检查确认独立资源、非 6001 宿主端口、健康检查及 Matrixflow 原卷移除。
- 最终容器验收覆盖空卷 fresh、健康状态、宿主与容器网络连接、错误密码、重连、容器重启后的目录读取和既有 MO 容器存活状态。
- 第 101 块选定的 47 份官方文件使用同一源码候选做功能回归；部署行为没有直接 MO 官方 SQL 文件，标记未知/待查。
- 本块只接受有界替换部署，不接受完整 Matrixflow 产品套件、完整 MO 兼容或开发替换达标线。第 103 块同机同负载评价不在本块范围。
