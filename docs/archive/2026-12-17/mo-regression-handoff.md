# 固定 MatrixOne SQL 全量回放交接

> **历史归档 · 2026-12-17**　来自 `089da878` 的旧版材料。文中的“当前”、操作命令、候选和阶段编号仅限原记录。现行入口见[系统架构](../../architecture.md)、[开发路线](../../roadmap.md)和[归档说明](../../archive/README.md)。

**2026-12-13 01:57 阶段集成，官方全量未达标。** 源码固定在第六十七版，清单 91fa9c314d90e4c1ae369e450684497f9f0f9180d36a836991ed9c5702aa95db，普通 017c982fefd27cdf58bf3fdfd5cf1bc0ec4d45ed60fc3c693210db634572e869。第六十六版正式回放在 32 个域记录后中止，未生成完整报告。第六十七版全量未启动。两版 check 均在编译中主动中止，退出 2，未计通过。第六十七版恢复强杀及其后的普通重建未运行。最近完整全量为第六十三版。batch68/work 的 mo_log_date 只有 Linux 定向验证，batch69/work 为 ROWS 草稿，均未进入源码。后续先核对 DDL 原件 alter_table_add_drop_primary_key 第 330–336 行。第六十六版 2000 万行写入成功后第 331、334 行超时，335、336 连锁。再查 DML 与 optimizer 的域时限、事务等待及既有快照会话阻塞。

**2026-12-13 01:44 未达标。** 第六十三版正式 sixtythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 237 过、605 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56348 匹配、19606 差异、5797 异常、599 忽略。第五十八版独立门禁 check、restore、normal 退出 0，重建哈希一致。第六十五版千万行探针 2.4904 秒，Clippy 在测试代码失败，未起全量。第六十六版清单 ee5a8c99a0bc0f647839ca6592b4398a940aa9b8cb0a27e631a211aab8d0efaa，修正 Clippy 与控制函数列元数据，查 sixtysixth-gate、batch66/ordinary、wire、full 及各自退出码，普通与正式副本比对前勿切换宿主版本。第六十七版继续检查条件表达式持久视图，查 batch67/work、sixtyseventh-red、first、second。

**2026-12-13 01:39 未达标。** 第六十四版 1df083a06222e45a62a373097047cc6eb564add49074cb05127036e3ebd7b6c5，普通 adbb9449536555dca3d205dce755ee5a0f28b1349c4e1639f5d79bf0b4cbbe9c。15 万行全表删除 1.014 秒，index.test 113/16/0/0。第六十三版全量进行中，DML 第 76 行千万行 IGNORE、replace_workspace 第 19 行超时。第五十八版 Linux 内核 962 过 45 忽略，后续见 fiftyeighth-gate。第六十五版按 ADR 0178 在 batch65/work 合并流式整数写入的物理对象，查 sixtyfifth-red、first、second 与 batch65/ordinary 等证据。最后完整统计仍为下列第五十八版。

**2026-12-13 01:30 未达标。** 第五十八版正式 fiftyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56340 匹配、19614 差异、5797 异常、599 忽略。第六十三版清单 41e3eaf31313b91b107a4b02b54678f23f8795460040bb2da99d705be5db7e18，普通 539a0da28f11a3d1314ae239af29880f0f4fa6c90055c2c5538f2fa31e96c279，已与 sixtythird-full/mors 比对，正式回放进行中，查 batch63/full.exit。第五十八版独立 Linux 门禁查 fiftyeighth-gate，运行时勿覆盖 /work。第六十四版在 batch64/work 对无谓词全表删除验证物理表更换及整数等值键压缩。查 sixtyfourth-red、first 和后续门禁。单跑不得并入正式统计。

**2026-12-13 01:15 未达标。** 第五十三版正式 fiftythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56339 匹配、19614 差异、5798 异常、599 忽略。第四十八版 Linux check、restore、normal 与哈希比对通过。第五十八版普通 5a155439e485e44ae781da71b4e72db0012e0b9c3ee9902a350c997ad55fc03f 已冻结，查 batch58/full.exit 及 fiftyeighth-gate，DML 仍触及时限。第五十九版稠密等值索引单跑 index.test 98/31/0/0。第六十版清单 88807c337d49d6aabcccb3e05138ec9012fd15da06ae426b50da108c30c7bddb，三项集合类型红转绿，67 项相邻通过、2 忽略，查 batch60/ordinary。第六十一版按 ADR 0091 处理复合主键下双索引写集，先查 sixtyfirst-red 及 batch61/work，跟进同口径 composite.py。避免覆盖在跑的 /work。

**2026-12-13 01:02 未达标。** 第五十三版正式 fiftythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56339 匹配、19614 差异、5798 异常、599 忽略。普通 fb3bf19a97f4e95ac782463118af2815822db0a9f1a8caf828f38ab3424755ad。较第四十八版可比 875 份，新增 8 份，匹配 +59/-0。fortyeighth-gate 的 check 退出 0，查 restore、normal、gates。第五十四版独占创建未解决窗口读超时。第五十五至五十六版普通和唯一二级键插入已加速。第五十七版清单 bfaa22c68d7395d3c6648bfc781142ddcfea865891c3a156ba63ea1601fe1bc8，普通构建中，查 batch57/ordinary、fiftyseventh-add。第五十八版在 batch58/work 处理事务内多次 REPLACE 重复解码私有片段，Linux 首个测试及相邻 35 项过，核对 Clippy 和 next.sh、launch.sh 排队情况；查 58 版 replace 探针成功并冻结回放副本后再推进普通候选。另查 optimizer/index.test 第 51 行，DML 大批量事务追加和窗口 1135。

**2026-12-13 00:51 未达标。** 第四十八版正式 fortyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 228 过、614 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56280 匹配、19673 差异、5798 异常、599 忽略。独立 fortyeighth-gate 已进入集成测试。第五十二版普通 f2cbf82f42b8ba0b1967f7a6a18ff152f9f80a77ecfb58d3becb0429586c7c37 单跑四份集群和账号快照删除恢复全过。第五十三版普通 fb3bf19a97f4e95ac782463118af2815822db0a9f1a8caf828f38ab3424755ad 修复外连接重复标题后 minus 167/0，正式 fiftythird-full 在跑，已核对冻结副本。第五十四版清单 130c96fd85f7b9c5d2ce4faa825a6e130bfcbada2d6c6d70d3ca7e6f460cc3c6 普通构建中，核对 batch54/ordinary、fiftyfourth-add 与 ignore-profile。第五十五版批量普通二级索引 Linux 定向通过，batch55/next.sh 已排队，核对 20 万行二级键、更新和重开及 not_null_check。下一项检查 optimizer/index.test 混合唯一索引。

**2026-12-13 00:43 未达标。** 第四十八版正式 fortyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 228 过、614 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56280 匹配、19673 差异、5798 异常、599 忽略。与第四十四版可比 875 份，新增 operator/bag_operator.test、snapshot/cluster/restore_simple_read.sql，语句 +58/-0。独立 Linux fortyeighth-gate 的 check 仍在运行。第五十版普通 0f6c9eb7b9bb9c1db2542f6b4f6c6a8e3b803bb8a9b7f8e93f211c6c680cccff 单跑事务内清表、删表重建及准备语句有四份恢复。第五十一版 f49b4910877a35f500de5119e89dcc5d3d72d72b7183f813632dc53de52c7318 单跑订阅库 SHOW TABLES 恢复第 53、71 行，待正式确认。第五十二版 SHOW ACCOUNTS Linux 定向通过，核对 batch52/ordinary。第五十三版查 fiftythird-red、first、second 和 batch53/check.sh，再衔接 next.sh 和 launch.sh。重点是外连接产生 NULL 的同名列在集合投影后被第一列覆盖。后续优先 DML 和 optimizer 大批量写入超时。

**2026-12-13 00:30 未达标。** 第四十四版正式 fortyfourth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条中 56222 匹配、19731 差异、5798 异常、599 忽略。第三十九版 check、restore、normal 均 0。第四十六版 restore_simple_read 单跑 48 条全过。第四十七版单跑千万行 IGNORE 匹配，窗口第 1135 行仍超时。第四十八版普通 d31bf94743af5944adeeaba34dbe9681e58e6667d7838c3d46a20bf0b992f652 的正式 fortyeighth-full 与独立 Linux fortyeighth-gate/check 在跑，后续自动 restore 与 normal。第四十九版日期时间及混合数值集合运算定向 first、second、types、fmt、Clippy 通过，查 batch49/ordinary。下一步对照 table/truncate_table_3、4 和 drop_table2，处理事务内目录替换、旧身份隔离与回滚。tenant/pub_sub.sql 第 53、71 行 SHOW TABLES 多出 v1，需核对订阅库视图规则。

**2026-12-13 00:21 未达标。** 最近完整统计仍是第三十九版，独立门禁已完成 Rust 测试，正在 check 内部普通构建。第四十四版普通 547d45b88a6eca427f50321e6de74f7fdf0ebc039f22ef62b5a0cc85d7794d19 的 fortyfourth-full 在跑，DML 90 秒未出报告，全文 774/190/0/3。第四十五版普通 b68d75a0c576d5c2479bbbb61a63a85b6c2b335325c59c0bcf7fc8bf02013347 的同步预留次数下降，但窗口单跑第 1135 行仍读超时。第四十六版集合运算检查 batch46/ordinary 和 fortysixth-*。第四十七版并行对象同步从 batch47/verify.sh 接续，需等前版 Clippy 完成，后续仅当测试、Clippy、前版普通成功时替换宿主。第四十八版计划按固定 MO build_show.go:85 处理命名快照的 SHOW CREATE TABLE。

**2026-12-13 00:13 未达标。** 第三十九版正式 thirtyninth-full 退出 1。72 域中 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条中 56196 匹配、19757 差异、5798 异常、599 忽略。与第三十五版可比 875 份，整份无增减，新增 4 条全文匹配，window.sql 第 1134 行失去匹配。独立 thirtyninth-gate 仍在 check。第四十一至四十三版普通构建与驱动各 0，单跑千万行 IGNORE 在第四十一版匹配，后两版读超时。第四十四版有符号整数算术清单 d1ade6a3bc0fbca9c24c9dbd0e1a76e7ba5af706894d65a46d811b4a8d2827e7，核对 batch44/ordinary、fortyfourth-add 及 batch44/next.sh 自动接续的正式回放。第四十五版按 ADR 0178 验证有界身份预留，先检查 batch45/work、fortyfifth-first 和 batch45/test.sh 后续结果。禁止覆盖在跑的 /work 和未冻结的正式副本。

**2026-12-13 00:01 未达标。** 第三十九版普通 efdf3d6d9bdb21dce4e1706a7eee689c6a32b9bb833933714e98db0cbee8dc2c，4194304 行事务追加 2.1436 秒，回滚重开正确。正式 thirtyninth-full 在跑，全文域新增 4 条匹配，DML 和 optimistic 仍阻塞。独立 thirtyninth-gate 在 /work 执行 check，核对 check、restore、normal、gates 各终态。完整统计暂沿用第三十五版。第四十版普通 c34474a4888d67b84067d32442df457b4e82dfb0790c4afb24780a512fea2160 单跑 union.sql 49/1、cte.sql 13/0、fulltext.sql 208/3、fulltext_bm25.sql 192/3，均无异常。第四十一版批加载文件同步与编码重叠，先核对 batch41/ordinary 和 fortyfirst-ignore-profile。第四十二版直接投影整数序列，从 batch42/work 与 fortysecond-second 接续。后两版各有独立脚本，不重启在跑任务。

**23:50 未达标。** 最新完整统计为 23:37 记录的第三十五版。第三十四版 check、restore、normal、gates 全部 0，28 项强杀验证且普通哈希还原。第三十八版修订 12dff95e8e3fc84a03bfd2614f074a0bd1891ddf7ec6e3c850f146e78d8247f2 单跑恢复两条全文建索引和两条计数。第三十九版清单 43fbe39491fab7ab7287bcc50849dca8ea59c0c80fa7c02298d45fb4eba54300 直接暂存已转换的隐藏行号追加，Linux 1+18+6 过，fmt、Clippy、inventory 均 0。核对 target/sql-goal/batch39/ordinary 和 thirtyninth-gate。batch39/next.sh 在普通、驱动、delete、合成探针、相邻测试均成功后接续正式回放。第四十版从 batch40 的括号 SELECT 与 UNION 分支 CTE 继续，未冻结。

**23:37 未达标。** 第三十五版普通 388657390acc73e259072641f05d82d28587c387140f7ccbaa438136f1c60caf 正式 thirtyfifth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条报告内 56193 匹配、19760 差异、5798 异常、599 忽略。比第二十九版修订 875 份可比，整份无增减，新增 78 条匹配、失去 2 条。ddl/alter.sql 303、304、306 恢复，fulltext.sql 380 与 fulltext_bm25.sql 377 回填退化。

第三十六版可空唯一索引和第三十七版连续整数冷块定位已完成定向与普通构建，未全量。普通 SHA、清单、退出码见证据（历史路径 `../compatibility/results/2026-12-12-official-sql/README.md`）。第三十六版 dml 仍超时，第三十七版 group 26 匹配、20 差异、0 异常，not_null_check 第 30 行 300 万行写入单跑超时。第三十四版 /work 的 check 内核 948 项通过、45 忽略，集成仍在跑。第三十八版从 ADR 0152 的全文倒排压缩与 target/sql-goal/thirtyeighth-* 接续。先核对 check、restore、normal、gates 各退出码及 batch38 下最新证据，再启动未完成项。以下为历史进度。

**23:17 未达标。** 正式统计仍以第二十九版修订为准，见下方 23:08 记录。第三十三版普通两份全文单跑剩 6 / 5 条差异。第二十八版 check、gates 均退出 2，内核 940 通过、3 失败、45 忽略，未跑强杀。第三十四版 ordinary 结束，驱动通过，ddl/alter.sql 301、311 及计数单跑已匹配。303、313 同主键唯一索引回填超预算，304、314 连锁。thirtyfourth-gate 在 /work 跑 make check，成功才会续跑强杀和普通重建。第三十五版从 [ADR 0091](../../adr/0091-secondary-indexes.md) 和 index_options 继续，未冻结。核对 target/sql-goal/thirtyfifth-* 与 thirtyfourth-gate 各退出码，不重复启动。以下带时间的运行描述均为历史现场。

**23:08 进行中。** 逐域证据（历史路径 `../compatibility/results/2026-12-12-official-sql/twentyninth-b-full-domains.tsv`）。第二十九版修订正式全量退出 1。72 域通过 / 失败 / 阻塞 5 / 63 / 4。1009 份文件通过 / 失败 / 仅异常 / 未报告 / 上游忽略 / 无语句 226 / 616 / 25 / 134 / 7 / 1。语句匹配 / 差异 / 异常 / 忽略 56117 / 19830 / 5804 / 599，日志含 32 条套接字超时。与第十九版相比，875 份可比，整份通过无增减，新增 37 条匹配，丢失 3 条。恢复 fulltext.sql 第 450 行。ddl/alter.sql 第 301 行字符串主键拼接写入超时，后续会话找不到表，303、304、306 行退化。

第二十八版 twentyeighth-gate 的 check 出现三项 join::runtime_filter_tests 失败，先看终态及 thirtyfourth-first 的同名定向。第三十一版普通多列原生 JSON 各增加 8 条匹配，第三十二版修订普通消除 4 条密集回表超时。第三十三版文本 JSON 30 项通过，普通回放见 batch33/ordinary.log。第三十四版从 batch34/work 处理 CONCAT 常量和整数序列的单射性、BIGINT 无损赋值与连接测试。保留 16 MiB 和 100000 行回填限制，另查同列唯一索引复用主键的安全边界。旧批次的在跑描述按时间向前追溯，以最新日志及退出码为准。

**22:59 续作，未达标。** 第二十九版修订普通 72107197… 的 twentyninth-b-full 已冻结运行，dml 阻塞，等脚本导出后独立统计。twentyeighth-gate 仍在 /work 编译。第三十版 thirtieth 双引号 200 万行 2.3032 秒并重开，官方 fulltext.sql 第 379 行恢复，380 行回填超 16 MiB，412、414 行退化。第三十一版 batch31 多列原生 JSON 已过 26 项，普通构建从 batch31/ordinary.sh 进入。第三十二版 batch32/profile.py 在 thirtieth 复现逐键读冷块超时，工作副本在 batch32/work。先查各自退出码和宿主清单再接续。

**进行中，尚未验收。** 2026-12-12 22:51 上海时间。第十九版正式全量（历史路径 `../compatibility/results/2026-12-12-official-sql/nineteenth-full-summary.json`） 退出 1。72 域通过 / 失败 / 阻塞 5 / 63 / 4，文件通过 / 失败 / 仅异常 / 未报告 / 上游忽略 / 无语句 226 / 616 / 25 / 134 / 7 / 1，语句匹配 / 差异 / 异常 / 忽略 56083 / 19864 / 5804 / 599。仅 644 份与第十二版可比，增加 1 份通过、4 条匹配，失去 fulltext/fulltext.sql 第 450 行匹配。function 取得报告。原汇总脚本未区分 6 份整份跳过与 1 份全语句忽略，改用本地 report19.py 导出，原始报告及比较未修改。

第二十一、二十三版单跑 delete 326 / 0 / 0 / 22、subquery-with-in 714 / 0 / 0 / 21、func_aggr_count 178 / 10 / 0 / 0。第二十三版普通 SHA-256 为 c4a99ea1b6cfe6b06d22cf20f46c9c01595c1132593180484060845bb1dde160，twentythird-dml 到 not_null_check.sql 仍超时。第二十四版独立 fulltext.sql 第 450 行已恢复，第 379 行和相邻两份全文原件仍有超时。第二十五版清单见 batch25，提交耗时 2.6877 秒，重开正确。delete_workspace.sql 两轮事务已匹配，故障注入函数三处仍差。第二十六版列编码、第二十七版可见热键过滤、第二十八版对象目录同步已在 Linux 定向及宿主普通构建验证。第二十八版普通 SHA-256 为 4850482f2e3709bec759ede9e31876e08801ed9a2b82cddd20bbb91401747b07，三份全文与千万行 IGNORE 单跑仍超时。第二十九版修订在 batch29b，全文 23 项通过，普通构建后按 ordinary.sh、full.sh 依次运行两份原件和 twentyninth-b-full。先看退出码与 target/mo-regression 中的冻结程序，避免重启。第三十批核对双引号文本的宽度准入，定向在 batch30/work。快照会话解析和向量 SLEEP 时限冲突均已告知，不得改测试器、原件或放宽门禁。

第十七版 check 退出 2，库测试 934 通过、45 忽略，derived_tables 栈溢出。第二十三版拆出 SELECT 分类后原测试通过。twentythird-gate 的 check 退出 2，内核 938 通过、1 失败、45 忽略，故未执行强杀和普通重建。失败项为过滤提前后将生成键数误作访问行数，twentyeighth-green 已独立验证 33 行、3 键和回滚。twentyeighth-gate 已校验 667 项源码，独立 /work 正跑 check，成功后自动强杀和普通重建。先核对进程及退出码，禁止重复运行。/work 单独设置 release 的 mors-kernel codegen-units=16，宿主普通回放另行构建，不能作为同配置最终验收。构建清单、门禁和原件统计见证据索引（历史路径 `../compatibility/results/2026-12-12-official-sql/README.md`）。

接手已登记 active。第十一批原状和第十二批修复的源码清单分别在 `$E/resume11`、`$E/resume12`。原第九版重试的宿主脚本已退出，未见退出码，容器 oom_kill 由 2 增至 3，无普通二进制。第四版 /work 编译子进程此前被该脚本暂停，已核实归属并恢复，见 fourth-resume.log。原宿主日志收集进程已消失，不能假定会继续执行强杀或恢复普通构建。第十二版修复跨表旧快照升级，红绿证据见 resume12/red.log、green.log。

第十二版普通构建、驱动、六份单跑及两个单域已归档，见证据索引（历史路径 `../compatibility/results/2026-12-12-official-sql/README.md`）。第四版恢复编译后容器 oom_kill 从 3 增至 4，未留成功记录。第十三批文本时间流式写入和版本反例已通过定向测试，thirteenth-gate 首次 check 退出 2，去掉测试多余 drop 后在 thirteenth-b-gate 续验。该目录 ordinary.sh 在 twelfth-full.exit 出现后从冻结源码构建，避免与正在开发的工作树混淆。thirteenth-lib 发现 cold_multikey_runtime_filter_matches_disabled_scan 失败，先核对断言。第十四批双连接 DELETE 探针在 resume12/delete.py，基线 twelfth-delete-probe.log，优先验证隐藏行号解码次数、冲突和重开。

## 先接现场

开发分支 `codex/mo-official-sql`，基点 `658c5d12611ef185c3ea557535b59ca00b4c064a`。接手前核对本地 main 与开发分支的实际提交、工作树和未提交修改。早期批次状态仅作历史记录。以下命令从保存原始证据的仓库根目录执行。

```bash
cd "$(git rev-parse --show-toplevel)"
export PATH="/opt/homebrew/opt/python@3.14/libexec/bin:$PATH"
export MO_SOURCE="$HOME/code/matrixone"
export E="$PWD/target/sql-goal"
export R="$PWD/target/mo-regression"
export C=mors-goal-658c5d12
git status --short --branch
git rev-parse HEAD
git -C "$MO_SOURCE" rev-parse HEAD
git -C target/mo-tester rev-parse HEAD
docker inspect --format '{{.State.Status}} {{.Image}} {{.HostConfig.NetworkMode}}' "$C"
docker exec "$C" sh -c 'df -h /work; cat /sys/fs/cgroup/memory.events; ps -eo pid,etime,comm'
for name in fourth-check fourth-restore fourth-normal fourth-snapshot fifth-cluster fifth/build run5 fifth-snapshot sixth-b-account sixth-b-crash sixth-wire-debug2 seventh-b-view seventh-debug-snapshot seventh-debug-zz_accesscontrol eighth-stream ninth-pubs ninth-debug-kill ninth-debug-snapshot ninth-linux-build ninth-linux-snapshot ninth-linux-zz_accesscontrol; do
  if test -f "$E/$name.exit"; then printf '%s  ' "$name"; cat "$E/$name.exit"
  else printf '%s  未见退出码，检查进程及日志时间\n' "$name"; fi
done
```

`target/` 内的辅助脚本和原始证据只保存在本机，不能假定另一个克隆也有。以退出码、日志末尾、实际测试条数和报告身份为准。外层脚本成功不保证其中每份原件通过。原始日志可能含测试登录信息，只在本地按需脱敏查看，禁止复制或外发。不要重新执行 `edit*.py`、`go*.py` 等一次性改码脚本。

| 现场 | 已知状态 | 接手动作 |
| --- | --- | --- |
| `$E/run5.sh` 和 `$E/run5.log` | 第五版普通构建、驱动、七份单文件和独立 snapshot 域已结束。驱动退出 0，snapshot 域退出 1 | 见 第五批记录（历史路径 `../compatibility/results/2026-12-12-official-sql/README.md#第五批单域`）。源码补丁和可执行文件在 `$E/fifth/sha256` 中核对。原件看 `$R/fifth-*/summary.json` 和 `$E/fifth-*.exit` |
| 独立回放容器 `mors-replay-658c5d12` | 工作目录 /replay，无外网。在容器内核对源码、资源、测试器和补丁，`$E/linux-replay/inputs2.log` 与 `$E/inputs-before.log` 一致 | 固定源码 /replay/mo，测试器 /replay/target/mo-tester，Java 21 位于 /replay/java/bin。第七、九版调试回放已结束。待导入 Linux 普通服务后回放，不能把主机产物拷进来当 Linux 版本运行 |
| 容器 `/ordinary9` | 独立冻结第九版，`$E/ninth-build.sh` 执行普通 make build，随后单跑 snapshot 和 zz_accesscontrol | 查看 `$E/ninth-linux-build.log` 与对应 exit、`$E/ninth-linux/sha256`。禁止运行中覆盖。构建目录必须显式设 `CARGO_TARGET_DIR=/ordinary9/target` |
| 容器 `/work` | 第四版冻结源码，`serial.sh fourth` 在执行。第二版三路链接 OOM 退出 2，已改用单路构建 | 检查 `fourth-check.log`、`fourth-restore.log` 和 `fourth-normal.log`。有活动进程时不要同步或改写此目录。待结束后才能同步后续版本 |
| 同一专用容器 `/candidate3` | 第九批定向与调试插桩已结束，测试文件也已同步，`$E/ninth-debug/candidate-recheck.exit` 为 0。此前第五版格式化前副本的 `fifth-a` 两项账号及集群恢复、`fifth-catalog` 两项清单与损坏测试已过，`fifth-cluster` 集成测试 1 项通过 | 这个目录必须显式设 `CARGO_TARGET_DIR=/candidate3/target`，否则继承 /work/target。先确认文件哈希再复用。避免与完整门禁并发重链接 |
| `$E/after4.sh` | 账号恢复双连接探针 `fourth-wire1.exit` 为 0，复合主键百万行探针报 2013，随后单跑 snapshot | `fourth-snapshot.exit` 为 1，2344 匹配、752 差异、14610 异常，67 份零比较。单跑未覆盖全套报告 |

## 第一个未完成项及顺序

1. 先核对第十二版构建、独立原件、snapshot 和 zz_accesscontrol 两域、全量回放的实际结果。第九版普通构建未成功。第九版已实现恢复期间的发布关系变更，`ninth-pubs` 11 项、`ninth-debug-kill` 28 项通过。调试域 `ninth-debug-snapshot` 退出 1，测试器退出 143，90 秒超时。启动第 41 份原件时超时，77 份全部未报告，不推断语句得失。第七版在 `snapshot/restore_dropped_account.sql` 第 356 行遇到发布关系冲突，第九版日志已执行到该文件第 400 行，还须用普通构建确认。另查 `cluster_level_snapshot_restore_to_nonsys_account.sql` 第 56 行 6000 毫秒超时和后续四处损失，见诊断明细（历史路径 `../compatibility/results/2026-12-12-official-sql/seventh-debug-snapshot-delta.tsv`）。原件先写入两批含整数常量列的复合主键序列，再做范围删除。不可提高超时或缩小原件。
   现有证据中 `sixth-b-account` 9 项、`sixth-b-crash` 4 项、`sixth-wire-debug2` 2 项、`seventh-b-view` 3 项通过。旧读者 v7 缺失未验。第六版第一次真实驱动测试触发历史 public 登录断言冲突，参见 ADR 0015，改为验证角色和禁止建库。第七版首次视图快照测试被旧调用入口拒绝，已修并复验。调试插桩不替代 make restore-wire-crash。
2. 核对第四版门禁的首个失败，针对同根因修复。后续源码要独立重跑完整门禁，包括新增的账号恢复和集群成员强杀场景。串行构建只限制编译并行度，不改测试超时、内存预算、比较器或 SQL。为避免主机负载混入超时，尽可能错开重编译与正式回放。
3. P0 还有五个超时域，以及第三版六个首超时导致的 14 条失配。`optimizer/blockfilter.test` 第 11 行是复合主键和序列投影。`$E/composite-probe.py` 的第四版双连接对照在 131072 行耗时 4.3781 秒，1000000 行在 6.0012 秒报 2013。第八批已扩展 `engine/derived_query.rs` 和 `write.rs`，验证了主键映射、回滚、读视图和重开，仍须对照测量及实际原件复跑。另有 `dml/delete/delete.test` 第 184 行的无主键自插入、`function/table_func_generate_series.test` 第 44 行的宽文本批量写。先验证重复键、可见性、取消、恢复和资源上限。不得靠提高超时或跳过验证提速。
4. 继续处理 tenant、zz_accesscontrol 和其余领域，按最新全量的共同首差异重排。每批更新此页、[缺口账本](../../full-capability-gaps.md)、[兼容矩阵](../../compatibility.md)、[变更记录](../../../CHANGELOG.md)和证据索引（历史路径 `../compatibility/results/2026-12-12-official-sql/README.md`）。用户没有授权提交、合并、推送、外发、派工或清理工作树。不要停止其他容器或操作业务数据。

## 已核验的边界

固定 MO 为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，官方测试器为 `309a0ca650e0c55e90292767fd61e4976818d66d`，沿用仓库两份补丁。输入按 Git blob 核验，72 域、775 份 sql、234 份 test、1009 份对应预期和 296 个资源。另有一份无脚本结果。上游忽略 6 份单列。原件、预期、资源、比较规则、精度及限时不可修改。

| 同一构建的全套结果 | 域通过 / 失败 / 阻塞 | 文件通过 / 失败 / 仅异常 / 未报告 / 忽略 | 语句匹配 / 差异 / 异常 / 忽略 |
| --- | --- | --- | --- |
| main-658c5d12（历史路径 `../compatibility/results/2026-12-12-official-sql/main-658c5d12-summary.json`） | 5 / 62 / 5 | 112 / 404 / 122 / 365 / 6 | 34400 / 13537 / 19141 / 374 |
| third-full（历史路径 `../compatibility/results/2026-12-12-official-sql/third-full-summary.json`） | 5 / 62 / 5 | 119 / 433 / 86 / 365 / 6 | 36318 / 14471 / 16289 / 374 |

两次均退出 1。仅 644 份有同口径报告，新增整份通过 7、失去整份通过 0，新增匹配 1932、失去匹配 14。未报告的 365 份不推断通过或无退化。详见逐行变化（历史路径 `../compatibility/results/2026-12-12-official-sql/third-full-against-main-658c5d12-delta.tsv`）和未比较域（历史路径 `../compatibility/results/2026-12-12-official-sql/third-full-against-main-658c5d12-missing.tsv`）。

第四版单文件（历史路径 `../compatibility/results/2026-12-12-official-sql/fourth-focused.json`）中 `pessimistic_transaction/create_table.sql` 已 23/23，第三版第 65 行删库退化已在此范围消除。`restore_dropped_account_with_account_sp.sql` 为 30 匹配、4 差异、0 异常，剩下 SHOW ACCOUNTS。`ddl/drop_if_exists.sql` 为 30 匹配、3 差异、0 异常，故障注入函数仍缺。不能据此改变正式套件状态。

## 代码与验证入口

- 先读 [AGENTS](../../../AGENTS.md)、[开发门禁](../../development-gates.md)、[官方回放](../../mo-regression.md) 和 [架构](architecture.md)。用户已授权本目标所需内部格式、事务、权限与恢复调整，重大规则变化先改 ADR，写明恢复及回退。在独立工作树、隔离容器、临时数据库和合成数据上验证，禁止真实迁移、回填、部署和接触现役库。
- [ADR 0016](../../adr/0016-internal-account-directory.md) 对应 `engine/accounts.rs`、`account_sql.rs` 和 `system_catalog.rs`。[ADR 0178](../../adr/0178-rocksdb-column-engine.md) 对应 `engine.rs`、`rocks.rs`、`schema.rs`、`write.rs` 的私有表、空写集删库与原始列名。[ADR 0180](../../adr/0180-column-named-snapshots.md) 对应 `snapshots/v2.rs`、`snapshots/restore_scopes.rs`、`engine/snapshot_query.rs` 及 Go 握手与强杀测试。固定 MO 的实现参考从 `pkg/frontend/snapshot.go` 的 restoreToCluster、restoreToAccountUsingCluster、restoreSystemDatabase 进入。
- macOS 不直接执行 Rust 测试。专用容器为 Linux arm64、Rust 1.97.1、Go 1.25.7、3 CPU、6 GiB、无外网。完整源码在 /work，确认空闲后方可使用本地 `bash "$E/update.sh"` 同步当前差异。该脚本只覆盖相对 HEAD 有差异的文件，不处理已经撤回的变更或删除。存在此类变化时，在新目录完整同步再核对，不能信任旧副本。仓库强制顺序如下，每步单独保存退出码和日志。

```bash
make inventory
docker exec -w /work "$C" env CARGO_TARGET_DIR=/work/target CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=1 make check
docker exec -w /work "$C" env CARGO_TARGET_DIR=/work/target CARGO_BUILD_JOBS=1 make restore-wire-crash
docker exec -w /work "$C" env CARGO_TARGET_DIR=/work/target CARGO_BUILD_JOBS=1 make build
```

完整回放使用 证据索引中的命令（历史路径 `../compatibility/results/2026-12-12-official-sql/README.md`）。每次选择全新标签，核对 `upstream/matrixone.toml`、tester 差异、普通二进制 SHA-256、各域会话、UTC、6000 毫秒和原始清单。`$R/<标签>/` 保存 mors、summary、domains、files、first-mismatches 和 inventory，`$R/<标签>-NNN/` 保存域日志及原始报告。先前全套使用独立工作树的 macOS 普通服务和临时库，Rust 测试在 Linux 容器内。最终验收仍须让同一个普通构建完成全部用例与适用门禁。强杀插桩后重建普通产物并核对哈希。只有全部有效用例通过、零差异、零异常、零超时、零漏报、零未执行、零退化且门禁全绿时才能完成 Goal。不能据此宣称生产、分布式或性能全面对齐。
