# 0225 绑定后的比较类型与 JOIN 谓词求值位置

文本键的点查要求另一侧采用文本相等语义。VARCHAR 与整数比较时，文本值先进入数值域。按整数转出的单个字符串查找会漏掉同值的其他文本拼写。原有文本等值点查保留，单次装载的列统计、扫描程序和残余比较按各自能够证明的类型域选用。读锁及读候选复用主键前缀判断。常量类型和转换来自绑定，索引条件仍须由完整谓词复核。

JOIN 的单侧 ON 和 WHERE 条件只有在绑定后可证明无易变行为、子查询依赖或求值错误时才移到输入。易变或可失败的 ON 留在所属连接的候选配对上，WHERE 留在连接输出上。等值连接键仍定义候选配对，外连接继续补齐未匹配行。过滤器保留原有布尔求值规则和 CASE 分支。整个析取式可移动时才可提取公共条件或衍生单侧过滤器。

WHERE 中独立的同源文本列 LIKE 条件保留已有的扫描工作量保护，在既有候选裁剪和动态匹配阶段检查工作量。这个规则适用于列对，不用于 ON、OR 改写或转换类谓词。

固定 MO 的 [比较运算注册](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_operator.go)在绑定中选择可比较的类型。[DuckDB 的过滤下推](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/optimizer/pushdown/pushdown_projection.cpp)检查表示式的易变及异常属性。mors 以本机原有标量比较、三值谓词和哈希候选配对为契约。
