# ADR 0117：有限标量除法与取模

日期：2026-11-13。状态：有限子集实施，完整数值和 SQL 模式待继续。

## 决定

在现有表达式绑定和逐行求值路径支持标量 `/`、`DIV`、`%`、中缀 `MOD` 与双参数 `MOD()`。范围包括有符号整数、32 位及以下的同符号无符号整数以及有限 FLOAT/DOUBLE 子集。整数 `DIV` 向零截断；`MIN % -1` 为零、`MIN DIV -1` 溢出报错。标量和原有向量 `/` 在现有类型边界分别处理；没有引入依赖、ABI 或存储格式。

普通 SELECT 中已求值除零返回 NULL；INSERT、UPDATE、DELETE 和 INSERT SELECT 执行中已求值除零只在严格模式与 `ERROR_FOR_DIVISION_BY_ZERO` 同时开启时返回 1365，NULL 操作数返回 NULL。该标志从外层 DML 传播到其来源查询；空来源不求值。多行写入先校验再提交，测试覆盖自动提交和显式事务。2026-11-18 起三个有界模式成员的会话赋值、实时 readback 和 NO_AUTO 规则见 [ADR 0142](0142-session-sql-mode.md)，INSERT IGNORE 的共同规则由 [ADR 0143](0143-insert-ignore.md) 接续。UPDATE/DELETE 子查询仍明确拒绝；其他 MO 默认模式未实现。空结果、条件和函数等表达式的完整求值顺序尚未验收。

DECIMAL 列及未显式转换的小数字面量不能作为新除法/取模的来源，含其嵌套表达式也暂拒绝；直接数字字面量经支持的 CAST 明确转换后可使用既有 CAST 行为。此前候选将 `(0.1+0.2)/(0.1+0.1)` 算成浮点 `1.5000000000000002`，隔离参考返回十进制 `1.5000000`，故不能仅检查最外层是否为十进制字面量。DECIMAL 的完整类型传播与精确运算待实现，当前保守拒绝有时也会拒绝本可转成浮点的表达式。

BIGINT UNSIGNED、混合有符号/无符号整数、混合 FLOAT/DOUBLE、BOOL、完整隐式转换及非有限值仍未实现或明确拒绝。NULL-only 元数据、整数 wire flags、部分表达式标签和溢出错误文案与隔离参考不同。对于旧程序不能执行的新定义，禁止持久视图使用 `DIV`、`MOD` 或标量 `/`；既有向量除法视图保留。旧存储定义继续使用旧解析器读取，既有数据无需格式升级；旧程序无法执行新 SQL，完整回退和迁移尚未验证。

## 参考与取舍

- 固定 MO 源码 [`mysql_sql.y`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y) 将 `* / DIV % MOD` 定义为同级左结合；[`arithmetic.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/arithmetic.go) 和 [`baseTemplate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/baseTemplate.go) 定义类型重载、整数除法和严格模式除零；[`variables.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/variables.go) 的默认模式含严格写入和除零错误。采用这些对外规则中的已核实子集，适配现有行执行器与事务，而非复制 MO 向量执行器。
- 锁定的 [sqlparser 0.53.0 MySQL dialect](https://github.com/apache/datafusion-sqlparser-rs/blob/v0.53.0/src/dialect/mysql.rs) 的 `DIV` 用 `parse_expr().unwrap()`，会改变结合顺序并可能在无效输入上 panic。本项目包装该 dialect 的原有 hooks，仅替换 DIV 和中缀 MOD 的优先级及可失败解析，不修改依赖或旧定义解析。
- [Apache Arrow Rust 54.3.1 arithmetic](https://github.com/apache/arrow-rs/blob/54.3.1/arrow-arith/src/numeric.rs) 的整数除零报错、浮点遵循 IEEE，不能直接表达 MO 的 SELECT NULL 与严格 DML 错误；其中 `MIN % -1 = 0` 的边界值得复用。当前内核是逐行 Cell 执行，故使用 Rust 检查运算而不增加 Arrow 数组依赖。

## 验证与差异

官方原 case、已通过项守护和工程门禁的实际结果见[阶段回归](../mo-regression.md)。隔离无挂载 MO 4.2.8 / Connector-J 参考只作补充；镜像与固定源码是否同版 **Unverified**。独立实例探针覆盖默认模式、SELECT 和 DML 除零、NULL、空来源、语句原子性、INSERT SELECT、类型及预处理。参考允许 INSERT IGNORE 和 DELETE 子查询；DELETE 子查询当前明确拒绝，INSERT IGNORE 的后续支持见 [ADR 0143](0143-insert-ignore.md)；模式值及部分元数据仍不同。嵌套十进制差异和旧候选数据见[对照证据](../../compatibility/results/2026-11-13-scalar-division-nested-decimal-before-macos-arm64.json)。
