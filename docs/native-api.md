# Go / Rust 原生接口契约

状态：前三个只读函数已实现，其余为 P1/P2 接口设计约束，尚未进入 `mors.h`。
只允许 `internal/kernel` 调用 C ABI，只允许 `crates/bridge` 导出 C ABI。
核心 Rust API 不使用 C 指针、Go 对象或 wire protocol 类型。

## 已实现的 ABI v1.0

权威声明：[api/native/mors.h](../api/native/mors.h)。

```c
uint32_t mors_abi_version(void);
uint64_t mors_feature_bits(void);
const char *mors_kernel_version(void);
```

| 接口 | 行为 |
|---|---|
| `mors_abi_version` | 高 16 位 major、低 16 位 minor；当前 `1.0` |
| `mors_feature_bits` | 当前为 `0`；没有数据库功能位 |
| `mors_kernel_version` | NUL 结尾静态字符串 `0.0.1`；进程生命周期有效，不可写/释放 |

这些函数无状态、可并发调用，不持有 Go 指针，不建立数据库句柄。
Go 当前拒绝不匹配的 ABI major。新增查询接口时必须补充最低 minor 与必需能力检测，不能仅凭版本字符串推断能力。
能力位在定义对应契约与验收测试后分配，不能将“已写代码”直接映射为“已兼容 MO”。
当前测试覆盖真实跨语言调用、版本一致与功能位为零；尚未实施的生命周期与查询契约没有测试通过声明。

## ABI 演进规则

- major 变化表示已有布局、函数或生命周期契约不兼容；minor 只做向后兼容的增量。
- 固定宽度整数，显式枚举和长度；不跨边界传 Rust `String/Vec/Result`、Go slice/string 或 C++ 类型。
- 结构体使用 `struct_size` 与版本字段，为新增尾字段定义默认值；不直接修改已发布字段含义。
- 所有输入在信任边界校验长度、编码、上限、枚举和空指针；限制必须与真实分配前置校验一致。
- 请求原子失败或返回明确的部分进度/结果状态，不以空结果掩盖错误。
- 一次请求传完整 SQL/参数或一组控制操作；一次 fetch 返回批次；禁止按行、表达式或数据页来回调用。
- 公开 ABI 与内部 crate 版本分别管理；未来 wire protocol 与磁盘格式也独立版本化。

## 计划中的操作分组

下表是语义设计，不是已存在函数或可运行示例；实施时先写头文件与契约测试，再写调用方。

| 操作 | 输入 | 输出/约束 |
|---|---|---|
| Engine Open/Close | 数据目录、预算、配置版本 | 引擎句柄、恢复状态；目录独占锁；关闭前子对象收尾 |
| Session Open/Close | 租户/主体/角色、会话参数版本 | 会话句柄；Rust 校验身份关联，不能由 SQL 任意切租户 |
| Prepare | 会话、SQL bytes、参数类型 | 语句句柄、结果 schema、访问集合、目录/权限版本 |
| Authorize/Execute | 语句、参数批次、绑定版本的权限决策 | 游标或受影响行数；决策只对当前请求及对象集合有效 |
| Fetch/Release | 游标、批次字节/行预算 | Arrow schema/array 租约、EOF；调用方显式释放 |
| Begin/Commit/Rollback | 会话、支持的事务属性 | 事务状态；提交结果包括 committed/aborted/unknown |
| Cancel | 独立请求 ID | 幂等取消请求；不保证已越过持久提交点的写入回滚 |
| Inspect/Configure | 明确命令、作用域、权限上下文 | 健康/指标/受支持配置的类型化响应 |

BEGIN/COMMIT 等 SQL 与类型化事务操作都调用同一个 Rust 状态路径，不维护双套事务状态机。
P1 单一受限身份也必须绑定会话，不能为以后多租户留下无检查通用入口。
管理操作不能依赖不受审计的任意 SQL 或直接写存储文件。

## 句柄、所有权与关闭

计划使用不透明、可校验代际的整数句柄。bridge 持有具体对象；调用方不能解引用 Rust 对象地址。
跨类型、关闭后、跨引擎或失效句柄返回明确错误，不得触发 use-after-free。
这只需要 bridge 内部针对现有四类对象的句柄管理，不建立插件注册框架。

| 对象 | 创建方 / owner | 释放规则 |
|---|---|---|
| 请求字节与参数 | Go | 默认只借用到同步调用返回；Rust 需保留时立即复制到计费内存 |
| Engine/Session/Statement/Cursor | Rust bridge | Go wrapper 显式 Close；子对象关闭或取消完成后才释放父对象 |
| 结果 schema 与批次 | Rust / Arrow producer | Go 借用租约，编码完成调用 release；禁止释放后保留指针 |
| 错误文本/详情 | Rust | 复制成 Go 值后调用配套释放；不能用 Go/C 通用 free 释放 |
| 版本静态字符串 | Rust 静态区 | 永不释放 |

显式 Close 为主；Go finalizer 只能作诊断/兜底，不是确定回收机制。
正常关闭等待在途调用结束。强制关闭先标记停止准入并发出取消，不能直接释放仍被 native 调用使用的对象。
重复关闭要返回可预测状态；错误释放也不能释放别的请求对象。
引擎关闭不得使仍未释放的批次成为悬垂指针：保留其底层内存至租约归零并继续计费，或在关闭前明确拒绝完成关闭。

遵循 [cgo 指针规则](https://pkg.go.dev/cmd/cgo)：Rust 不保存任意 Go heap 指针，不在 native 内存嵌入未满足规则的 Go 指针。
首版异步任务持有 Rust 拥有的上下文；Go 只保存句柄值和自己的请求状态。

## 批量结果与背压

目标采用 [Arrow C Data Interface](https://arrow.apache.org/docs/format/CDataInterface.html) 的 schema/array 表示和所有权契约；
参考 [C Stream Interface](https://arrow.apache.org/docs/format/CStreamInterface.html) 的 schema 一致、拉取式批次生命周期。
该选择尚无运行时依赖或实现，P1 需验证具体库、逻辑类型映射与 Go 编码器可用性。

- schema 显式映射 MO/MySQL 类型，包含 decimal、NULL、时间与变长值；不能只把物理 bytes 当作逻辑类型。
- 同一游标 schema 固定；读取顺序有定义，EOF 与错误分开，空批次不能无限忙循环。
- Rust 拥有批次及 release callback，Go 按当前批次编码后释放；不能保留任意 native 切片到租约外。
- 拉取受最大行数、最大批次字节、累计在途字节限制；超大单值返回受控错误或使用明确的大值策略。
- 客户端写入阻塞时停止拉取；断连取消查询并释放所有未完成批次。
- Arrow 可减少跨语言结果复制；MySQL wire 编码、格式转换和 socket 写入仍有实际成本，不能宣传整条路径零复制。
- C Stream 的阻塞拉取本身不解决取消、线程安全和内存预算，需要额外控制路径及契约测试。

## 并发与取消

- Engine 可被多个会话共享；同一 Session 默认串行执行，与 MySQL 连接状态对应。
- 同一 Statement/Cursor 不允许并发 Execute/Fetch；独立 Cancel 不受其长调用锁阻塞。
- 多线程 release 与 Close 的允许组合必须在实现时固定，未允许的组合返回错误而非数据竞争。
- 排队、执行、I/O、spill、后台工作均能观察取消；I/O 中断能力不足时需给出超时界限。
- COMMIT 一旦成功持久化，后到取消不能改报 aborted。连接中断时未知结果单独反馈，不能自动重试非幂等写入。
- cgo 同步调用占用执行资源；查询 worker 数、Go 请求并发和 native 线程数统一受预算控制，不能各自无限开线程。

## 错误与 panic

错误模型至少区分：参数/句柄错误、不支持、语法/类型错误、权限拒绝、资源不足、取消、事务冲突、I/O、损坏、内部错误。
SQL 错误携带稳定内部码、SQLSTATE、必要的 MO/MySQL 外部错误码及可脱敏消息；映射由协议层统一完成。
程序错误与内存不安全不能被包装成查询成功。

Rust panic 不得穿越 C ABI。对可恢复的展开在边界转换错误，但共享状态可能受损时引擎必须停止服务并等待恢复。
abort、OOM 或 native 库崩溃不能靠 `catch_unwind` 恢复；同进程模式依赖进程重启和持久恢复。
参考 [Rust FFI](https://doc.rust-lang.org/nomicon/ffi.html)，不得以异常捕获替代所有权与状态正确性。

## 新增 ABI 的验收清单

1. C 布局/版本、Go→C→Rust 实际调用、未知枚举与不支持能力。
2. 输入空值/长度溢出/无效编码；失败无句柄泄漏，成功与失败释放均正确。
3. 多会话并发、取消和关闭交错；不跨租户/会话复用语句或授权。
4. 慢消费、断连、超大值、内存压力、阻塞 fetch 时取消、未释放批次关闭。
5. SQLSTATE/错误码、affected rows/EOF/事务结果与 MO 差分。
6. Rust/native 的 sanitizer 或对应内存工具检查；Go race 只能覆盖 Go，不能证明 native 无数据竞争。

当前 `make check` 只覆盖已实现的版本接口；本清单随相应功能加入门禁。
