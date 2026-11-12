# ADR 0118：有限日期时间字段提取

日期：2026-11-13。状态：已实施有限子集。

## 决定

在现有表达式绑定和行求值路径成组实现 `YEAR`、`MONTH`、`DAY`、`DAYOFMONTH`、`DAYOFWEEK`、`DAYOFYEAR`、`WEEKDAY`、`QUARTER`、`HOUR`、`MINUTE`、`SECOND`、`MICROSECOND` 的有限类型子集。日期和无时区时间复用现有日期时间转换，TIMESTAMP 先按会话时区转为本地日期时间；TIME 的时分秒按有符号持续时间处理。只读计算不改变存储、ABI 或依赖。为避免旧读取器不能执行新视图，持久视图暂拒绝这些函数。

数值到日期的完整隐式转换、TIME 到日历日期、带额外小数位的字符串和完整错误/预处理契约仍待验证或实现；对尚未核实的来源明确拒绝。`YEAR` 的无效日期报错，其他已实现的日历提取对无效文本返回 NULL；时分秒的无效文本返回解析错误，`MICROSECOND` 的无效文本返回 NULL。日期时间解析的可接受范围受既有转换器限制。

## 参考与取舍

- 固定 MO 源码 [`list_builtIn.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go) 定义各函数的入参重载和返回类型，[`func_unary.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_unary.go) 定义时区、日历和 TIME 字段提取；固定原 case/result 覆盖边界与错误。按可核实的对外行为适配现有内核，不复制其向量执行器。
- 既有 `chrono 0.4.45` 提供有效公历、星期及日序计算，既有 `chrono-tz 0.10.4` 和 TIMESTAMP owner 提供会话时区转换；TIME 仍由本项目现有持续时间表示处理。无需新增外部组件。
- 隔离 MO 4.2.8 的探针只作补充，镜像与固定源码是否同版 **Unverified**；固定源码的 TIME `HOUR` 取模 24，而探针中 `-26:05:06.123456` 得到 26 且元数据为无符号 INT。两者行为存在差异，采用固定源码的规则，结果和局限在回归记录中登记。

## 验证

最终二进制 SHA-256 为 `ba70c2b64c0a5c920eed0dc477c560d24cc52fc157b4795b77e1314497bef04d`。33 份目标原文件为 3 通过、30 失败，语句匹配/不一致/上游忽略/异常为 1932/1321/6/0；此前 42 份通过项按原上下文保持。目标文件在相同单文件夹具下新增 313 次匹配、丢失 0 次；匹配包含预期错误和清理，不能等同新增能力数。详细范围、未执行项和结果见[阶段回归](../mo-regression.md#2026-11-13-日期时间字段提取阶段回归)。

隔离 MO 4.2.8 和 Connector/J 的 [131 步补充差分](../../compatibility/results/2026-11-13-temporal-components-probe-macos-arm64.json)中，旧版/最终版分别有 125/117 步完整输出不同；最终版有 96 步只差整数协议 flags。该镜像与固定源码是否同版为 Unverified，探针不替代原用例。普通查询、服务端预处理、会话时区、NULL、失败写入原子性和绕开常规绑定的入口有真实客户端测试。求值入口当前会重新绑定以保护这些入口，逐行绑定的性能尚未测量。

最终源码的 `make check` 返回 0，Rust 358 项通过、43 项按条件忽略，Python、格式、Clippy、Go race/vet、真实客户端及恢复检查通过；`make inventory` 通过。旧版读取器条件测试需额外提供旧二进制，本阶段未单独运行。
