# Changelog

记录实际交付。日期使用 Asia/Shanghai；未实现能力记录在能力矩阵和路线图中。
每次变更都应补充用户可见变化、验证、已知限制以及格式/接口兼容性影响。

## [Unreleased]

### 2026-11-29 — 仓库首页

- Changed：更新仓库首页，加入适配浅色和深色的项目字标、居中导航、本地构建和设计文档入口。
- Validation：检查 Markdown 渲染、链接目标及字标，核对构建命令和版本输出与当前架构基线一致。
- Limitations：当前首页描述架构阶段和版本查询能力。项目接口与兼容声明保持现有范围。

### 2026-11-10 — 架构基线与跨语言构建骨架

#### Added

- 创建 `fangyuan468/matrixone-rs` 私有仓库。
- 明确最终目标：替代 MO 的对外能力；Go 应用层、Rust 完整数据库内核。
- 架构、目录及文件职责、原生接口、能力矩阵、实施阶段与 ADR 文档。
- 固定 MO 参考提交 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。
- 两个 Rust crate：`mors-kernel`、`mors-bridge`；Go 的唯一原生适配包 `internal/kernel`。
- C ABI 版本、内核版本和能力标识查询；`mors version` 命令。
- Rust 格式、Clippy、测试、Go race/vet 与跨语言链接检查；Linux/macOS CI 配置。
- Apache-2.0 许可证、来源说明和仓库开发规则。

#### Changed

- 设计定位从“兼容 MO 内部实现”收敛为“外部能力对齐、内部独立设计”。
- 按用户要求先交付架构；早期未完成的 SQL/存储草稿不纳入提交。

#### Validation

- 本地 macOS arm64：`make check` 通过，Go 能调用 Rust 静态库并读取 ABI/版本。
- 固定工具链后的首次 `make check` 因并行触发 rustup 安装冲突失败；串行恢复工具链后完整复验通过。
- `rustup toolchain install 1.97.1 --profile minimal --component rustfmt --component clippy` 完成工具链恢复，但附带自更新因缺少 `rustup-init` 返回 1；之后已实际运行 Cargo 与完整构建确认可用，未调整全局配置。
- 9 份 Markdown 文档中的 27 处本地链接/锚点检查通过；仅 `internal/kernel` 使用 cgo。
- 版本输出 `stage=architecture`、`feature_bits=0`，不声明数据库能力。
- `git diff --cached --check` 首次发现末尾空行，修正后通过。
- `actionlint v1.7.12` 检查 CI 工作流通过；仅作为开发验证工具，未加入项目运行依赖。
- [首次远端 CI](https://github.com/fangyuan468/matrixone-rs/actions/runs/42763813532) 对提交 `bf745be` 返回 `startup_failure`，没有 job 或 check-run 日志；GitHub CLI 提示可能是工作流问题，但 API 未给出具体错误，错误页读取超时，根因为 **Unverified**。Linux/macOS 远端构建均未执行，不能声明跨平台验证通过。

#### Limitations / Compatibility

- 尚未实现数据库服务、SQL、认证授权、事务、存储、索引或 MO 迁移工具。
- 当前不能替代 MO，未测量数据库性能、内存或 CPU 收益。
- C ABI v1 当前仅三个只读查询函数；未来查询接口仍是设计草案。
- Arrow、SQL parser、执行器、存储引擎和共识组件均未引入运行时依赖。
