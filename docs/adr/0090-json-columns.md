# ADR 0090：JSON 列的有限纵向路径

日期：2026-11-12。状态：有限子集已实现。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的
[`pkg/container/bytejson/bytejson.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/bytejson/bytejson.go)
和 [`pkg/container/bytejson/utils.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/bytejson/utils.go)
定义有效输入、对象键排序、重复键及 JSON 值的文本输出；
[`pkg/frontend/mysql_cmd_executor.go::convertEngineTypeToMysqlType`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go)
将 JSON 列映射到 MySQL JSON 类型。原始 `dtype/json.test` 要求列读写、
NULL、错误、更新和主键及默认值限制，其他文件也依赖 JSON 建表。

复用已锁定的 `serde_json`、现有 redb 事务和 Go MySQL 协议编码，适配 MO 的
输出格式，而不复制 MO 内部二进制格式。新增独立 JSON 值，区分 SQL NULL 和 JSON
`null`；不支持的比较、排序、JSON 函数和非文本转换必须明确拒绝。新 schema 和行
首次持久化时同事务升级存储门禁至 v57；Rust/Go JSON ABI 新增标签，主版本升至 12。
旧程序拒读 v57；升级前需要一致备份，格式不降级。真实 v56 程序对建表、加列及
视图后的 v57 均拒读，失败 DDL 不触发升级；ABI 11/12 两方向实际交叉链接均拒绝。
加列的故障注入和进程强杀恢复由 `write_tests.rs` 验证，普通和预处理客户端路径、
SQL NULL 与 JSON null 区别和重启由 `json_test.go` 验证。真实断电、满盘及完整迁移回退未测。

隔离 MO 4.2.8 与 Connector/J 对照的 30 步中 28 步一致，JSON 比较和排序两步
明确拒绝；另 18 个数字和字符串探针一致。该镜像与固定源码是否同版 Unverified。
[输入、两端输出及存储/ABI 门禁证据](../../compatibility/results/2026-11-12-json-probe-macos-arm64.json)
不证明完整 JSON 转换或函数兼容；原始用例的失败和未执行范围见[回归记录](../mo-regression.md#2026-11-12-json-列子集阶段回归)。

## 第 101 块补充：JSON 列与文本的等值比较

固定 MO `pkg/sql/plan/function/type_check.go` 将 JSON 与字符串的等值操作数归一为 VARCHAR，`func_cast.go` 对 JSON string 去引号，对其他 JSON 类型生成 JSON 文本。独立 MO 4.2.6 实测进一步确认：object/array 使用带空格分隔符，JSON `null` 转文本 `null`，布尔值转 `true/false`，SQL NULL 仍保持三值逻辑；无空格的 object/array 文本不会命中其规范化形式，直接 JSON 列的排序比较返回 20203。

共享 binder 现只放行直接 JSON 与文本的 `=`/`<>`；已有 JSON extraction 与文本/数字比较路径不变。`json::comparison` 在文本 peer 下复用规范化 JSON renderer，保持数字 peer 和 JSON/JSON 的原转换及 UNNEST 复合比较边界。没有引入 JSON 与数字列的直接比较、JSON 排序或完整 CAST 扩张，存储格式、ABI 和既有预算不变。

## MySQL JSON 构造字段字符集

`JSON_ARRAY` 和 `JSON_OBJECT` 直接作为投影表达式时，文本查询和服务端预处理的结果字段使用固定 MO 的 JSON 类型、字符集编号 63 和最大无符号 32 位字段宽度。直接 JSON 列、JSON 提取、值求值与持久格式沿用原规则。见[独立回放记录](../../compatibility/results/2026-12-11-json-role-compat-macos-arm64.md)。
