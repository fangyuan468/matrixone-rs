# 扫描诊断输出与冷态资格

`MORS_SCAN_DIAGNOSTIC=1` 独立开启；默认关闭。每行以 `mors_scan` 开头，含 `query_id`、事件字段和从 1 开始的该语句 `event_seq`。唯一写线程按 FIFO 出队顺序分配序号。格式化中、排队和正在写入的事件合计最多占 512 个槽，写入完成或失败后才释放写线程所占的槽。每帧最多 2048 字节，正文预留 256 字节用于序号、终态和 CRC；容量满、事件过长或写失败会丢弃事件并使该语句证据失效。终态中的 `dropped_capacity`、`dropped_format`、`dropped_writer` 分别记录容量、格式和写端拒绝；终态自身未能输出时须按缺失终态拒收。共享队列不因锁争用直接拒收。写线程独立输出到进程 stderr，SQL、取消、回包、预算及许可清退不等待输出。写失败只使证据失效；写线程不持有 Rust 的 stderr 全局锁。进程退出不会等待诊断队列排空。

写线程启动时仅屏蔽自身的 SIGPIPE；设置信号掩码失败则停止输出并拒收证据。macOS 的管道 SIGPIPE 可能被投递给其他线程，写线程因此复制 stderr 并持有副本，在该副本经 `fstat` 确认为常规文件后才输出；管道、终端、socket 和无法检查的描述符均停止输出并拒收证据。重定向更换 stderr 后，已启动的写线程继续使用原文件，运行侧应采集该文件。该实现不修改进程信号处置或共享 stderr 文件描述状态；Linux 真实 wire 断管仍需另行验收。

每个完整行以 ` crc32=xxxxxxxx` 和换行结束，CRC32 使用 IEEE CRC32（如 Python `zlib.crc32`），覆盖从 `mors_scan` 到校验字段之前的全部字节，不含空格及校验字段。CRC 用于发现截断和意外损坏，不是防篡改认证。写入失败或部分写入可能导致缺行或畸形行；其他 stderr 输出可能混入。运行侧必须完整保存原始字节，不得仅 grep 出 `strict_cold_eligible=true`。

每个有扫描的语句在 `role=statement` 报告 `strict_cold_candidate`，随后异步输出唯一的 `role=terminal`。运行侧按预期 `query_id` 等待终态，设置外部超时；超时、进程退出、无完整终态、无摘要、校验失败、序号不连续或重复、`evidence_status!=complete`、`dropped!=0`，均拒收。必须同时核对摘要 `strict_cold_candidate=true` 与终态 `strict_cold_eligible=true` 才能认定严格冷态；`candidate` 本身不是门禁结果。完整终态只能证明此前诊断事件已成功交给 stderr，不能证明采集器已持久化或未在下游丢失，采集器须自行确认完整接收。写线程一旦遇到写失败，此进程后续语句也不再声明证据完整。

严格冷态还要求 SQL 成功、恰好一个受支持且完成的扫描路由、没有失败或回退、热 payload 实际读取及热行交付均为零。多扫描语句拒收；同一视图、SQL、结果、有效 worker 和两个模式仍须调用方另行核对。inline、object 和热 `*_payload_read_bytes` 是完整取得的物理编码输入；用途及 `inline_bytes`、`object_bytes`、`hot_bytes` 是通过对应校验后交付的消费口径，二者不可相加。短读、许可重获失败及尚不能识别来源的读取为 NA；侧读、缓存交付和预算代理也不与 payload 相加。热段 inclusive CPU 含 reducer；仅热探测成功且无热输入时可记录其 scan CPU。混合冷热纯扫描 CPU、纯 wait 均为 NA。

当前 typed Q6 仍由协调者扫描，`sum_worker` 只做局部聚合；这不证明两个实际扫描者。后块前看会与前块共享预算，现有接口尚未保证前块及有序归并所需的额度；预算反例和未完成项见 `target/p1f-q6-two-scanner-evidence/`。

已准入的 `parallel_count` 和 `parallel_group_count` 入口登记为额外路由，无论后续成功、失败或回退均不允许与其他扫描组成严格冷态；此登记不表示 COUNT 的热读取字节已经完整计量。

离线入口 `scripts/w4_sf1.py --fixture-manifest <fixture.json> --reduce-records <records.json> --evidence <new-dir> --gate p1` 读取数组记录：每项提供 `query`（q6/q9/q15）、实际 `route`、`query_id`、`raw`（`path`、`sha256`），Q15 另提供 `declaration`（`scope:ordinal`），可附 `round`、`arm`。路径相对 records 文件，原始字节经 SHA 校验后归约，输出三张 TSV 和包含完整观察、原始引用及缺口的 gate.json；该离线入口始终返回非零，不放行 P1。P1 live 的独立诊断轮调度 Q9/Q15 事件并等待终态，留原始日志及归约表；该入口尚待 Linux 实服验收，单次诊断不能代替正式配对轮。双冷块扫描、真实 Q9 allocator 和 Q15 重试账本也尚无证据。

legacy 热页的 `candidate_bytes` 记录候选载荷读取，`delivery_bytes` 记录为访问下游行而额外读取的载荷。布局直接交付已读取的值后，后者为零；成功路径的 `hot_bytes` 与实读载荷按一次计量。旧日志中二者可同时非零，归约仍按录制时的实际读取口径处理。

## Q6 计数归约

只对完整终态、成功的单一路由及同一 query/scan/attempt 归约。legacy 的 `prepare`、`projection_prepare` 和 `hot` 属于同一语句，但 hot 使用自己的 scan ID；只有单路由严格冷态才可按 query ID 与成功的冷 attempt 关联。vector 的 storage、coordinator 和 sum_worker 使用相同 scan、`attempt=1`，没有以 SUM worker 冒充扫描 worker。

成功冷段的编码 payload 分母为 `predicate_bytes + projection_bytes + visibility_bytes = object_bytes + inline_bytes`。这些字段均按成功读取并交付解码器计量；与 checksum 前的 `object_payload_read_bytes` / `inline_payload_read_bytes` 分列对账，失败读取不应当作合格样本。`repeated_payload_bytes` 已包含在分母中：typed 使用现有的已见 `(block,column)` 重读分支统计；legacy 的单块扫描每个内部列和业务列最多读取一次，谓词与投影重合时复用列，因此每块该值为零。重试是另一个 attempt，不合并为成功 attempt 的重读。当前列缓存交付解码值，`encoded_cache_delivery_bytes=0`；`decoded_cache_requests` 和 `decoded_cache_value_bytes` 不加入编码分母。对象句柄命中仍可能读取 payload；目录和位置侧读也不加入分母。

legacy 块事件的 `blocks`、`pruned`、`visible_rows`、`selected_rows` 分别表示实际枚举、zone-map 裁剪、可见行和谓词选中行。`delivered_batches` 在 reducer 成功消费非空批后增加；按 worker 汇总 `delivered_batches>0` 的块才证明该 worker 有效交付，不能用可见行替代。vector 不执行 Q6 zone-map 裁剪，`pruned=0`；`invisible_blocks` 是读取可见性后无可见行的块，协调者 `no_selected_blocks` 是有可见 morsel 但全部谓词零选中的块，两者相加包括已读取但无选中 morsel 的块。`zero_selected_morsels` 是零选中的批，`projected_morsels` 是非空晚投影成功交付的批；sum_worker 的 `status=ok` 事件才证明融合乘积/SUM 成功，按其真实线程分别统计。

严格无热且所有时钟可用时，legacy 可把 `prepare.scan_cpu_ns + Σ成功块.scan_cpu_ns + coordinator.scan_cpu_ns + projection_prepare.scan_cpu_ns + hot.scan_cpu_ns` 作为已计扫描段 CPU；块计时已扣除 reducer，coordinator 的目录/准备/派发与块互斥，合并和 reducer 不计入扫描。零热且探测成功时 hot 的 `scan_cpu_ns` 才可用，否则为 NA。vector 的协调者 `scan_cpu_ns` 包含存储与谓词、列投影，扣除聚合交接区；sum_worker 的 `cpu_ns` 是融合乘积/SUM，不加到扫描 CPU。单独的调度间隙与最终聚合合并不属于上述已计段。冷段解码占比以同一范围 `decode_cpu_ns / scan_cpu_ns` 计算，分母为零或任一时钟不可用则为 NA。混合热输入时完整扫描 CPU、ns/B 与完整解码占比均不可用，不能用 wall 减 CPU 推导等待。

## CTE 与执行跟踪

`MORS_CTE_TELEMETRY=1` 独立开启 CTE 事件，`MORS_EXEC_ROUTE_TRACE=1` 开启执行跟踪。它们与扫描诊断共用有界异步写线程；同一语句的 CTE 和执行跟踪共用传输序号和丢弃计数，与扫描序列分开。CTE 原有 `seq` 是业务事件序号，传输顺序使用 `event_seq`。采集器须同时纳入同一 query ID 的 `mors_cte` 和 `mors_exec` 行（执行跟踪的 query ID 可能带双引号），核对 `event_seq` 和 CRC；有 CTE 引用的语句须出现 `mors_cte role=terminal`、`evidence_status=complete dropped=0`。独立执行跟踪以 `mors_exec role=terminal` 表示传输终态，不构成 CTE 样本。终态缺失、序号不连续、损坏或丢弃均拒收整条语句。线程和队列在语句入口、CPU 许可之外初始化；生产者只读取已发布状态。格式化中、排队及正在写入的帧共同占用 512 个槽，槽满或 writer 已失败时先计丢弃，不构造字段或格式化。线程初始化或写入失败时队列清空并停止接收；写线程阻塞时队列满会丢弃，SQL 不等待。

Q15 形态的受支持路径在真实读取入口发出成对 `source_scan_start` / `source_scan_terminal`：`producer_cte` 是声明的 scope:ordinal，`producer_run` 是实际生产运行，`physical_scan_id` 在语句内与扫描诊断共用发号器；只开 CTE 时同样可用。`attempt=1` 表示此入口的首次尝试，不代表已经覆盖底层并行重试。legacy 的 `cold_batches` 是向下游回调提供的整批行数，提前停止或回调失败时含整批，`hot_rows` 是提供给回调的行数；typed 的 `morsel_stream` 是已解码 selected 行数、在 CTE 谓词之前统计。终态 `stopped` 指下游返回停止，`error`、`cancelled` 与成功分开。冷批和热行是两个实际入口，不应合并为一次扫描；memo 命中和 replay 不新建扫描。规划、绑定及失败于流入口之前不产生该流的扫描事件。

同时开启 CTE 与 scan 时，受支持的 legacy 冷并行聚合在协调线程发出 `parallel_attempt_start` / `parallel_attempt_terminal`，关联 producer、声明、F1 的 scan/attempt、实际 worker 数及租户、表、读水位和目录根。worker 的块结果及退出在 F1 中按真实 worker/block 发出；终态区分成功、重试、回退、取消及阶段和错误码。失败尝试不向 SQL 发布部分结果。仅在原执行实际进入相同表、相同底层快照的顺序物理入口时发出 `parallel_sequential_takeover`；内部比较快照身份，日志不输出内存地址。采集方须同时校验两套传输终态并核对 worker 退出、尝试结果和接手边，丢帧或关联不全须拒收。

该关联覆盖冷尝试的 worker、validate 和 merge 退出以及冷端成功后的热端回退，不覆盖所有 legacy 直接热页路径；它不证明冻结 Q15 自然触发或完整扫描闭合。注入样本与自然样本须分别记录，丢弃或缺少终态不能推断为零。

`consumer_instance` 在语句内为实际打开的 legacy 消费和 typed 游标分别发号；相同引用再次打开得到新号。legacy 的 `consumer_open`/`consumer_close` 以同一 ID、声明、producer run 和 memo generation 关联。`measurement=sink` 时 `variable_payload_bytes` 是实际交给 sink 的拥有型可变长度 Cell 的字符串、二进制及向量 payload 长度之和；它包括回调返回停止或错误的那行，不包含固定宽值、Cell 和分配器容量，也不证明下游实际读取了全部字节。`row_size_bytes` 仍是 `join_estimate`，不可当成实读字节。返回物化结果的下游消费未观测，相关字段为 none。

typed 的 `consumer_cursor_open`/`consumer_cursor_close` 分别在 MAX、JOIN 的真实游标调用区间发出，关联声明、producer run 和封存版本。`logical_slot_bytes` 只是访问槽位的固定宽逻辑大小（含 NULL、不含 validity），`read_payload_bytes=unavailable` 不做推算。`first_ns`/`last_ns` 相对该消费的 open，close 的 `wall_ns` 是包含等待的区间；`cpu_ns` 是同一线程的区间 CPU，包括区间内检查和处理。异常退出的游标记录 `error_or_cancelled`，应结合语句执行终态判断首错。legacy 的 CPU 覆盖整个执行调用，包括 producer、嵌套消费和下游回调；它与这些阶段重合，不是独占消费 CPU，不能加总。CPU 时钟不可用时为 unavailable。

typed `stage_cpu` 的 `scan_group` 覆盖扫描、解码、分组和 I/O 回调，wall 包含等待；线程 CPU 只计该线程。`append_seal` 的 append CPU 累加每次批追加函数调用（包括校验、容量计量及分配），seal CPU 只覆盖 Ready 状态切换；它们不是整个分组结束过程，也不是完整物化的 CPU。未进入的 seal 为 unavailable；时间重合关系不能通过相减或相加推断。继续在实际消费/复制点取得完整实读字节与独占消费 CPU，不能由声明身份或槽位宽度推算。

## JOIN 事件

`MORS_JOIN_EVENTS=1` 独立启用，默认关闭。SQL 语句入口在取得执行许可前初始化相同的有界输出；JOIN 使用与扫描及 CTE 各自独立的语句输出账本。事件形如 `mors_join_event {JSON} event_seq=N crc32=...`，JSON 的 `statement_id` 是原始 SQL 查询 UUID；真实执行事件保留 route、node、invocation、构建尝试和分区身份及原有计数。`mors_join query_id=UUID role=terminal sql_status=...` 是该账本唯一传输终态。CRC、FIFO 序号、丢弃、writer 失败及完整性检查同上；调用方必须按 UUID 取齐事件和终态，缺终态、序号断裂、CRC 不符、`evidence_status!=complete` 或 `dropped!=0` 均拒收整条语句；局部有效帧不证明完整。SQL 错误保持原业务错误，终态只报告 SQL 成败。进程退出不保证队列排空。

外排 invocation 的 `partition_count` 表示已经进入统计的分区数，不再内嵌无界 `partitions` 数组；对应 `join_partition` 事件携带 `partition`、`build_side`、`left_frame_bytes` 和 `right_frame_bytes`。以 statement_id、route、node、invocation、active_build_attempt 和 partition 对账，要求每项唯一且数量与父记录一致；未进入统计的提前失败分区不贡献计数。跨分区末批仍由 invocation 的 `output_stage=emit_final_batch` 表示。失效或缺失证据不能据可见分区推断总量。载体与主键重入的计数归属见兼容矩阵。
