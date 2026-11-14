# ADR 0120：LIMIT/OFFSET 与有界行流执行

日期：2026-11-14。状态：已实施；接续 ADR 0103、0113、0115。

## 决定

LIMIT 的逗号形式在 AST 中归一为 `LIMIT count OFFSET offset`，与独立 OFFSET 共用绑定和执行。两个参数均接受完整的非负 UINT64；负参数分别报告 `OFFSET must be a non-negative integer` 或 `LIMIT must be a non-negative integer`。`offset + limit` 使用饱和加法，极大偏移不会回绕为零行或少量行。

普通存储表 SELECT 使用事务视图内的逐行扫描，保留取消检查；DML 和 DDL 的既有整批扫描入口不被静默放大。主键存储键按有符号数值排序，因此单个直接主键 ORDER BY 可以正序或反序扫描，过滤后只保留 LIMIT 实际返回的行。其他排序使用带稳定序号的有界 Top-K 堆，最终偏移后再应用客户端结果预算。分组状态、DISTINCT、JOIN 和单值大小的既有逻辑预算保持。

单派生来源和整数 `generate_series` 通过同一行访问接口向投影或聚合提供数据，不再先构造完整内层 Reply。派生来源仍在调用者事务视图中执行并逐层鉴权，最多八层。`INSERT ... SELECT` 的来源行属于目标写集，不计客户端 4 MiB 结果预算；现有实现仍在写入前保存转换行和序列化变更，以保持语义错误发生在变更前及显式事务的语句原子性，尚未实现流式写集或 spill。普通 VALUES、UPDATE、DELETE 和二级索引的既有写集预算不变。

本项不改变持久格式、ABI、协议结果比较或依赖。它没有实现通用流水响应、分布式执行、非主键有序索引扫描、任意聚合的常量内存或任意大事务的低内存写入。

## 验证

定向测试覆盖 UINT64 最大值、负 OFFSET/LIMIT、标准和逗号 OFFSET、主键正反向大偏移、非主键 Top-K、超过旧十万行上限的系列写入及派生 COUNT、超过旧写集预算的 INSERT SELECT、重复键原子性和普通客户端结果预算。最终官方原 `dml/select/limit.sql` 及最小守护结果记录在回归文档；不同候选和历史文件结果不加总。
