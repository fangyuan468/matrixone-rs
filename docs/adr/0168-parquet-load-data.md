# ADR 0168：有界 Parquet LOAD DATA 与 S3 对象读取

- 日期：2026-11-20
- 状态：Confirmed（设计固定；最终实现与验证范围见 `docs/mo-regression.md` 和机器审计）

## 参考语义与目标

固定 MO revision `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `build_load.go` 将 LOAD DATA 的目标解析、外部对象读取和批量写入分开。Matrixflow 使用 `LOAD DATA URL S3OPTION {...} INTO TABLE ... PARALLEL 'TRUE'` 导入单文件 Parquet，选项包括 endpoint、region、provider=minio、bucket、filepath、format=parquet、access_key_id 和 secret_access_key。

本块在该目标范围内新增 `LOAD DATA URL S3OPTION` 和 `LOAD DATA INFILE {option map}`，后者用于不依赖外部服务的同一 Parquet 执行链路验证。`PARALLEL 'TRUE'` 沿用 MO 语句形状；当前单机实现顺序读取和写入，`PARALLEL 'FALSE'` 也保持该行为。独立 STAGE、多文件 glob、CSV 修饰符、LOCAL 和额外 LOAD 子句继续明确拒绝，不把本块声明为完整 LOAD DATA 替代。

## 解析、授权与写入边界

LOAD 的 option map 不是 sqlparser 0.53 的通用 MySQL AST 形状，因此 `load.rs` 在通用 `parse_details()` 之前使用同一 tokenizer 做有界专用解析。仅允许已登记选项，拒绝重复、未知、空路径和非 HTTP(S) endpoint。语句最长仍为 64 KiB，目标最多两段表名，目标列继续由现有 INSERT owner 校验。SQL PREPARE 和直接 prepare 只解析语句、鉴权并检查目标及列，不读取本地文件或发起网络请求；LOAD 不接受执行参数。

`Command::Load` 进入既有角色 INSERT 权限、对象 ownership、protected_databases、系统表和临时表分类。目标及授权检查先于文件或网络 I/O。执行时把目标解析和 Parquet 行转换交给 `insert_select::materialize`，再以独立 `WriteInput::Load` 复用同一事务 INSERT 写路径。默认值、自增、非空、类型 assignment、主键、唯一/普通索引、外键、序列和 affected rows 继续由原 owner 处理。全部源行在写入前完成转换；显式事务失败可由 ROLLBACK 撤销，自动提交失败丢弃整个 write transaction。

本块只增加解析及输入标记，不改变普通 INSERT SELECT 的预算分支。格式 v74、ABI 14、feature bits 31、wire 协议和 spill 保持不变。

## Parquet 类型映射

顶层 Parquet 字段按目标列名大小写不敏感匹配；歧义和缺列报错，目标列子集及额外源字段按显式目标列表处理。空文件验证字段数并返回零行。NULL、布尔、有符号/无符号整数、FLOAT/DOUBLE、DECIMAL、UTF8、BYTE_ARRAY、DATE、TIME MILLIS/MICROS、TIMESTAMP MILLIS/MICROS 转为现有 `Cell`，再复用目标列 assignment，保留数值范围、DECIMAL 精度、时间精度、NOT NULL 和时区规则。

adjusted-to-UTC timestamp 先形成 UTC `Cell::Timestamp`；非 adjusted timestamp 形成日历 `Cell::DateTime`。TIMESTAMP NANOS 不静默截断，明确拒绝。非有限浮点及超出日历年 1–9999 的值拒绝。group/list/map 仅允许写入 JSON 或 TEXT，使用 Parquet record 的 JSON 表示并复用 `json::render_value()` 的 MO 风格分隔符；其他 nested 目标拒绝。

## 对象读取、凭证、取消与预算

S3 使用 `object_store` 的静态 AK/SK provider、path-style 请求和禁用重试配置，endpoint 只允许显式 HTTP(S) URL。先 HEAD 获取对象大小和 ETag，再使用 ETag 条件 range GET；响应流累计检查，HEAD 与 GET 大小不一致或对象变化均失败。连接超时 5 秒，单语句对象请求总超时 30 秒。current-thread Tokio runtime 每 10 ms 检查 session cancellation，结束后 `shutdown_background()`，不把运行时或网络任务留给后续语句。

本地文件先检查 metadata，再以 `Take<MAX_SCAN+1>` 有界读取。两种来源共用：压缩文件最多 16 MiB、最多 100,000 行、schema 深度 32、节点 4096、目标列最多既有 64 列；转换行 JSON 累计和最终写集均不超过 16 MiB。逐 record 检查取消。Parquet page 解压仍可能在小文件内产生较大临时分配，本块不宣称对所有压缩炸弹形成完整内存隔离。

解析、builder、网络、HTTP 响应和 Parquet parser 错误使用固定诊断，不回显原 SQL、endpoint、bucket、AK/SK 或底层可能包含凭证的消息。权限、取消和资源错误保留各自稳定类别。新增 `bytes`、`futures`、`object_store`、`parquet` 和 `tokio` 直接依赖，全部锁定版本；不启用 Arrow。

## 验证要求

集中 Rust 测试使用临时目录合成 Parquet 和临时 loopback S3-compatible TCP 服务，凭证均为占位值。覆盖本地与 S3 成功、目标类型及时间、nested JSON、NULL、大小写映射、PREPARE 无 I/O、权限先于网络、失败回滚、重复键原子性、取消、16 MiB 文件上限和诊断脱敏。相邻回归覆盖 INSERT SELECT、事务、权限、临时表、系统保护和时间列。

最终对同一冻结候选运行受影响 Rust 目标、全目标 Clippy、release build、inventory 和静态检查；以第 98 块冻结二进制为基线，串行回放未修改的 `load_data/load_data_parquet.sql` 与 `load_data/load_data.sql`，逐语句保留新增/丢失成功、错误迁移和共同错误块变化。官方文件中的未支持来源、多文件和宽表失败继续登记，不提高 64 列或 16 MiB 预算。

## 验证结果

最终候选 SHA256 为 `6aa36bc508d29c00cd1f075cf49ae016d4aee332d5959ff9ec02220f72d6465e`。16 个 Rust 目标为 81 通过、0 失败、6 个条件忽略、2 个明确排除；Matrixflow 原 S3 语句在最终形状调整后 focused 2/2 并通过对应 Clippy。release build、全目标 Clippy、18 项脚本单测、格式检查、inventory（462 个代码文件、144802 物理行）和依赖许可证复核通过。

官方 Parquet 文件从 87/101/0/0 变为 142/46/0/0，新增 55 条成功；通用 LOAD 文件保持 183/180/2/0。两份均无丢失成功、新增错误行或错误迁移，tester/runner exit 均为 1。32+96 个共同错误块随专用 LOAD 诊断变化，完整证据及两条 time_columns 排除记录见[机器审计](../../compatibility/results/2026-11-20-parquet-load-data-final-audit-macos-arm64.json)。`selected_official_files_accepted=false`，本块未达到开发替换总达标线。
