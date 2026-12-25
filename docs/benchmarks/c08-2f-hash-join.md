# C-08.2f 无排序 Hash Join 基线与证据索引

[ADR 0204](../adr/0204-multicore-morsel-scheduler.md) 记录了不实施生产并行化的决策。以下为基线 `0f0a87800fcee052503e3a15cc4eac4892d0b6e7` 的合成输入观测。原始文件保留在本工作树 `target/c08-2f-hash-join/`，不随提交分发。

## 输入与对照

```sql
SELECT p.k,b.v FROM probe_t p JOIN build_t b ON p.k=b.k;
SELECT k,v FROM output_t;
```

两张输入表均为 INT 两列，v 从 1 递增。build 的 24,000 行取 k=v%12000，每 37 行置 NULL。probe 的 32,000 行取 k=v%16000，每 41 行置 NULL。独立枚举每个非 NULL probe 键在 1..24000 中模 12000 同余的 build 序号，排除越界键和 37 的倍数，按 probe 再按 build 序号生成 output_t。每批写入 1000 行。强制 spill 复用第一条 SQL，将测试阈值设为 128 KiB。各样本复制同一个已关闭的合成库。输入全部在热层。

Linux aarch64、4 vCPU、Rust 1.97.1。默认编译和仅加 `-j 1` 的编译均被 SIGKILL，首次记录到 OOM。正式运行采用相同 Release 优化级别和 Thin LTO，仅将内核代码生成单元改为 16。测试二进制 SHA-256 为 `d0c06d763953521cd2df4ac76700c8119e801a69415b5975efbd7a63947a80fc`。未与其他编译配置比较。

复现时在基线独立检出中应用留存的 `fixture-patch.out`，只改 [C-08 测试](../../crates/kernel/src/c08_multilane_audit_tests.rs)。使用 `RUSTFLAGS="-C link-arg=-fuse-ld=lld" cargo --config 'profile.release.package.mors-kernel.codegen-units=16' test --locked --release -j 1 -p mors-kernel --lib c08_release_sample --no-run`。用 [sample](../../scripts/c08_release.py) 分别执行 raw、raw_control、raw_disk。每档每场景轮换开关 C08_PHASES，各预热 2 次、取 10 次，未剔除慢样本。288 次查询均退出 0，其中请求 8 路的 72 次实际只有 4 路，仅作截断观察。

## 观测

墙钟列为关闭阶段计时的中位数，单位 ms。内存收尾任务只计 worker 独占的桶段，不含 producer。扫描、build 插入和 probe 任务均为 0。单表和强制 spill 每档最大活动许可为 1。

| 请求 / 生效 | 内存收尾任务 | 内存峰值许可范围 | 内存 Join | 同结果单表 | 强制 spill |
|---|---:|---:|---:|---:|---:|
| 1 / 1 | 0 | 1 | 309.805 | 299.270 | 310.554 |
| 2 / 2 | 1 | 2 | 280.648 | 297.302 | 294.317 |
| 4 / 4 | 3 | 4 | 289.358 | 298.736 | 283.595 |
| 8 / 4（截断） | 3 | 3–4 | 275.708 | 300.420 | 284.610 |

开启阶段计时后，内存 Join 各段的 producer 独占 CPU 中位数如下，单位 ms。占比先逐样本计算再取中位数。

| 请求 | producer | 热层交付 | build | probe | 过滤器 | 收尾 | Reply | build + probe 占比 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 341.079 | 297.158 | 9.387 | 9.731 | 7.570 | 0.110 | 1.448 | 5.68% |
| 2 | 311.984 | 268.411 | 9.421 | 9.545 | 7.771 | 0.146 | 1.386 | 6.16% |
| 4 | 309.194 | 267.710 | 9.376 | 10.202 | 7.834 | 0.172 | 1.476 | 6.39% |
| 8（截断） | 307.660 | 265.457 | 9.108 | 9.456 | 7.365 | 0.147 | 1.393 | 6.08% |

热层交付为 scan_hot_rows 区间扣除独立计时的回调，包含未单列的解码、过滤检查和交付开销，无法直接归为磁盘 I/O。实际 build 回调 24,000 次，过滤器剪去 8,584 行，probe 回调 23,416 次。4 路 join_merge 仅计 filter_join_chunk，约 0.047 ms。单表输出 45,566 批，hot_reply 只稀疏抽样，Join 输出 45 批且完整计时，不能靠两条 SQL 相减估算哈希成本。4 路空计时区间约 209 ns，开关分段计时的配对墙钟差中位数为 36.41 ms。各段用来辨认成本分布，不作为无计时条件下的净收益。

## 结果及资源

所有路径均返回 45,566 行。下列 SHA-256 在各配置及重复样本间一致。

| 项目 | SHA-256 |
|---|---|
| 内存 Join 和单表有序 Reply | `2e49fd5c225bd0fe6aba83cba1fd3c2f628d0a12f02b4ab1d58a4a1a2d14cf19` |
| 分区顺序的 spill Reply | `1faf93e4c6b1b90811d03c2e8306196f14d0b17ae373083c034ff605ae4dc730` |
| 保留重复项的多重集 | `d3ef14d499e14329763b1962d9b3bc7043af3efa05fc784fc97411b8cc82a19c` |
| 列定义 | `772fec1b0523f09fb19f75c7c94c9606d8fce70c7aa82fea3e8b565aaadfef49` |
| schema | `34962a5bb52612395b99b64603e37ce463074a86a3f7c2a7034a38f0c2fccb66` |

内存、单表、强制 spill 的 Budget 峰值分别为 2,350,992、90,784、1,226,888 字节。spill 共 64 分区、1,168,432 字节。结束时 Budget、spill 和活动许可均为 0，专用目录为空。

另一组合成输入为 build 20,000 行、probe 22,000 行。内存和强制 spill 的独立矩阵均通过。完整多对多 37,973 行，LIMIT 取各自前 7 行，小结果 1 行。带残余的 Inner、Left、Right、Full 分别为 18,987、31,230、20,001、32,244 行，Semi、Anti 分别为 19,513、2,487 行。预算不足和注入 worker 资源错误为 1037/HY001，取消为 1317/70100，同 Session 重跑成功。注入 panic 返回致命 1105/HY000，原 Session 拒绝继续，重开引擎后成功。小表、嵌套、通道断连和错误优先级由专项测试覆盖。没有新增并发路径或做新旧并发吞吐对照。

## 本地证据

| 文件 | 核对内容 |
|---|---|
| `design.md`、`report.md`、`fixture-patch.out` | 所有权、反例、采样步骤、临时测试差异 |
| `hot/{on,off}/`、`hot/binary.sha256` | 每次运行的 stdout、stderr、退出码、JSON 和二进制指纹 |
| `hot-audit.out`、`bounds.out` | 分档 CPU、各段耗时、队列、许可、预算、RSS、哈希、波动和校准 |
| `matrix-{1,2,4,8}.out`、`matrix-audit.out` | 每个场景三项哈希、错误码、重跑、资源释放及所属进程退出码 |
| `narrow-*`、`python.*`、`inventory*`、`whitespace.*`、`check-docker.*` | 窄测、脚本门禁和完整容器门禁 |

窄测和 96 项 Python 测试通过，代码清单无差异。撤回测试补丁后的 `make check-docker` 退出 0，桥接 17 通过、1 忽略，内核 906 通过、39 忽略，集成 1172 通过、1 忽略。正式矩阵与基准通过专用入口单独运行。Go 竞态测试和 vet 通过。未做独立 MO 回放。
