# ADR 0219 执行批中的数组和日历列

## 约束

列批同时承接列存扫描、表达式结果、连接与临时溢写。表的向量维度已知，表达式和空值未必能填满同样长度。SQL 的零日期、闰秒、时间精度、会话时区、JSON 的原始文本和二进制空值都必须保留。存储格式、调用方持有的 Cell 和桥接帧字节不变。

## 决定

- 数组列用同类型的连续元素。定宽时按行号乘声明维度取切片，首个宽度变化或空值出现时补齐结束偏移。二进制列用相同机制。空值不分配元素，有效性位图区分空数组和 NULL。JSON 复用字符串列。只有一列实际混用多种 Cell 的投影保留逐项枚举。
- 严格的 26 字节规范日历转为带符号微秒。DATETIME 保留墙上时间，TIMESTAMP 保留 UTC 时刻，输出时才按本次会话时区转换。不可无损表示时将该列转成文本，保留已写值、空值以及后续微秒输入。键必须在列、常量和溢写重读间保持等价。
- 计算和桥接借用当前批的切片。预算按实际保留的元素、偏移、位图、字符串和列目录容量收取，拼批前预留增长空间。不能根据声明维度为尚未输入的数千个空向量预分配。

[DuckDB 数组列](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/table/array_column_data.cpp#L86-L100)采用定宽子列。这里仅在稠密情形用定宽定位，以免稀疏批按最大维度占用内存。[固定 MO 的距离函数](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vectorindex/metric/distance_func.go#L216)直接接收元素切片。保留 [ADR 0211](0211-scaled-cosine.md) 的极值处理和单精度舍入。列批表示变化不据此推断查询提速。

## 向量函数的参数边界

固定 MO 的 [vector_dims 重载](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go#L5853-L5883)和 [subvector 重载](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/list_builtIn.go#L6132-L6179)分别要求向量和有符号 64 位下标。原例 `vector/vector_func.sql` 第 135、246 行分别在函数绑定、整数转换时拒绝非法参数。两者都是 [20203/HY000](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/common/moerr/error.go#L372)。

绑定器对数值类型的维度参数复用向量函数诊断。文本向量仍在有值时解析，保留 NULL 和非法向量的不同结果。切片起点、长度复用整数转换，对应 [strToSigned](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L5001-L5063)。数值小数按既有规则舍入，文本去两端空格后只接受整数形式和十六进制。旧程序将文本先转为浮点，导致上界误判并静默接受小数字符串。

## 向量键与算术

固定 MO 的 `vector/vector_type.sql` 覆盖向量分组、差集和 DECIMAL(4,2) 四则运算，`array/array.sql` 还覆盖多列 DISTINCT 与不同精度的差集。[集合类型对齐](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/query_builder.go#L2315)使用 COALESCE 的[最低转换代价](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/type_check.go#L2415)。等维混合精度分支先对齐到 VECF32，转换后参与判等并按该精度返回。不同声明维度的转换未实现。保留同类型切片的实际长度。

分组、COUNT DISTINCT 和集合判等使用有限元素序列。长度参与哈希，单精度可精确扩展为双精度，两种零的键一致，输出保留首次出现的原值。NULL 自成一组，COUNT DISTINCT 不计 NULL。只在保留键时复制分组元素。预算包含键、输出原值和归并期间的临时副本。第一次溢写后新组都进分区，避免后续预算恢复把先前溢写的组拆开。这个规则对所有分组有效。保持窗口键、极值和哈希连接各自的类型限制。

直接列和常量在表达式执行时借用批中的数组。算术使用相同的[类型提升规则](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/type_check.go#L1176-L1212)和[向量与标量运算](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/arithmetic.go#L154)。仅接入精度不大于 18 位的 DECIMAL。保留标量在左侧时减、除的拒绝规则。向量声明按[固定版维度范围](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_util.go#L171)区分非法维度和本地尚未实现的 4097 到 65535 维。按[内联主键约束](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_ddl.go#L1133)先报告向量列不能作为主键。

## 已定型向量的冷块保存

热行已保留有类型的切片结果，包含零元素向量与实际维度不同于声明的值，见 [ADR 0156](0156-alter-modify-column.md)。固定 MO 的[数组字节转换](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/array.go#L36-L42)及[变长写入](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/vector/vector.go#L3322)允许按值确定实际长度。原有封块器把每个非空向量都当作声明宽度，导致合法写入在后续维护时失败。

只在向量列含实际宽度与声明不同的值时选择 [MCOL 偏移编码](0178-rocksdb-column-engine.md) 1。等宽批保持编码 0。两者使用同一头、有效位图、类型码、校验和和小端元素，不增加格式版本或迁移步骤。空向量的有效位为 1，NULL 为 0。点读与扫描共享帧检查，每段必须按元素完整对齐且不超 4096 维，所读元素须有限。单列统计按真实元素比较，复合键仍要求固定宽度。文本字面量、索引和列定义维度检查不变。验证仅在全新临时库进行。

## 无符号整数除数

固定版 [vector_type.sql 第 110 行](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/vector/vector_type.sql#L110) 在 MO 上将 VECF32 除以 TINYINT UNSIGNED 报 20203。mors 原本接受该组合。TINYINT UNSIGNED 的全部取值都能无损转换为 BIGINT，固定 MO 显式转为 BIGINT 后的五行共 25 个分量与 mors 逐位相同。按 [MO 的向量除法实现](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vectorize/moarray/external.go#L331-L344)，在 DuckDB 1.4.4 中先按单精度取倒数、再按单精度乘法得到相同的 25 个分量。直接除法有舍入差异，不作为位级依据。

保留这一已有增强。三种 MySQL 入口核对原式和显式转换式，含零除报 1365、NULL 传播和 255 边界。该条仍计入回放差异，不扩大到其他无符号类型。
