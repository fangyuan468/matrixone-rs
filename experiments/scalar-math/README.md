# 标量数学隔离实验

这里是实验程序，不在产品路径内。`oracle.go` 使用 Go 标准库并依固定 MO 源码复现
有限输入的定义域判断；`probe.rs` 分别使用 Rust 标准库和 `libm`；`run.py` 比较
binary64 位模式及 NULL/溢出/NaN/Inf 分类，并只读取未修改的官方 `.result` 样例。
实验不能替代真正的 MO 服务、SQL 执行、驱动元数据和官方原始用例。

在目标工作树运行（`libm` 需要提供本地 0.2.16 源码；不会写入其目录）：

```sh
python3 experiments/scalar-math/run.py \
  --mo-source /Users/fangyuan/code/matrixone \
  --libm-source /Users/fangyuan/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/libm-0.2.16 \
  --output target/scalar-math/report.json
```

工具以单任务、离线方式在 `target/scalar-math/` 构建临时 Cargo workspace 和 Go 程序。
产物、Go/Cargo 缓存与临时目录都限制在本工作树；不会改仓库依赖或 MO 源码。
复现结果可能因系统数学库、CPU、Go/Rust 版本变化。

`run_official.py` 复用仓库的 `scripts/mo_regression.py` 和固定官方 tester，每个文件
单独启动合成测试服务，固定监听限定范围内的端口；不会更改原文件。二进制必须复制到
本 worktree 的 `target/` 且 SHA-256 与已记录的 `7e1fef5` 全量基线一致。
例如在已有固定 tester 和基线二进制时：

```sh
python3 experiments/scalar-math/run_official.py \
  --mo-source /Users/fangyuan/code/matrixone \
  --tester-source /path/to/pinned/mo-tester \
  --binary target/scalar-math/baseline-mors --jobs 1 --port 56137 \
  --label scalar-math-baseline --output target/scalar-math/official-baseline.json
```

脚本在任一文件失败或基础设施出错时退出 1；它只跑基线，不把隔离探针伪装成服务实现。
实际执行的 tester 是 `309a0ca650e0c55e90292767fd61e4976818d66d`，含仓库已有
`upstream/mo-tester-metadata.patch`；结果保存 tester 修改、类文件和原文件哈希。
六文件计数和失败原因见 [ADR 0080](../../docs/adr/0080-scalar-math-isolation.md)与
[机器证据](../results/2026-11-12-scalar-math-official-baseline-macos-arm64.json)。

测试器 `RSCell` 对负数误差的行为可用原始编译类独立复现；此探针不更改测试器：

```sh
MO_TESTER_DIR=/path/to/pinned/mo-tester
mkdir -p target/scalar-math/tester-cell target/scalar-math/tmp
javac -cp "$MO_TESTER_DIR/target/classes:$MO_TESTER_DIR/lib/*" -d target/scalar-math/tester-cell \
  experiments/scalar-math/ComparatorProbe.java
java -Djava.io.tmpdir="$PWD/target/scalar-math/tmp" -Duser.home="$PWD/target/scalar-math/tmp" \
  -cp "target/scalar-math/tester-cell:$MO_TESTER_DIR/target/classes:$MO_TESTER_DIR/lib/*" ComparatorProbe
```

观测包括 FLOAT、REAL、DOUBLE、DECIMAL、BIGINT 和数字形式的 VARCHAR；INTEGER、正数
及 NULL 为对照。该实验只调用 cell 比较器，不模拟真实 SQL/驱动。类哈希和结果见
[测试器证据](../results/2026-11-12-scalar-tester-comparison-macos-arm64.json)。
