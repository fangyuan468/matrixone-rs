# ADR 0098：有界数值聚合

## 决定和依据

在 ADR 0078 的单表分组执行路径上增加 SUM、AVG，包括 DISTINCT、空输入、NULL、分组、HAVING 和已支持的预处理形态。按绑定时的输入类型选择累加器：有符号/无符号整数分别以 int64/uint64 检查溢出，浮点以 float64 累加，DECIMAL 保留精度并以 38 或 65 位为界；AVG 在结束时按非 NULL 行数计算。分组和 DISTINCT 沿用 4 MiB 状态预算与取消检查。复杂查询、窗口、spill 和聚合视图仍受 ADR 0078 的限制；本项不改变持久化格式或 ABI。

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`having_binder.go::BindAggFunc`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/having_binder.go#L137) 将实参送入函数绑定，[`type_check.go::fixedUnaryAggTypeCheck`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/type_check.go#L265) 对支持的参数类型不做隐式转换；[`list_agg.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_agg.go#L129) 及 [`sumavg2.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/aggexec/sumavg2.go#L37) 定义返回类型、溢出和 DECIMAL AVG scale。适配行为而不复制其向量执行框架。官方 `function/func_aggr_sum.test/.result`、`func_aggr_avg.test/.result` 的整数 SUM 为 BIGINT、AVG 为 DOUBLE；原文件未改。
- 已安装的隔离 `matrixorigin/matrixone:4.2.8` 镜像和 Connector/J 对整数 SUM/AVG 实测返回 DECIMAL，且可求和超过整数范围。该镜像是否对应固定源码版本 **Unverified**；本阶段以固定源码和原 result 为基线，不能声称与该镜像一致。DECIMAL(10,2) 实测 AVG scale 8，符合固定源码 scale 规则；32 步输入、输出及摘要见[差分证据](../../compatibility/results/2026-11-12-numeric-aggregation-probe-macos-arm64.json)。
- 复用项目已锁定 `bigdecimal` 的精确十进制和整数算术，明确检查精度及对 AVG 商四舍五入；避免由浮点中间值丢失 DECIMAL 精度。沿用现有 sqlparser、Rust 集合及事务/授权路径，没有新增依赖。SQLite 的动态类型聚合和 DataFusion 的执行架构不直接满足当前 MO 类型及有界执行契约，暂不引入。

## 限制

单参数支持已实现的整数、FLOAT/DOUBLE、DECIMAL 列及直接十进制字面量；文本、BOOL、日期和向量不做隐式数值转换。聚合以固定绑定类型而非单行值的存储形态区分无符号窄整数；空值不参加累加和 DISTINCT。无 GROUP BY 的空输入返回一行 NULL，有 GROUP BY 的空输入不产生组。DECIMAL AVG 根据输入 scale 选择 `max(scale, min(12, scale+6))`，使用精确整数商进行半位远离零的舍入。普通和预处理结果沿用已有网关及授权路径；直接投影的 NULL 和 DISTINCT 标签做有限规范化。

聚合中间 DECIMAL 在每次累加时严格按输出的 38/65 位十进制精度检查，比固定 MO 使用的二进制 Decimal128/256 范围更保守；浮点累加得到非有限值时明确报错，而固定源码的 `float64OfCheck` 允许无穷大。这些都是已知外部差异，不能作为完整溢出对齐声明。复合 DECIMAL 算术、隐式转换、完整标签与错误信息、聚合持久视图、并行累加顺序及完整参数类型尚未实现；预处理的裸 `?` 仍由现有绑定器先替换为 NULL，执行时按实际值重新绑定，元数据可能发生变化。现有 `aggregate::needed` 同样拦截 SUM/AVG 持久视图，防止旧读取器静默打开无法理解的定义。

验证及仍有差异以兼容矩阵、回归记录和 CHANGELOG 的实际结果为准。
