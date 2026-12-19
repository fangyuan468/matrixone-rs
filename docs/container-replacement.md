# mo-rust 容器替换入口

本入口提供独立 Linux 镜像、空卷初始化、认证健康检查、非 6001 宿主端口和 Matrixflow Compose override。接受范围以 [ADR 0170](adr/0170-container-replacement-listener.md) 和当次 CHANGELOG 验证记录为准；完整 MO/MOI 兼容与开发替换达标线仍由路线图统一判定。

## 1. 构建镜像

在 mo-rust 仓库根目录执行：

```sh
export MORS_REVISION="$(git rev-parse HEAD)"
docker build \
  --build-arg MORS_REVISION="$MORS_REVISION" \
  -f deploy/Dockerfile \
  -t mors:local .
```

核对镜像内源码提交和二进制：

```sh
docker image inspect mors:local \
  --format '{{ index .Config.Labels "org.opencontainers.image.revision" }}'
docker run --rm --entrypoint sha256sum \
  mors:local /usr/local/bin/mors
docker run --rm --entrypoint cat \
  mors:local /usr/local/share/mors/mors.sha256
```

镜像以 UID/GID 10001 运行，不包含构建工具链。直接依赖版本仍由 `Cargo.lock` 与 `go.sum` 锁定。

## 2. 独立并排运行

默认资源全部独立：容器 `mors-mo`、卷 `mors-mo-data`、网络 `mors-moi`，宿主只发布 `127.0.0.1:16001`。准备一个新的本地开发密码，以下值只是占位符：

```sh
export MORS_PASSWORD='<replace-with-a-local-development-password>'
export MORS_REVISION="$(git rev-parse HEAD)"
docker compose -f deploy/docker-compose.yaml up -d --build
docker compose -f deploy/docker-compose.yaml ps
```

`up` 创建一个空命名卷，mo-rust 首次启动时初始化目录。原有 MO 数据卷不会挂载到该容器。`mors-mo-data` 在普通 `down` 后保留，供后续重启使用。

宿主机连接参数：

| 参数 | 值 |
|---|---|
| host | `127.0.0.1` |
| port | `16001` |
| user | `root` |
| password | 上述 `MORS_PASSWORD` |
| database | `default` |

```sh
mysql --ssl-mode=DISABLED -h 127.0.0.1 -P 16001 -u root -p default
```

### Colima 的 loopback 端口转发

在已验证的 Colima 0.10.3 环境中，绑定到 `127.0.0.1` 的 Compose 发布端口监听在虚拟机 loopback 上，macOS 宿主可能因此连接不到 16001。容器健康且 `docker compose ps` 已显示端口映射时，若宿主连接返回 2003，可用独立 SSH 进程转发同一 loopback 地址，无需开放其他网卡或重启 Colima：

```sh
colima ssh-config > /tmp/mors-colima-ssh-config
chmod 600 /tmp/mors-colima-ssh-config
colima_host=$(awk '/^Host / {print $2; exit}' /tmp/mors-colima-ssh-config)
ssh -F /tmp/mors-colima-ssh-config -N -T \
  -o BatchMode=yes -o ExitOnForwardFailure=yes \
  -o ControlMaster=no -o ControlPath=none \
  -L 127.0.0.1:16001:127.0.0.1:16001 "$colima_host"
```

保持该进程运行，再从另一个终端执行宿主机连接。验收结束后按 Ctrl-C 关闭隧道并删除 `/tmp/mors-colima-ssh-config`。`ControlMaster=no` 和 `ControlPath=none` 保证转发随该进程退出，不留在 Colima 的共享 SSH 复用进程中。其他 Docker 运行时应先核对实际宿主 listener 和连接结果，再决定是否需要同类转发。

同一 Docker 网络内的客户端使用 `mo:6001`。健康检查也使用真实账号认证：

```sh
docker compose -f deploy/docker-compose.yaml exec mo \
  mors ping --listen 127.0.0.1:6001 --user root
```

可用环境变量：

| 变量 | 默认值 | 用途 |
|---|---|---|
| `MATRIXONE_IMAGE` | `mors:local` | 镜像名 |
| `MO_CONTAINER_NAME` | `mors-mo` | 容器名 |
| `MO_VOLUME_NAME` | `mors-mo-data` | 独立命名卷 |
| `MO_NETWORK_NAME` | `mors-moi` | 独立网络 |
| `MO_HOST_BIND` | `127.0.0.1` | 宿主绑定地址 |
| `MO_HOST_PORT` | `16001` | 宿主端口 |
| `MORS_USER` | `root` | bootstrap 用户 |
| `MORS_PASSWORD` | 必填 | bootstrap/healthcheck 密码 |
| `MORS_TRANSACTION_ISOLATION` | `READ-COMMITTED` | 新连接的事务隔离默认值。可设为 `REPEATABLE-READ` 固定事务数据读点 |

服务也可通过 `mors serve --transaction-isolation REPEATABLE-READ` 设置启动默认值。连接可在事务外用 `SET SESSION transaction_isolation` 或 `SET SESSION tx_isolation` 选择 RC 或 RR，`DEFAULT` 恢复启动值。 [事务契约与支持范围](adr/0203-service-repeatable-read.md)

首次启动会持久化用户名和密码摘要。重启时使用相同 `MORS_USER` 和当前密码；环境变量不会覆盖已持久化的旧密码。需要改密时使用既有 `ALTER USER` 路径，并同步更新健康检查使用的环境值。

## 3. Matrixflow Compose 替换

Matrixflow 原文件保留 `MATRIXONE_IMAGE`、`MO_CONTAINER_NAME`、`MO_HOST_PORT` 入口。mo-rust 的 override 额外替换启动命令、端口和卷，容器内仍提供 `mo:6001`，事务默认使用第 101 块已验收的 `READ-COMMITTED`。

先构建镜像，再设置占位配置：

```sh
export MATRIXONE_IMAGE='mors:local'
export MO_CONTAINER_NAME='mors-mo'
export MO_HOST_PORT='16001'
export MORS_PASSWORD='<replace-with-the-configured-matrixflow-admin-password>'
```

将两个路径替换为实际检出位置，先审查完整合并结果：

```sh
docker compose --profile launch \
  -f /path/to/matrixflow/optools/matrixflow/docker-compose.yaml \
  -f /path/to/matrixone-rs/deploy/matrixflow-mo.override.yaml \
  config
```

确认输出只包含 `mors-mo-data:/var/lib/mors` 数据卷和 `127.0.0.1:16001->6001` 后，由 Matrixflow 开发流程启动其 `mo` 服务：

```sh
docker compose --profile launch \
  -f /path/to/matrixflow/optools/matrixflow/docker-compose.yaml \
  -f /path/to/matrixone-rs/deploy/matrixflow-mo.override.yaml \
  up -d mo
```

该 override 使用 Matrixflow 的 `mo` 服务名、固定网络地址和 `matrixflow_moi` 网络，用于切换。需要保留原 MO 并排运行时，使用上一节独立 Compose。override 中的 `!override` 语法需要支持 Compose 合并规范的 Docker Compose；本仓库只验证实际记录版本。

显式连接配置可使用以下占位 DSN：

```text
root:<password>@tcp(127.0.0.1:16001)/default?charset=utf8mb4&parseTime=true&loc=UTC
```

Matrixflow 容器网络内将地址改为 `mo:6001`。账号密码必须与 Matrixflow 当前配置及 mo-rust 首启凭证一致，测试文件只使用占位值。

## 4. 安全与生命周期边界

- `mors serve` 默认仍只接受 loopback；`--allow-non-loopback` 是显式开放开关，所有模式都强制认证。
- 当前没有 TLS。保留默认宿主 loopback 绑定，并限制独立 Docker 网络的成员。
- 数据目录只接受独立空卷或 mo-rust 自己的持久卷；MO 文件格式不能直接复用。
- `docker compose -f deploy/docker-compose.yaml down` 停止并移除独立容器与网络，保留命名卷。卷删除属于数据删除操作，应由数据所有者单独决定。
- 镜像 revision、Linux 二进制哈希和宿主机回归二进制哈希应一并留档，不能用镜像标签替代源码证据。
