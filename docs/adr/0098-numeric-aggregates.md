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

## 2026-12-13 整数和二进制按位聚合

固定 MO 的 base_binder.go 将 DECIMAL64/128 先转 DOUBLE，list_agg.go 的
BitOpsSupportedTypes 只接受整数、BIT、BINARY 和 VARBINARY。bitops2.go 用首个非空值
初始化，再用 uint64 或等长字节逐项计算。临时服务实测空组和全空组均返回 NULL。
本项目在现有聚合绑定和分组状态中实现 BIT_AND、BIT_OR、BIT_XOR。整数按补码得到
无符号 64 位结果，二进制保留类型和宽度，复用标量等长检查，在组预算中计入实际字节。
直接字节字面量按固定服务的 VARCHAR 拒绝。BIT 列仍未实现。

固定解析器 keywords.go 仅将 BIT_AND 和 BIT_OR 注册为专用词，二者允许 ALL，
DISTINCT 在执行器拒绝并报 20101。BIT_XOR 的 ALL 和 DISTINCT 在固定服务报 1064。
本实现绑定时拒绝上述不支持的形态，不触发上游的 panic。沿用统计聚合的物理编译回退
和持久视图限制，窗口和分片状态合并不在此次范围内。无持久格式或权限变更。

## 2026-12-13 MEDIAN 的有界顺序统计

固定 MO 的 list_agg.go、median2.go 通过固定一元数值绑定，跳过 NULL，对非空组取第 k 个值。整数、FLOAT、DOUBLE 输出 DOUBLE，偶数个输入时先将中间两个数各转 float64 再求平均。固定服务的 FLOAT(1.1, 2.2) 中位数为 1.6500000357627869，与原件记录的 1.6500000953674316 有差异，保留差异。DECIMAL64 和 DECIMAL128 的结果为 DECIMAL(38, s+1)，精确计算带符号系数并检查溢出。拒绝无法表达的结果刻度和 DECIMAL256。

沿用数值聚合的绑定、编译回退、DISTINCT 和分组入口。每个需要的分组按实际扩容计入 4 MiB 状态预算，普通数值按单调的 DOUBLE 转换存储，定点数存相同刻度的 i128。对照固定 MO 的 selectKthNumeric，使用标准库 select_nth_unstable_by 原地选择中间值。偶数时再找左半组最大值，不额外分配排序副本。原有行级取消和预算检查保留。分组可沿用原行溢写，单组仍须装入预算。中位数不可通过各分块中位数合并，因此不使用 SUM/AVG 的局部合并路径。不开放持久视图、角色规则、窗口或 BIT 列。非有限 DOUBLE 和超出十进制精度的结果明确报错。

固定 mysql_sql.y 的单表达式聚合在第二个参数前的逗号处报告语法错误。仅对已解析为 MEDIAN 或三个按位聚合、参数超过一个且具有原始跨度的未引用调用，使用现有语法诊断器。嵌套表达式和合法多参聚合保留原有文法。旧持久文本解析与绑定层防御检查不变。
