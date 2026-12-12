# 0189 — 单语句执行式 SQL 注释

状态：已实施，验收范围见[冻结制品证据](../../compatibility/results/2026-12-10-mo-runner-blockers-macos-arm64.md#可执行版本注释)。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 MySQL `scanner.go::Scan/readVersion` 在实际词法扫描时进入 `/*!` 正文；首字节是数字时读取五位版本号，无运行版本门槛。隔离客户端验证内联语句、空正文、参数占位、行注释和闭合边界；证据见 `docs/full-capability-gaps.md` 的 `SQL-EXECUTABLE-COMMENTS`。

Rust 在会话分派及 LOAD LOCAL 探测前共用词法规范化。SQL 文本 PREPARE 的内层也走同一路径。普通 SQL 保留既有入口；LOAD LOCAL 仍先解析和鉴权，再根据客户端与服务器能力请求文件；禁止发送多条语句。保持 4 MiB SQL 请求上限、现有事务和权限检查。CREATE VIEW 等持久定义、保存查询结果及访问控制语句继续保留既有准入范围，不改变持久格式或 ABI。

固定 MO 在 `SELECT` 选项中识别 `SQL_NO_CACHE`，执行计划中没有消费该选项的分支。活跃 SQL 的解析器在 SELECT 选项位置消费这个修饰词，文本与预处理走同一规则，引用的同名标识符保留。其他 SELECT 选项、持久 SQL 解析和执行策略沿用现有规则。

验收分别要求真实普通语句、线协议和 SQL 文本预处理、未授权及未开启 LOCAL 能力两类拒绝、真实 LOCAL 文件传输、连接复用，以及固定 MO 原件和整仓验证。完全匹配 MO 的嵌套普通注释、特殊引号行为和完整语句类型仍待核对。

固定 MO 的 frontend/util.go::genSqlSourceType 区分 cloud_user、cloud_nonuser 和 save_result。MOI 在给数据库驱动的 SQL 前加上 cloud_nonuser，包含连接后的 SET ROLE 与 SET enable_remap_hint。会话分派可消费开头的一个这类注释，继续以原始大小限制请求，以带标记的完整文本决定查询结果保存。SQL 版本注释与优化器提示有各自的解析语义。多重标记、每条语句来源分类以及所有准备和文件传输组合仍待逐项检查。
