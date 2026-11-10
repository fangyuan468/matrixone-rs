# ADR 0012：向量文本及错误契约

- 日期：2026-11-10
- 状态：实现已验证的十进制、有限十六进制文本与错误子集。

固定 MO 源码的 `pkg/container/types/array.go` 对向量文本去除 ASCII 空格后，
逐项按目标浮点精度解析，并区分外层结构、元素转换和声明维度不符。
独立 MO 4.2.8/JDBC 差分也确认：`+1`、`02`、`.5`、`3.` 和数字间下划线
可用，空元素或非法元素报 20101/HY000 并标明 FLOAT/DOUBLE，外层结构错误
报 20101/HY000，声明维度错误报 20301/HY000 并给出预期和实际维度。
MO 接受输入元素中的空格，但 tab 等其他空白会成为无效元素。

替换内核现有的 JSON 文本解析：将字符串转换、有限值检查及 4096 维预算
继续放在 Rust 向量 owner；按 f32/f64 分别解析，保持负零和舍入精度。
类型化空向量仍合法，文本 `[]` 不合法。写入、CAST、指标、运算和切片复用
同一入口；字面量声明维度错误与距离计算的长度不一致采用已验证的不同错误。
这是对外 SQL 行为及错误的兼容调整，不改变 ABI、持久编码或事务语义。

初版仅实现十进制子集；本项目仍拒绝 NaN/Inf（MO 接受），不能依靠有损
JSON 表示假装支持。其他隐式转换及错误文本仍需对照。依赖的 MySQL 协议库
会包装部分服务端预处理执行错误，相关错误码仍不完全一致。

## 2026-11-10：十六进制有限值方案

补充实现 Go `strconv.ParseFloat` 接受的十六进制向量元素，保持原有向量
有限值和 4096 维限制。先校验 Go 格式（包括指数、下划线和指数饱和），
再用 `fhex` 的 f32/f64 按位舍入；不能先解析为 f64 再转 f32。固定种子
合成输入应逐位对照 Go，覆盖长尾数、舍入、次正规数和极大指数，另外以
隔离 MO/JDBC 验证 SQL 输入、错误和持久写入。该依赖只处理数值转换，
不得扩大权限、存储或协议边界；输入大小仍受现有请求预算限制。

独立实验中 [`hexf-parse`](https://docs.rs/hexf-parse/0.2.1/hexf_parse/) 拒绝
无法精确表示的值，不适合需要舍入的输入；[`lexical-core` 1.0.6](https://docs.rs/lexical-core/1.0.6/lexical_core/)
在所测 16 进制尾数/二进制指数配置下，把 `0x1p2` 解析成 256（Go 为 4），
30,014 个合成输入有 2,350 个位模式差异，因此未纳入运行时。
[`fhex` 2.0.2](https://docs.rs/fhex/2.0.2/fhex/) 为 Apache-2.0、无运行时依赖，
其宽松语法及极大指数需要前置校验和归一化，不直接作为 SQL 语法校验器。
NaN/Inf、预处理错误、完整向量类型和 ANN 仍是独立差异。

`lexical-core` 的最小复现使用 1.0.6、`default-features = false` 和
`parse-floats`、`power-of-two`、`format` features；release 构建运行：

```rust
use std::num::NonZeroU8;
use lexical_core::{NumberFormatBuilder, ParseFloatOptions};
const FORMAT: u128 = NumberFormatBuilder::new()
    .mantissa_radix(16)
    .exponent_base(NonZeroU8::new(2))
    .base_prefix(NonZeroU8::new(b'x'))
    .build_strict();
const OPTIONS: ParseFloatOptions = ParseFloatOptions::builder().exponent(b'p').build_strict();
let value = lexical_core::parse_with_options::<f64, FORMAT>(b"0x1p2", &OPTIONS).unwrap();
assert_eq!(value, 256.0); // Go strconv.ParseFloat 返回 4.0
```

实际内核对照 Go 的 `strconv.ParseFloat`：固定种子 20261110 的 100,036 个
合成输入在 f32/f64 的位表示或拒绝结果上一致；这是抽样，不证明所有输入。
该数值测试须显式运行 `cargo test -p mors-kernel vector_hex_matches_go -- --ignored --nocapture`，
依赖本机 Go；日常 `make check` 不自动运行。独立 MO/JDBC 对照 67 步，
有限值转换与失败写入样例一致，剩余建库影响行数和预处理错误码差异。
数据与执行条件见[证据](../../compatibility/results/2026-11-10-vector-hex-macos-arm64.json)。

新增 `fhex` 只在有限十六进制输入路径工作，不访问会话、权限或持久化；
校验和解析的字符串分配与输入长度成正比，bridge 请求限制为 65,536 字节。
转换没有额外的主动取消点，长输入的实际取消延迟尚未单独测量。

协议缺口评估：`go-mysql` 1.13.0 的预处理路径包装 handler 错误、响应层只
识别直接的 `*mysql.MyError`；查看的 1.16.0 源码同样如此，升级不能直接消除。
Vitess [MySQL 服务端接口](https://github.com/vitessio/vitess/blob/main/go/mysql/server.go)
提供 prepare/execute handler，但参数和结果与 Vitess 类型耦合；是否替换需要
另行验证认证、会话、资源限制和驱动协议，不能把接口存在当作迁移已完成。
暂不复制完整依赖或拦截网络包来掩盖错误。
