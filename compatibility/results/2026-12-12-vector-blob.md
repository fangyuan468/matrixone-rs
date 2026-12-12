# 向量 BLOB 的独立对照

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，tester `309a0ca650e0c55e90292767fd61e4976818d66d`。普通 Darwin arm64 修前制品 `f7e783f5f4377eef66cff780dfdc64dc5bfd865b298acb7d7764f203ef09a403`，向量独立候选 `bea7dabaa532ee374c2cb7c6a126c48ed320f76776d2d1e35c83af821a10d929`。

| 场景 | 固定参考与候选 |
| --- | --- |
| BLOB 列的 INSERT SELECT、CAST；VALUES 中的 UNHEX、显式 BLOB；空 BLOB | 接受，读回相同 f32 元素与小端位模式，空值为 SQL NULL。参考转换入口为 `func_cast.go:5675 blobToArray`。 |
| HEX(VECF32)、HEX(VECF64)、HEX('z') | 向量返回小写小端编码，字符串返回 7A。参考入口为 `func_unary.go:4750 HexArray`。 |
| 双连接事务与精确过滤排序 | Go MySQL 驱动经真正的预处理 INSERT 写入。两个连接观察到回滚、提交的对应行数。坏宽度返回 20301/HY000，行数仍为六。f32/f64 排名均为 2、3、8；建 IVFFLAT 后与回滚 DELETE 后相同。索引访问计划待验。 |
| 进程恢复 | SIGKILL 候选后重开同一临时库，逐行核对六个主键和两列的 IEEE 位模式。 |
| 余缺 | BINARY(8) 返回 1366/22018，参考为 20203/HY000。纯常量 CAST 的诊断仍不同。固定 MO 支持 4097 与 65535 维，候选上限 4096。固定环境的 XC 两个距离入口分别得到 5、25，候选不支持。HNSW 开关及参数尚缺。 |

原件按默认 REPEATABLE READ，每域独立实例，严格元数据比较。array 四份从 1159 匹配、113 差异变为 1167 匹配、105 差异；vector 十六份两侧均 834 匹配、138 差异、2 忽略。成功语句按照含重复次数的多重集核对，原成功全部复现；失败文件与行号也逐条核对。修复行均在 `array/array.sql` 的 84、85、86、90、91、93、94、97 行。Linux 下 `cargo test --locked -p mors-kernel --test vector_literal` 的五项测试通过。这些观测对应上述两件普通制品。
