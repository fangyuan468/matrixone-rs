# 0224 Session 的语句阶段和预处理入口

Session 保有单个事务状态及其权限、快照、写许可、行锁和语句检查点。语句外层统一完成结果记录、检查点、失败回滚、截止时间和致命错误清理。命令阶段先复查会话身份，再解析命令和收集 CTE 信息，按实际写目标或读取锁模式准入。读取派发借用会话当前读点。写入派发借用准入许可并交回需要在成功后应用的副作用。隐式锁读取的事务收尾先于命令成功状态更新。

SQL PREPARE 和 EXECUTE 从解析阶段交回命名操作。执行已保存 SQL 时进入共享命令阶段，并在返回后恢复当前库。保留已存在的 SQL PREPARE 选库语义、原生预处理调用约定和外层语句历史记录。SQL 模板的准备和运行各有自己的权限和快照检查。

对照固定 MO 的 [PREPARE/EXECUTE 派发](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/mysql_cmd_executor.go)。本机保留当前预处理信息和执行时重新核查权限的规则，使用内部阶段边界表达所有权。
