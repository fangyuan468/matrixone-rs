# ADR 0211　极端有限向量的余弦距离

2026-12-26 · D-13a · 归档基线 `361e3ec4`，接回基线 `e140d13d`。沿用 [IVFFlat 训练与发布](0207-ivfflat-training-publication.md)。

## 缺陷依据

固定 [MO f964de9b](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vectorindex/metric/distance_func.go#L216) 按输入宽度每四项累加点积及两个平方和。平方和可能变成无穷或舍入为零。用同一会话分别执行普通查询、SQL PREPARE 和二进制预处理，以下原例将 X 依次换成 F32 的 1e20、1e-30 和 F64 的 1e200、1e-200，类型同步替换。

```sql
create table t(id int primary key, v vecf32(2) not null, key vi using ivfflat(v) lists=1 op_type 'vector_cosine_ops');
insert into t values(1,'[1,1]'),(2,'[1e20,0]');
select id,cosine_distance(v,'[1,0]') as d from t order by d limit 1;
select id,cosine_distance(v,'[1,0]') as d from t order by d limit 1 by rank with option 'mode=force';
```

固定版 MO 四组均选 1。mors 原索引也选 1，强制精算对极大值报 1264/22003，对极小值选 1。正比例缩放不改变夹角，[X,0] 与查询同向，距离为 0，小于第一行的 1−1/√2。[DuckDB c3bea7d6 的数组内核](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/extension/core_functions/include/core_functions/array_kernels.hpp#L40) 同宽实测四组及 X=1 的两组对照都选 2。四组错序单列为 MO 缺陷修正，普通对照单独核对。mors 的溢出报错和索引未夹紧相似度属于自身问题。

## 决定

精算、候选、质心选择和写入分桶共用余弦算术。保留原宽分组、分别开方后相乘、夹紧及最终舍入。点积或分母非有限，或任一平方和低于该宽度最小正规数时，才按两侧各自最大绝对分量缩放，以 f64 重算。直接除法避免最小非零数的倒数溢出。真零仍返回距离 1，相似度仍报错。空向量、NULL、维度检查、过滤和权限路径沿用原约定。

迭代训练用平方 L2 初始化和分配，抽样权重用 f32，均值按原宽累加。当样本尺度会危及平方、权重或累加时，在已有训练副本上将非零样本转为单位方向，避免质心退化或产生非有限数。原行、条目和直接复制质心分支不改。可能改变这类新训练索引的分桶。旧索引不重写，有限探测仍属近似检索，历史分桶可能影响召回。未改变格式、训练时机、写入限制或其他距离。

基线 `e140d13d` 复现原日志。候选覆盖两种宽度、上溢与下溢、零与 NULL、精算与 IVFFlat、两桶训练和事务分桶、权限及 MySQL 三入口。逐条对照范围见[能力矩阵](../compatibility.md#d13a-cosine)。
