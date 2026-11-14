# ADR 0121：日期时间、随机表函数与相关整数 CROSS APPLY

日期：2026-11-14。状态：已实施；接续 ADR 0099、0115、0120。

## 决定

`series.rs` 统一负责生成来源的参数绑定、输出 schema 和执行计划。静态查询与 `INSERT ... SELECT` 复用 ADR 0120 的行访问接口；动态相关来源在实际左行上重新绑定参数。整数系列保留既有方向、边界、NULL、步长和错误语义。

日期时间系列使用固定 MO 的日历间隔：年、季度和月按日历推进并裁剪到月末，周、日、小时、分钟、秒和微秒使用固定间隔；正负方向决定终止条件。内部保持六位微秒 DATETIME，结果 scale 取起止文本的小数位最大值并封顶 6。文本起止参数沿用固定 MO 的计划类型 VARCHAR，显示时按该 scale 截断；显式 DATE/DATETIME 参数保持 DATETIME 输出和原生六位值。复用锁定的 chrono，不引入新的日期组件。

`generate_random_int64` 与 `generate_random_float64` 按固定 MO 的参数形状生成序号和随机值。`random_go.rs` 移植 Go `math/rand` 的状态推进、有界整数、均匀浮点、指数及正态算法，包括 cooked 表和 Ziggurat 常量，保证相同 seed 的值序列一致。Go BSD 许可及来源记录保留在源文件和 NOTICE；这只是源码算法复用，不增加 crates 依赖、Go 运行时调用或外部服务。

本块只放开一个存储左表与一个相关整数 `generate_series` 右来源组成的 `CROSS APPLY`。JOIN binder 在右来源绑定阶段将左表列引用保存为内部连接列，执行时逐左行生成右侧行；准备阶段只绑定形状和类型，不要求左行值。左表权限、系统表可见性、取消、最大对数及中间结果字节预算沿用 JOIN owner。EXPLAIN 在输出 Project / CROSS APPLY / Table Scan / Table Function 文本前执行同一真实准备路径，不伪造未准备计划，也不执行表函数行。

通用 `LATERAL`、`OUTER APPLY`、其他相关表函数、多左表 APPLY、系列列别名、随机来源参与 APPLY 及持久表函数视图仍拒绝。本项不改变 C ABI、wire 结构或持久格式，格式保持 v64。

## 参考与验证

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `generate_series.go`、`genrandom.go`、日期时间/间隔实现和官方原 case/result 是行为依据。随机算法对照本机 Go BSD 源码，seed 42 的官方五组输出同时由算法单测和 SQL 集成测试覆盖。

最终守护范围固定为随机算法单测及 `generate_series`、`joins`、`derived_tables`、`insert_select` 四个测试目标；官方验收只执行未改 `function/table_func_generate_series.test`。日期日历方向、微秒 scale、随机流与参数诊断、APPLY 行结果及计划、权限、事务和写入边界均在这组范围内。

Confirmed：最终二进制 `c2eea141c4273562dfdf0e834aae5b3826a3944a332b1c9f4e85237974e22d29` 上官方原文件 **56/0/0/0**，最终同一源码候选的 **20 项 Rust、0 失败、0 忽略**，release build、严格库 Clippy、fmt、inventory 和 diff check 通过。原 34 剩余 31 份未执行；中间 55/1 候选及启动超时证据保留，不加总。详见[逐文件回归与审计](../mo-regression.md#2026-11-14-generate_series-完整原文件块)。
