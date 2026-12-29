# 0221 扫描输出、列引用和外排预算

扫描保留物理表结构，按输出槽到表列的映射接收纯列投影。只把能用已有扫描谓词精确表示的条件移到扫描内，保留锁标识、索引专用路径和可能出错的残余条件。列批在连续选择区间可引用输入列切片，计算列独立持有内存。稀疏选择保留按选择向量取值，防止行号错位。参见 [DuckDB 的引用与切片](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/expression_executor/execute_reference.cpp)。

执行器临时文件默认沿用系统临时目录和进程共享的 256 MiB 上限。可在启动前设置 MORS_SPILL_DIR 为已存在的绝对目录，MORS_SPILL_MAX_BYTES 为十进制字节数，0 禁止写入。配置错误在使用时显式报错。保留每次独占创建的私有目录及清理规则。只影响 execute/spill.rs，不改变数据库目录、恢复格式和其他临时文件。

外排运行段在写入时记录解码上界。归并同时为文件读取、序列化记录、堆首和必要的输出编码预留空间，小记录从原缓冲划分，宽记录可能降低归并路数或返回 1037。输入归属原算子，交给下游后由下游负责保留的数据。参见 [DuckDB 临时目录与配额](https://duckdb.org/docs/stable/configuration/overview.html)。

## 保留的边界

- 文本 MD5、SHA 和 SHA1 在绑定后复用标量摘要函数。直接列引用输入字节，保留 NULL、4 MiB 上限和逐次取消检查。其他类型仍经过原有转换。参照[固定 MO 的 Md5 和 SHA1Func](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_unary.go#L5607)。
- 扫描按冷块数限制工作线程。共享快照和 CPU 许可沿用 [0204](0204-multicore-morsel-scheduler.md)。LIMIT 用查询本身的结束标记，工作线程错误或显式取消仍中止等待。保留借用作用域内的线程生命周期。
- 写者准入条件不变，共享写者最后退出时才需要唤醒排他的等待者。历史规则只在同一语句中复用上一次相同字节的 id，仍从当前事务取规则，保留不超过 64 KiB 的一份输入，在语句结束或回滚时释放。沿用原持久化格式和解码校验。
- Fetch 在同一游标中复用编码后的请求。ABI 15.3 和服务端暂存上限不变，大结果仍需等待查询完成。
