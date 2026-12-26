# ADR 0213 显式文本列字符集与二进制排序配对

E-14.5 已在 `45dd00f0` 通过独立验收。

固定 MO 4.2.9 接受用户中心的 VARCHAR(600) 声明。对照中的 ascii 列可写中文和 emoji，大小写不同的键可同时存在，目录使用 utf8/utf8_bin。[场景与原始证据](../compatibility.md#e14-charset)

固定源码 f964de9b 的 [MySQL 列定义](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y#L10407-L10411)保留属性列表。[COLLATE 属性](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y#L10480-L10519)追加到列表，[字符集属性](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y#L10591-L10594)返回空属性。[建表规划](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L1081-L1168)按列类型构建列定义并处理键等属性。[目录视图](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/sysview/predefined.go#L185-L193)按类型输出 utf8/utf8_bin。DuckDB c3bea7d6 的[排序绑定](https://github.com/duckdb/duckdb/blob/c3bea7d6/src/planner/collation_binding.cpp#L74-L87)对 binary 等名称直接沿用基础比较。

在 MoDialect 的列选项钩子保留完整的五个 token，使配对参与 AST 形状校验。sqlparser 0.53.0 的 parse_column_def 将多个独立 COLLATE 写入同一槽，单靠折叠后的 AST 无法区分重复声明。将配对绑定为现有 UTF-8 文本类型，省去额外的编码器、排序键及持久字段，使范围、索引、外键和目录继续共享同一比较语义。

适用范围为 CREATE TABLE 和 CREATE TEMPORARY TABLE 的显式列定义。CHAR、VARCHAR、TEXT、TINYTEXT、MEDIUMTEXT、LONGTEXT 可在类型之后、其他列属性之前放一个相邻的、裸名称配对。三个合法配对为 ascii/ascii_bin、utf8/utf8_bin、utf8mb4/utf8mb4_bin，忽略 ASCII 大小写。单项、重复、非同族、未知、非文本、带限定或引号的名称和其他位置继续拒绝。ALTER 列变更和带显式列定义的 CTAS 保持原边界。表级及表达式排序沿用各自规则。

配对声明使用现有 UTF-8 和字节比较语义，目录规范化为 utf8/utf8_bin，SHOW CREATE 根据现有 schema 渲染。通用编码转换和其他列排序方式超出本次范围。
