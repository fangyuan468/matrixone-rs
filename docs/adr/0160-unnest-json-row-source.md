# ADR 0160：UNNEST 派生 JSON 行源与横向展开

- 日期：2026-11-20
- 状态：Confirmed（有界共同机制；最终验证范围见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/unnest.go` 绑定七列表函数 Schema，`pkg/sql/colexec/table_function/unnest.go:104-224` 按路径选中 JSON 值并展开其直接子成员。输出依次为 `col,seq,key,path,index,value,this`，类型为 `VARCHAR(65535), INT32, VARCHAR(65535), VARCHAR(65535), INT32, JSON, JSON`，均可为空。数组产生 `index` 和 `$[n]` 路径，对象产生 `key` 和 `$.key` 路径；`seq` 从每个输入行的 0 开始，`this` 保留被选中的父 JSON 值。

Matrixflow `moi/pkg/dao/tenant/export_task.go:477-484` 使用 `export_file AS files, UNNEST(files.full_path, '$.full_path', false) AS source_path`，随后比较 `source_path.this = JSON_EXTRACT(...)` 并以参数化 `LOWER(JSON_UNQUOTE(...)) LIKE ? ESCAPE '!'` 过滤。目标是把该形状作为通用 JSON 行源与现有 APPLY 执行组合，不增加导出业务专用分支。

## 决策

`unnest.rs` 独立负责参数校验、七列 Schema、JSON 解析和行生成。`series.rs` 只负责识别表函数并路由到现有生成行源计划，`join.rs` 复用有界 APPLY 逐左行绑定和执行。独立 UNNEST 必须有别名；第一参数接受 JSON 或文本，第二参数只接受字符串字面量路径，第三参数只接受 BOOL 字面量。字面量路径在普通执行和 PREPARE 都调用第 90 块同一个路径解析器；准备期不解析输入 JSON，因此保留参数和运行时错误边界。

第 90 块 JSON 路径求值器现在同时返回具体路径和候选值。对象缺键不产生候选，数组越界保留独立的缺失候选，文档中的 JSON null 仍是实际值。UNNEST 对每个选中容器只展开直接子成员；标量没有子成员。SQL NULL 输入始终产生零行，`outer=true` 只对已选中的标量或空容器补一行空子成员，缺失对象路径仍为零行。JSON null 作为已选中的标量处理。

输入 JSON、路径候选集合和每输入行展开结果均限 4 MiB；预算计入行、单元及文本/JSON 负载，逐行检查取消。APPLY 继续沿用逐左行计划、pair 数和 128 MiB 总预算。EXPLAIN 从实际右侧来源生成表函数名称，权限准备跳过派生左源并继续鉴权真实存储来源。

JSON/JSON 比较允许数组和对象保留规范化 JSON 文本，由既有 JSON 比较器比较其结构渲染，以支持 MOI 的父文档匹配。该改动不引入复合 JSON 与其他 SQL 类型的比较或排序语义。

本块不新增依赖、存储字段、格式、ABI、wire 或 spill。最大存储格式保持 v70，ABI 14、feature bits 31 不变。

## 保留边界

通用 SELECT CTE lowering 和多来源持久视图查询仍是既有独立边界；`WITH x AS (...) SELECT ... FROM x, UNNEST(...)` 及对应 CREATE VIEW 明确报错。本块不扩张 CTE/view 存储契约。普通 ON JOIN 不会被误判为 APPLY；OUTER APPLY、任意 lateral derived、动态路径参数、递归路径和其他表函数不在本块范围。

## 验证要求

集中测试覆盖七列元数据、对象/数组、默认及派生列标签、标量/空容器 outer、SQL/JSON null、非法 JSON/path、参数文档、PREPARE、存储表/派生左源、CROSS APPLY、EXPLAIN、普通 ON JOIN 拒绝和上述 CTE/view 显式边界。Matrixflow 测试使用原 SQL 验证 `this` 父 JSON 相等和参数化 escaped LIKE。

相邻回归覆盖派生表、生成行源、JOIN、JSON、PREPARE 和视图权限。最终运行全目标 Clippy、release build、inventory 和静态检查；以第 90 块冻结程序采集 `function/table_func_unnest.test` 基线，再用本块同一冻结候选串行回放并逐语句比较成功 SQL 与完整错误块。官方文件未覆盖的 Matrixflow 原形状由 Rust 参数化测试验收。
