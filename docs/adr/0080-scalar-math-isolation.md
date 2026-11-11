# ADR 0080：标量数学函数隔离方案

- 日期：2026-11-12
- 状态：提议与实验；没有接入 SQL，未增加兼容性声明。
- 依据：内核基线 `7e1fef5c276b872c3db73c7a207f678ac180dce2`；MO 源码
  `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。

## 目标与优先级

已复制的全量首差证据有 992 条文件首差，其中 200 个不同文件首先返回
`function is not implemented`。SQL 中的函数名只是粗筛：一个查询可能有多种函数，
每个文件的后续失败也可能由其他功能或连锁错误导致。不能据此推断修复后可通过 200
个文件，也不能把多函数次数相加。完整 MO 外部能力目标不变。

优先实验一组可用现有 `Cell::Int`、`Cell::Float` 和 `NULL` 表达的函数：`LN`、
`LOG`（一参及二参）、`LOG2`、`LOG10`、`EXP`、`POWER`/`POW` 和 `PI`。
六份原始数学文件的首差都涉及这个簇；它们同时覆盖嵌套表达式，后面还涉及其他未
支持的语法和类型。`PI` 本身不代表 `SIN`、`DEGREES` 等调用它的外层函数已完成。

后续按各自 owner 和真实依赖继续，而非只做这组函数：

| 能力 | 先核对的边界 | 与本次关系 |
|---|---|---|
| 其他数学/三角函数 | 标量 `ABS`/`SQRT` 与现有同名向量函数的绑定分派、定义域、返回类型 | 复用同一标量执行入口，不复用向量语义 |
| `HEX` / `CONV` | 整数与浮点转换、字节和 UTF-8 的区别、进制/溢出、输出长度预算 | MO `func_unary.go:4724`、`func_binary.go:2532`；现有 `Cell::Text` 不能代表任意二进制，先差分；现有 `fhex` 用于浮点字面量解析，不能假定它是字符串 HEX 的实现 |
| `COALESCE` | 类型合并、短路及未选分支错误、参数、空结果字段 | 由绑定和表达式 owner 协调，不能把它当作严格求值的普通数学函数 |
| `BIT_AND` / `BIT_OR` / `BIT_XOR` | 聚合空集、NULL、无符号结果、分组及预算 | MO `list_agg.go:403` 标记为聚合；当前 `aggregate.rs` 只识别 COUNT/MIN/MAX，不能当标量注册 |
| `NOW`、日期和时间函数 | 语句时间、时区、日期类型及参数转换 | 与列类型/会话时间边界协调；本阶段不实现日期时间列存储 |
| 几何及其他函数 | GEOMETRY、JSON、权限/外部 I/O 等各自契约 | 保留在完整目标中，不能用数学簇的结果代替 |

## 参考与语义

MO `pkg/sql/plan/function/list_builtIn.go:7009,7309,7330,7361,7382,7564,7585`
注册 binary64 返回类型；`func_builtin.go:3389,3499-3532` 和
`pkg/vectorize/momath/math.go:58-95` 给出计算与错误，
`baseTemplate.go:730,3507` 把对数的定义域错误转换成 NULL。
`LOG(x)` 使用自然对数；`LOG(base,x)` 要求底数为正且不为 1、真数为正，
按 `ln(x)/ln(base)` 计算；严格函数遇 NULL 返回 NULL。`EXP` 溢出走错误；
`POWER` 在 `func_binary.go:6613` 将 `math.Pow` 的结果直接放进向量。
其 NaN/Inf 经真实 SQL、JSON/bridge 和 MySQL 协议后的行为尚未验证，不能凭探针
推断为 NULL 或错误。当前 `internal/gateway/result.go` 的浮点编码显式拒绝非有限值；
主线需用真实参考服务厘清该跨边界契约后再决定如何处理。

对照 [DataFusion 49.0.2 `log.rs`](https://github.com/apache/datafusion/blob/f43df3f2ae3aafb347996c58e852cc378807095b/datafusion/functions/src/math/log.rs)：其单参数 `log(x)` 默认以 10 为底，
还保留 Float32 返回类型；直接接入会改变 MO 语义和字段类型。DataFusion 的 Apache-2.0
实现可作设计参考，但引入整套 Arrow/DataFusion 对当前单值路径的依赖、资源与集成成本
没有得到证明，不作为本阶段依赖。Rust 标准库和 `libm` 0.2.16（MIT）均经过实测，
前者无新增依赖，后者在独立临时 Cargo workspace 使用默认 feature；二者都不能保证逐位
等同当前 Go 标准库。`libm` 在当前 Rust 1.97.1 构建产生 18 条第三方
`unstable_name_collisions` 警告，项目 Clippy 门禁尚未验证；当前没有增加依赖或复制其源码。

## 实验观察

可复现过程和机器结果见 [实验说明](../../experiments/scalar-math/README.md)及
[逐项证据](../../experiments/results/2026-11-12-scalar-math-isolation-macos-arm64.json)。
在 macOS arm64、Go 1.25.7、Rust 1.97.1 下，对 3180 个合成输入逐位/分类比较：
Rust 标准库与 Go 参考的结果有 295 个不同，`libm` 有 249 个不同；10 组定义域、NULL
和溢出边界在三种实现上按实验内预期分类。合成输入覆盖范围有限，统计不是 SQL 通过数，
NaN 只比较分类、不比较 payload。数值精度和性能不可由此推广到其他架构。

`func_math_power.result` 的 `POWER(10,100)` 期望为 `1.0000000000000002E100`；
Go 探针的二进制为 `54b249ad2594c37e`，两个 Rust 候选均为 `54b249ad2594c37d`。
反过来，同一上游 `LOG(3,9)` 期望为 2.0，当前 Go 探针得到大 1 ULP 的数。
探针复用了 Go `math` 和源码中的定义域判断，但不是 MO 服务；其 Go 版本、架构与上游
result 的生成环境是否一致为 **Unverified**。官方 tester 的 `RSCell.java:33-105`
允许部分浮点误差，因此逐位不同不等于官方用例失败，逐位相同也不等于 SQL 兼容。
在统一记录容差、字段和真实驱动结果前，不为最后一位差异单独移植 Go 算法，也不声明
采用任一数学库即可完整兼容。

另有已确认的测试器风险：`RSCell.equals` 在比较数字时先取差的绝对值，之后除以带符号的
期望值，负数时负比值总是小于正容差。对同一 tester 的编译类直接调用，FLOAT、REAL、
DOUBLE、DECIMAL、BIGINT 和数值 VARCHAR 下，`-1` 与 `-999` 以及 `-1` 与 `999` 均被
判为相等；INTEGER 和 `1` 对 `999` 的对照判为不等。见[独立复现](../../experiments/results/2026-11-12-scalar-tester-comparison-macos-arm64.json)。
这些只证明 cell 比较器的缺陷；具体原 SQL 是否触发取决于测试器使用的实际 JDBC 类型和
结果路径。后续真实负数差分须在官方 runner 之外逐值比对，不能只凭其成功数宣称通过。

## 原始基线和接入门禁

固定 MO 源和 tester，以 `--jobs 1` 和 `127.0.0.1:56137` 将六个原始 `.test`/`.result`
在与首轮相同 SHA-256 的基线二进制上串行重跑。记录见
[官方基线](../../experiments/results/2026-11-12-scalar-math-official-baseline-macos-arm64.json)：

| 文件 | 匹配 | 不匹配 | 上游忽略 | 异常 |
|---|---:|---:|---:|---:|
| `func_math_exp.test` | 16 | 23 | 0 | 0 |
| `func_math_ln.test` | 16 | 22 | 0 | 0 |
| `func_math_log.test` | 16 | 31 | 0 | 0 |
| `func_math_log10.test` | 16 | 22 | 0 | 0 |
| `func_math_log2.test` | 16 | 22 | 0 | 0 |
| `func_math_power.test` | 16 | 35 | 0 | 0 |

六文件均失败；文件级未执行、超时、测试器基础设施错误及结果解析诊断均为 0。
匹配项包括建表、插入和清理，不能计为函数通过；155 个不匹配中包含建表后找不到表等
连锁失败，不可把它们全归因于数学函数。六文件逐项计数与首轮完全一致；这两次执行
针对同一文件和二进制，**不与首轮相加**。六个 `success.txt` 未出现 SELECT 语句；
本次未执行全量 1009 文件。

后续只读核对主线提交 `e0170c91aa1d73ce17c526eeaaccc79d13c5d890` 的
`compatibility/results/2026-11-12-integer-32-full-suite-macos-arm64.json`：
六份文件在该次领域执行中仍全部失败，各文件匹配、不匹配、忽略与异常的汇总数与上表
相同，均未选入隔离复跑。逐文件 case/result 哈希与固定 MO 源码一致，也与本分支基线
记录的组合哈希一致；MO 和 tester 版本一致。主线该次二进制 SHA-256 为
`03dbcf1edcc8a9fdd32468c1a13f3b89f12c616d7798b3a2696cd70eab43a98e`，不同于
本分支基线二进制。这里仅核对了文件级汇总，**不能推断逐条结果完全相同，也不能把
两次计数相加**；本分支没有重跑或修改主线的全量回归。

再只读核对主线 `02dfe4f0eb5cdf64db2a851447823a973dc96b81` 的
`compatibility/results/2026-11-12-decimal-full-suite-macos-arm64.json`：
同六份文件的原始输入哈希、MO 与 tester 版本仍一致；此次领域执行分别为 EXP 19/20、
LN 19/19、LOG 16/31、LOG10 19/19、LOG2 19/19、POWER 19/32（匹配/不匹配），
合计 111/140，忽略、异常和文件级基础设施阻塞为 0，均未选入隔离复跑，六文件仍全部
失败。该次二进制 SHA-256 为
`fae6ab67921b1463469f4172c25d5af3a151fbf7e2f91e313c9956ef933f2aab`。
这些仅是文件级汇总；未核对逐条 SQL 身份，不能推断新增匹配是否为函数通过，不能把
本次与其他二进制的计数相加，也不能代表后续提交的结果。

现有 `bind.rs:217-272` 在 `expr.rs:303-377` 执行前拒绝未知函数；只新增隔离文件无法
使原 SQL 调用实验代码。按照本分支隔离边界停止接入，由主线在当前类型工作完成后串行：

1. 确定现有类型、隐式转换和 NULL 型参数的完整绑定/错误契约；在主线更新绑定，确保
   空表、全 NULL、预处理、视图及字段名/精度由绑定结果决定。`Cell::Int` 转 `f64` 的
   大整数舍入需与 MO 实测，不直接套用当前混合算术的 2^53 限制。
2. 在内核表达式层按正确参数个数调用内聚的数学实现；错误、非有限值和取消遵循已有
   执行与跨语言边界，避免静默接受尚未确定的输入。不同架构及极值的数值差异应记录，
   不用逐个常量打补丁。
3. 完成真实 MySQL 文本/服务端预处理差分，包括 NULL、非法定义域、溢出、负零、空结果、
   列值、嵌套调用及相关字段；检查资源预算与取消。若接触 ABI/存储，另执行相应门禁。
4. 用原始六文件重新验收，保留每个 case/result、二进制和 tester 的哈希，区分失败、
   上游忽略、连接连锁异常、未执行和基础设施错误。按文件和 SQL 身份与首轮去重比较，
   再补受影响守护集、`make check`、`make experiments`、`make inventory` 及兼容性矩阵。

本分支不修改内核注册、执行、类型、存储、网关或官方 runner；无新依赖、数据格式、
配置、凭证或部署变更。

## 阶段集成提示（最终交接待主线当前轮结束）

- 主线提交 `02dfe4f` 已将 ADR 0080 用于 32 位整数；本分支的数学 ADR 与之编号冲突。
  主线仍在新增能力，最终交接时须先按其结束后的占号重编号，再调整引用。两个分支都
  修改了 `CHANGELOG.md` 和 `docs/code-size-report.md`，集成时须手工合并变更记录并
  重新生成清单，不能直接覆盖主线版本。
- `run_official.py` 只接受记录的基线二进制哈希，并假设 runner 的监听参数为
  `127.0.0.1:0`；它不会保留主线 runner 在 `02dfe4f` 中提供的
  `upstream_skipped_files`、`file_infrastructure_errors` 和
  `global_infrastructure_errors`。验收新二进制前须适配并重新验证这些约束和分类；
  原始上游忽略、异常、未执行与基础设施错误均不可算通过。
- 主线当前轮结束后，另行冻结已验证提交、最终文件边界和集成计划；由主线串行接入
  并执行受影响守护集与完整门禁。本提示不是最终交接，也不授予本分支集成权限。
