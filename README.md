<div align="center">
  <img alt="matrixone-rs" src="docs/assets/matrixone-rs.svg" width="400">
</div>

<p align="center">
  <a href="#本地构建">本地构建</a> ·
  <a href="docs/compatibility.md">兼容矩阵</a> ·
  <a href="docs/architecture.md">架构设计</a> ·
  <a href="CHANGELOG.md">变更日志</a>
</p>

## matrixone-rs

matrixone-rs 是一个以 MatrixOne 兼容为目标的数据库项目。项目以 MatrixOne 的对外行为为基线，采用 Go 网关和独立的 Rust 数据库内核。

当前版本处于架构阶段。可以构建 `mors` 并读取内核版本、原生 ABI 和能力位。数据库连接与 SQL 执行仍在开发。

## Go 网关与 Rust 内核

Go 侧负责客户端协议、会话、认证和权限策略。Rust 侧承担 SQL 执行、事务、索引、存储和恢复。当前已接通进程内 C ABI 的版本查询路径，职责及后续接口见[架构设计](docs/architecture.md)和[原生 API](docs/native-api.md)。

## 本地构建

构建需要 Go 1.25.7、Rust 1.97.1、Make 和支持 cgo 的 C 工具链。从仓库根目录运行：

```sh
make build
./bin/mors version
```

预期输出：

```json
{"kernel_version":"0.0.1","abi_major":1,"abi_minor":0,"feature_bits":0,"stage":"architecture"}
```

## 设计与兼容性

- [兼容矩阵](docs/compatibility.md)记录 MatrixOne 对外能力的覆盖范围和验收条件。
- [架构设计](docs/architecture.md)与[代码组织](docs/code-layout.md)说明模块职责和依赖方向。
- [路线图](docs/roadmap.md)与[设计决策](docs/adr/0001-go-application-rust-kernel.md)记录实施阶段与架构取舍。

## 开发

使用 `make check` 验证 Rust、Go 与跨语言构建。开发流程见[开发规则](AGENTS.md)，历史验证结果见[变更日志](CHANGELOG.md)。

## 许可证

[Apache License 2.0](LICENSE) · [第三方声明](NOTICE)
