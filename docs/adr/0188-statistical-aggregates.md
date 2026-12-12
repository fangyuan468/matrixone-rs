# ADR 0188：分组方差与标准差

以固定 MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/colexec/aggexec/vardev2.go` 和 `pkg/container/types/decimal.go` 为准。Rust 共享聚合绑定支持总体和样本的方差、标准差及别名。每组保存非 NULL 的计数、和与平方和，总体单值返回零，样本单值和空输入返回 NULL。抵消误差按固定参考的八倍最小间距归零；整数和浮点输入返回 DOUBLE，DECIMAL64/128 返回精度 38 且沿用 AVG 的标度。

复用逐行分组、DISTINCT 与按序外排。物理编译器回退到共享聚合器；统计运算保留输入顺序，留在逐行执行路径，暂不接入 JOIN 顺序交换和部分或并行聚合合并。持久视图、角色改写执行沿用原功能边界。本批保持存储格式、预算和比较规则。

普通网关回归覆盖文本 SQL、二进制 PREPARE、分组 JOIN、空输入、样本基数、DISTINCT 和错误诊断。窗口、持久 BIT 类型、DECIMAL256 和位聚合分别验证。
