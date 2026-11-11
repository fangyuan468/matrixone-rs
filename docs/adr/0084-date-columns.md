# ADR 0084：DATE 列、主键和客户端编码

日期：2026-11-12。状态：有限子集已实现；完整日期语义待验证和补齐。

## 依据和范围

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`pkg/container/types/date.go::ParseDateCast`、`ValidDate`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/date.go)、[`pkg/frontend/mysql_protocol.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_protocol.go) 的二进制参数处理，以及 `test/distributed/cases/dtype/date.test` 是输入、协议和原始行为的参考。DECIMAL 全量混合报告中 DATE 建表错误涉及 179 个文件，其他类型和约束错误与之重叠，不能推断修复后通过文件数。隔离 MO 4.2.8/JDBC 实测支持字符串日期、DATE 主键、普通和服务端预处理投影及分组；直接向 DATE 列赋整数被拒绝，但 DATE 列可与紧凑整数比较。参考镜像与固定源码是否同版 Unverified。

使用 `chrono::NaiveDate` 的公历校验，不引入时区或系统时钟；MO 的输入格式和无效值行为由适配层限定，不能将 chrono 接受的全部字符串直接当成 MO 契约。选用 `chrono` 0.4.45、关闭默认 feature 只启用 `std`，MIT OR Apache-2.0；仅在已有请求/扫描预算内处理日期，所有权、取消及错误仍沿用原路径。内部以规范化 `YYYY-MM-DD` 保存日期，通过可逆的年月日整数复用已有单列主键键空间，避免更改其他表的键编码；日期值与普通字符串分型，防止隐式字典序比较混入其他数据。

支持有效 DATE 列、NULL、单列主键、基本赋值、字符串/整数比较、分组与 MIN/MAX，普通和预处理结果返回 DATE 字段及相应 MySQL 行编码；DATE 参数支持协议长度 0、4、7、11，结果字段类型进入或离开 DATE 时要求重新准备。未实现的日期函数、区间运算、DATETIME/TIMESTAMP、主键更新及完整 CAST/隐式转换继续明确登记；二进制 DATE 参数在绑定时转换为文本，该路径不声明独立参数投影的类型兼容。

## 兼容与验证

DATE 表、加列或具有 DATE 字段的视图首次有效持久化时，将读取门禁与目录及行同事务升至 v51；空操作或失败 DDL 不升级。真实 v50 程序分别拒读这三种升级，格式不降级。跨语言回复增加 DATE 种类，ABI major 升至 8；实际 ABI 7/8 双向交叉链接均在版本检查时拒绝。建表、加列、视图的故障注入和进程强杀，以及真实 SQL 进程强杀恢复通过；真实断电、满盘及完整迁移回退不由这些测试推断。

原始 `dtype/date.test` 独立同夹具从 16/113/0/0 到 57/72/0/0（匹配/不一致/上游忽略/异常），仍失败；CAST 列标签、日期运算、默认值、主键更新和连接等仍有差异。隔离 MO 4.2.8/Connector-J UTC 实测 `setDate/getDate`、NULL、DATE 聚合及所测整数 CAST、带尾随冒号时间的值一致；NULL 约束错误和 CAST 结果列标签仍不同。

**对外差异：** 固定官方 `dtype/date.result` 预期 `DELETE FROM t1 WHERE a=20220102` 不删除日期 `2022-01-02`，也预期 `WHERE id=20200101` 不匹配。当前实现和隔离 MO 4.2.8 均会匹配并删除对应日期；该差异会影响数据，不能按旧 result 宣称完全兼容。固定源码对应运行版本的实际行为尚未核实，不能根据镜像结果推断。逐文件及 JDBC 输入输出见[阶段证据](../compatibility/results/2026-11-12-date-columns-macos-arm64.json)。
