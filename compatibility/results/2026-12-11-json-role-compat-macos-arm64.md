# JSON 构造字段和角色语句尾随注释：独立候选实测

macOS ARM64；源码基线为已合入暂存事务提交修复的 `main` `0c817fe64af567b6af65799e5a34c27ff823550a`。仅验证 JSON 构造函数的结果字段和已支持的用户、角色及授权语句的普通尾随注释。

| 身份 | SHA-256 |
| --- | --- |
| 修前普通 `mors` | `c8936312a5668fa2faf47172bf82bac6f543593d7cb2c1939fc0e06f4309b8d5` |
| 候选普通 `mors` | `f7e783f5f4377eef66cff780dfdc64dc5bfd865b298acb7d7764f203ef09a403` |
| 候选有效源码补丁（`crates`、`internal`） | `040531937f5811a39c99d624b1eb5b5c20f7c684aac840716c5e83ec7c74e47f` |

## 真实 MySQL 客户端

普通查询和服务端预处理的 `JSON_ARRAY`、`JSON_OBJECT` 返回类型 245、字符集 63、字段宽度 4294967295；验证空构造、字面量、列输入、值和二进制结果。直接 JSON 列和提取字段保持原有映射；固定 MatrixOne（MO）上的 `JSON_EXTRACT` 返回字符集 63，候选仍为 33。

`CREATE USER`、`CREATE ROLE` 和 `GRANT` 的普通尾随注释探针和目录读回与固定 MO 一致，未获授权的建角色仍返回 20101。候选继续拒绝语句内部注释和可执行版本注释（1235），并保留单语句限制。固定 MO 在参考探针中接受内部注释和尾随版本注释，这两项保留为兼容差异。六项定向 Go 竞态测试通过。

## 固定原始用例

MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`；官方 tester `309a0ca650e0c55e90292767fd61e4976818d66d`；tester 补丁 SHA-256 `7de6d54e64cfcde1f8181bf1d054facbf5e8c3dfe1efdc9fe2d0a218edf87812`，类和 JAR SHA-256 `59dd596e085da34b264c4bcc6d10e1a5eafc3765d71624bdb72497c428108fc3`。两组报告的原始用例和预期摘要逐范围一致，使用严格元数据比较、UTC、`REPEATABLE-READ` 和 6 秒 JDBC 读超时；`security/password.sql` 使用测试会话指定的用户与口令。

| 原始范围 | 修前匹配 / 比较 | 候选匹配 / 比较 | 候选退出码 | 候选首差行 |
| --- | ---: | ---: | ---: | ---: |
| `function/func_json_array.sql` | 4 / 46 | 15 / 46 | 1 | 9 |
| `function/func_json_array2.test` | 6 / 22 | 21 / 22 | 1 | 36 |
| `function/func_json_object.sql` | 3 / 42 | 13 / 42 | 1 | 6 |
| `function/func_json_object2.test` | 6 / 21 | 20 / 21 | 1 | 34 |
| `function/func_arrayagg.sql` | 31 / 57 | 32 / 57 | 1 | 21 |
| `security/password.sql` | 87 / 150 | 101 / 150 | 1 | 21 |
| `metadata`（2 个文件） | 34 / 34 | 34 / 34 | 0 | — |
| 合计（8 个文件） | 171 / 372 | 236 / 372 | — | — |

逐条对照：65 个原失败项转为匹配，新增失败 0；11 个保留失败项的实际输出有变化（两个 JSON 字段宽度对齐后仍有小数尾零差异，九个密码用例进入了后续校验）。两组均无忽略、异常、超时、漏报或未执行。六份原件整体仍失败，保留类型转换、小数表示、聚合和密码策略等差异。

## 整仓验证环境

本机 macOS `make check` 中止，以停止系统验证弹窗。整仓检查转入隔离的 Linux ARM64 容器，保留锁定的 Rust、Go 版本和捆绑 RocksDB。首轮并行链接被系统终止；串行且省去调试符号后，既有列对象损坏检测用例在容器的原生临时目录复现失败。挂载专用 macOS 临时目录后，同一 Linux 单测程序在该目录连续通过 25 次，整套 Rust 测试使用相同的测试临时目录设置通过。普通构建在 Go 模块网络超时后，从本机缓存的原始模块归档离线续验，保留 `go.sum` 校验。各次日志和退出码保留在 `target/delivery-checks/`。

Linux 容器分两段完成 `make check` 的各项检查：代码清单、108 项 Python、Rust 格式、Clippy、恢复插桩编译和 Rust workspace（1,996 通过、60 条件忽略）通过；随后普通发布构建、Go 全仓 `-race`、`go vet` 和 `mors version` 全部通过，续验退出 0。容器的改动源码、依赖锁定文件、Makefile 和项目规则与候选逐字节一致。Linux 普通制品 SHA-256 为 `81aab42c56625dcfb8f0e50aeea55b7d71e92e001071036978c1c6d3b52c97d9`；上文官方回放使用的是另行冻结的 macOS 制品。

原始报告位于 `target/mo-regression/isolated-{before,after}-*/`；每份 `summary.json` 保留候选、用例和测试器身份，`error.txt` 保留各条原始差异。候选专项、制品和构建输出位于 `target/delivery-checks/`。

| 原始证据 | SHA-256 |
| --- | --- |
| `after-json-constructor-collation-service.jsonl` | `6a09af3d9a9791ab75af035c62e32462604d4b3a646e5018d486e79999d72f83` |
| `after-role-ddl-suffix.jsonl` | `26315bc5787ed8b945755cf9cb282be101ec3720f84afd1e7210bfa64b12ac47` |
| `gateway.log` | `3e47976aa5e9b188a789564167ab70ba167f27889a77f3be53043acf8ab55eab` |
| `linux-bind-check.log`（通过 Rust 测试，随后模块下载失败） | `0ff13ab1d4fec5dec6cb3d845fcbbc3f7a0adb171ca6c37b30e0cbfcc42d7705` |
| `linux-offline-go.log`（普通构建与 Go 检查通过） | `fe35a051351f7e1d487c8dd71f867ae122019bcecea37a0351b8faab04a070ad` |
| 固定 MO JSON 线协议参考 `json-width-expressions-reference/mo-v2.jsonl` | `404d961e18241dbe6e020b17c3d2c6188cb48d9b48ab8afbdcff5c09a9f37b4e` |
| 固定 MO 角色线协议参考 `role-ddl-suffix-reference/mo.log` | `a9fca590795bceea180bbac9892455e0067748213aa9ba419b098ea25b84c20c` |
