# 研发检查点

## 2026-12-23 · Embedded 初始增量

- [架构决策](../adr/0001-foundation.md)及[运行契约](../architecture/README.md)已经建立。首个可运行版本覆盖 21 个核心 Crate、4 个适配器及 CLI，共 26 个 Workspace 成员。
- [首批实现](https://github.com/kyf/toma/commit/a8e71e87bce12927cc4e6881e8d5531fd14fca5d)在 Linux x86_64、Rust 1.100.1 验证。25 项测试通过，分别为 SDK 与运行时 13、本地通信 2、MCP 3、模型协议 3、Wasmtime 4。七个离线示例和 CLI 验证通过。
- 验证边界包括模拟模型、模拟 MCP 对端、真实本地 Wasmtime、进程内邮箱。尚未用付费模型或外部 MCP 服务验证。没有对外发布或部署。
- 复核入口为 `bash scripts/check.sh`，需要 Bash、Python 3 和稳定版 Rust。优先核对最新提交及 CI 结果。检查点记录已验证行为，后续版本以实际提交和测试结果为准。

## 2026-12-23 · 结构化交付

- Builder 与 TOML 共用命名的结果契约。模型输出经类型解析和业务规则双重校验，失败结果不进入会话。工具调用能力在模型请求前检查。
- 本地执行 bash scripts/check.sh 通过。共 28 项测试，其中 SDK 与运行时 16 项，另有七个离线示例、CLI、格式、Clippy 与文档链接检查。GitHub Actions 工作流已配置，远端状态以 Actions 记录为准。

## 2026-12-23 · 工具注册

- 新增 `#[toma::tool]`，将有类型的异步业务函数生成为工具构造器。示例已切换到该入口，测试覆盖名称、描述、参数 Schema 和宿主身份传递。
- 最新本地检查共 29 项测试通过，七个离线示例及 CLI 运行成功，Clippy、格式、文档链接和严格的 rustdoc 构建通过。远端工作流配置已经提交，当前无可确认的远端执行结论。

## 2026-12-23 · 请求预算与历史窗口

- SDK 与 TOML 的 max_context_bytes 对每次模型请求限制内部表示的 UTF-8 大小。保留完整当前交换与最新连续问答，历史不被永久删除。工具请求失配或本轮超限会中止调用。
- 先复跑上一个提交，29 项测试通过。新增精确字节边界、工具配对、会话裁剪、超限预检四项测试。修正拼接问答时多计一个分隔符的问题后，bash scripts/check.sh 本地通过，共 33 项测试、七个离线示例与 CLI。当前未计算厂商特定 Token。

## 2026-12-23 · 流式预览和单工具 SSE

- 新增 Runtime::run_stream、Session::send_stream 和独立有界预览通道。输出契约和额外策略启用时只发送进度元数据。未成功的模型片段不进入 Session，模型流结束后仍须通过策略和业务验收。
- 新增 OpenAI Chat Completions SSE 字节解码、单个工具参数分段拼接和明确的终止标记检查。修正测试夹具中的双重转义后，七项模型适配测试均通过。未使用真实账号。
- bash scripts/check.sh 通过，累计 44 项测试、八个离线示例、CLI。新增验证覆盖 Unicode 网络分块、断开与取消、慢消费者、失败回复、受控预览、长度上限及单一终态。

## 2026-12-23 · Skill 目录、MCP 校验与管道

- 加入受信技能目录发现、延迟激活和 references / assets 按需读取，拒绝符号链接、越界路径、脚本和超限文件。案例改为实际加载本地目录。
- MCP 发现时离线编译 JSON Schema。无效参数在发出业务调用前拒绝，响应按声明的输出 Schema 验证。新增有界 stdio 帧处理、调用关联、取消通知与断开后停用连接。
- 运行 bash scripts/check.sh 与严格 rustdoc 构建通过，共 57 项测试、八个离线示例和 CLI。新增 5 项技能目录测试、3 项 Schema 测试和 5 项管道测试。使用本地 Tokio 模拟对端，没有启动外部 MCP 进程。

## 2026-12-23 · 按模型估算 Token

- Runtime 按模型别名注册计数器，Agent Builder 和 TOML 可缩减窗口或增加输出预留。计数器必须覆盖完整请求。与字节上限同时使用时保留两项都能容纳的最新连续问答，绝不截断当前工具结果。
- 新增七项测试，覆盖 1024 对历史的选择与估算次数、无效配置、计数错误、模型别名隔离、工具回填、流式预检和计数期间取消。先执行 cargo test -p toma -p toma-context --locked，再通过 bash scripts/check.sh 和严格 rustdoc，共 64 项测试、八个离线示例和 CLI。
- chatbot 采用可复现的模拟计数器。模型实际分词器、输出上限和计费仍待单独验证。

## 2026-12-23 · Streamable HTTP 和传输边界

- 复核 [b384653 的推送检查](https://github.com/kyf/toma/actions/runs/51333394122)通过。MCP 现支持单请求 JSON 和 SSE 响应，stdio 与 SSE 对进度和日志通知采用相同的丢弃规则，拒绝反向请求和混合响应。
- 新增七项测试。复跑 cargo test --locked -p toma-mcp 共 18 项通过。bash scripts/check.sh 在 Rust 1.100.1 下通过，共 71 项测试、八个离线示例、CLI 和文档检查。修复 CLI 与 SDK 同名导致的文档输出冲突，并把严格库文档检查加入脚本。
- 验证使用内存管道、HTTP 请求构造和固定响应。没有对外发送请求。真实服务兼容性和进程隔离留待联调。

## 2026-12-23 · 隔离作业的生命周期

- [1cb7f01 的推送检查](https://github.com/kyf/toma/actions/runs/51354715311)通过。ProcessSupervisor 统一约束作业启动、交互、取消和清理。不确认清理就不交付结果，管理器与克隆一起停用。IsolatedTool 将固定的一份 MCP 工具声明绑定到受控管道，重新发现后校验 Schema 才允许业务调用。
- cargo test --locked -p toma-sandbox -p toma-mcp 通过。新增六项生命周期测试和四项 MCP 隔离绑定测试。bash scripts/check.sh 通过，共 81 项测试、八个离线示例、CLI、严格库文档和链接检查。
- 当前验收以模拟后端、内存管道和 Tokio 虚拟时钟为准。没有启动主机命令。真实后端的隔离保证与残留回收依赖宿主平台，保留 Q02。

## 2026-12-23 · 第一组可持久化写入状态

- [5012e07 的推送检查](https://github.com/kyf/toma/actions/runs/51355783587)通过。工作区新增内存和 SQLite 两个适配器。RunKey 绑定宿主身份、实例、任务与运行，RunState 在单个原子检查点保存写入声明、审批和凭证转换。changes_since 只导出阶段与修订号。
- 修正损坏样本测试中错误的数组索引后，cargo test --locked -p toma-storage-sqlite 四项通过。覆盖同一套后端契约、并发竞争、租户与主体隔离、超限、重开、格式错误保护。bash scripts/check.sh 本地通过，共 85 项测试、八个离线示例和 CLI，包含严格库文档。
- 本层只负责合法状态转换和版本比较。授权、审批有效期与实际工具调用还需要通过 Runtime 接入。普通多步任务仍然不支持崩溃恢复。

## 2026-12-23 · 运行时审批与跨进程恢复

- [02c3695 的推送检查](https://github.com/kyf/toma/actions/runs/51356844594)通过。SDK 新增 WriteTool、WriteContext 和 Runtime::write_run。Agent 的 write_tools 独立授权。审批绑定身份、版本、原始声明与修订号。获准后先以版本比较预留写入资格，后续仅查询业务凭证。
- [销售助手](../../examples/sales-assistant/README.md)分别用两个 SQLite 文件保存业务单据和运行状态。子进程在审批后、预留后写入前、业务提交后回执前退出。父进程分别恢复三次，对应订单数为 1、0、1。无法确认是否已写入时保留 Reconciling。两套运行时并发恢复时业务写入计数为 1。
- 修正过期判断的错误传播和示例 SQLite 整数类型后，cargo test --locked -p toma-storage-sqlite 四项存储契约和八项恢复测试通过。bash scripts/check.sh 通过，共 93 项测试、九个离线示例、CLI、严格库文档与链接检查。
- 本次验收为显式单动作写入，审批人和 CRM 使用本地样例。没有自动拦截已有原生工具或 MCP 工具，尚未覆盖任意多步策略恢复、人工审批界面或生产系统。

## 2026-12-23 · 固定版本的内存实例

- [08c0201 的推送检查](https://github.com/kyf/toma/actions/runs/51357936594)通过。AgentTemplate 和 InstancePool 可创建受权实例。子模板需显式授权，只能收缩能力，按决策步骤复查祖先权限。共享树级步骤、取消与绝对到期时间。临时实例和会话实例均按句柄释放名额。
- cargo test --locked -p toma --test instances 七项通过，覆盖租户限额、重复版本、越权、循环、撤权、并发步骤预算、历史隔离和到期。multi-agent 现由两份模板与两个本地邮箱完成请求回复。bash scripts/check.sh 共 100 项测试、九个离线示例、CLI 和文档检查通过。
- 模板注册、名额和会话都在内存。还没有跨进程的持久实例、配额与自动调度。

## 2026-12-23 · 本地邮箱的限时回复与重新绑定

- [a2b83af 的推送检查](https://github.com/kyf/toma/actions/runs/51358927567)通过。回复限定最初绑定的两个端点、原请求 ID 和同一有效期，地址重新绑定后旧请求不能回复给新实例。回压失败不消耗回复资格。调试输出不含正文。
- cargo test --locked -p toma-communication 八项通过。六项新测试覆盖迟到、路由身份、头部改写、回复循环、队列回压、并发争用和过期。bash scripts/check.sh 本地通过，共 106 项测试、九个示例、CLI 和文档检查。
- 当前仅在进程内约束单条请求的回复资格。不保证业务去重、离线重投或持久收发。

## 2026-12-23 · 模型流式能力与输出限制

- [04dab4f 的推送检查](https://github.com/kyf/toma/actions/runs/51359602176)通过。StreamSupport 明确区分无流、流式文本和流式工具，预检早于 Token 估算和模型请求。OpenAI 适配器支持显式设置完成额度，并将该上限纳入输入预算的最小预留。旧流式适配器需新增 stream_support 方法。
- 限定单个选择、函数名、对象参数 Schema 和响应内容。cargo test --locked -p toma -p toma-openai 通过，新增五项测试。bash scripts/check.sh 本地通过，共 111 项测试、九个示例、CLI 和严格文档检查。
- 仅核对协议样本。真实分词器、模型支持范围和实际输出消耗未验证。

## 2026-12-23 · 长期实例的轮次间休眠与唤醒

- [8b50876 的推送检查](https://github.com/kyf/toma/actions/runs/51360399570)通过。InstanceStore 在内存和 SQLite 中按身份、版本和修订号保存长期根实例。唤醒前独占本轮，完成后只保留成功问答，持久化剩余步骤并释放名额。
- 新增六项测试，验证跨连接竞争、重开恢复、模板与权限变化、过期、超限结果、处理中断不重放。cargo test --locked -p toma-storage-sqlite 合计 18 项通过。bash scripts/check.sh 共 117 项测试、十个离线示例、CLI 及文档检查通过。[示例](../../examples/sleeping-instance/README.md)展示两次重开后保留两轮、剩余两步。
- 当前由宿主显式唤醒。处理中途退出会留下 Processing，自动接管和多步回放尚未提供。租户并发额度只在单进程内实施。

## 2026-12-23 · 长期实例的持久收件与去重

- [0e46a7e 的推送检查](https://github.com/kyf/toma/actions/runs/51361317266)通过。首次 enqueue_event 将格式 1 升级到格式 2。宿主凭实例、修订号与事件 ID 调用 deliver_event，只执行落盘正文。单一事务提交问答、剩余步骤与交付状态。普通唤醒不能跳过待处理事件。
- [新增六项测试](../../integrations/storage/sqlite/tests/instances/inbox.rs)。重开后两个连接并发竞争，模型调用一次。在模型已开始后丢弃投递任务，重开后保持 Processing，再次投递没有触发模型。还验证了内存与 SQLite 行为一致、权限与版本、到期、超限、重复 ID、错误快照和旧格式升级。
- cargo test --locked -p toma-storage-sqlite 共 24 项通过。bash scripts/check.sh 本地通过，共 123 项测试、十个离线示例、CLI 和严格文档检查。[示例](../../examples/sleeping-instance/README.md)重开数据库后使用事件 ID 取得第二轮正文，保留两轮问答及剩余两步。
- 当前仅支持宿主显式投递，单实例同时容纳一个待处理事件，终身保留至多 1024 个事件 ID。回执不证明外部写入结果。处理中断后禁止自动重放。

## 2026-12-23 · 中断执行的授权核对与终结

- [e1fc9f8 的推送检查](https://github.com/kyf/toma/actions/runs/51362696590)通过。close_interrupted 要求原 Processing 快照、已认证的同租户审核人、核对证据引用和宿主授权确认。校验模板、权限、完整快照并比较修订号后才能终结。持久化格式 3 保存审核信息，中断事件保留 Interrupted 回执，原身份不能再次运行。
- [五项新增测试](../../integrations/storage/sqlite/tests/instances/review.rs)验证跨租户与被撤权请求拒绝、相同版本替换正文拒绝、过期实例核对、并发审核、迟到写回及损坏记录。既有模型中断测试扩展到核对关闭，重开后模型调用次数仍为零。
- cargo test --locked -p toma-storage-sqlite 共 29 项通过。bash scripts/check.sh 共 128 项测试、十个离线示例、CLI、严格库文档和本地链接检查通过。
- [接入指南](../guides/README.md)说明宿主必须先隔离原工作者并核清外部结果。框架不检测外部工作者是否已退出，不会凭超时重置实例、补写答案或重新投递。当前快照仅保存核对引用，证据原件由宿主保管。

## 2026-12-23 · 按已认证作用域发现待处理事件

- [d24d2b4 的推送检查](https://github.com/kyf/toma/actions/runs/51363563861)通过。InstancePool::queued_events 在一个租户、用户、会话内按键分页。可选 InstanceIndex 由内存有序映射和 SQLite 主键实现。每页最多检查 64 个实例并预读一个键。SDK 仅返回获得模板授权且未过期的待处理实例键、事件 ID、修订号和分页游标。
- [新增四项测试](../../integrations/storage/sqlite/tests/instances/discovery.rs)。两种后端覆盖空页、跨作用域、特殊字符、过期和过滤。SQLite 验证重开后发现、撤权、竞态及下一页损坏快照不提前加载。校验乱序、重复、越界和错误编码。发现不运行模型，竞争投递只运行一次。
- cargo test --locked -p toma-storage-sqlite 共 33 项通过。bash scripts/check.sh 共 132 项测试、十个离线示例、CLI、严格文档和链接检查通过。[长期实例示例](../../examples/sleeping-instance/README.md)第二轮仅凭 Scope 找回事件，输出保留两轮、剩余两步。
- 分页不是跨页快照，游标前新增的事件在下一次从头扫描时发现。当前需宿主显式读取并逐条投递，未启动后台调度。

## 2026-12-24 · 宿主触发的单批事件处理

- [34b255d 的推送检查](https://github.com/kyf/toma/actions/runs/51364438687)通过。InstancePool::dispatch_batch 按已认证作用域扫描一页，每个候选事件使用原修订号重新授权，最多同时处理指定数量且不超过租户的池名额。取消后等待已开始的处理完成，未领取的事件保留在队列。
- [批处理测试](../../integrations/storage/sqlite/tests/instances/batch.rs)覆盖分页、模型失败、超大结果、名额占用与归还、停止领取和两个 SQLite 连接竞争。取消与并发竞争两项各重复运行 25 次，均通过。cargo test --locked -p toma-storage-sqlite 共 37 项通过。
- [工单示例](../../examples/event-batch/README.md)重新打开数据库后两页处理三项，成功两项、模拟模型失败一项、待处理零项。bash scripts/check.sh 本地通过，共 136 项测试、十一个离线示例、CLI、严格库文档和链接检查。
- 调用方仍需检查每项的提交结果和运行结果。一个批次不会启动轮询、后台重试或跨进程调度。丢弃 Future 可能使已领取的实例停在 Processing。

## 2026-12-24 · 在实际调用与交付前复核执行条件

- 接续[单批处理](https://github.com/kyf/toma/commit/cd46573859d5b21f23729e3ecd9a085b4496ace3)。新增[八项回归测试](../../crates/toma/tests/runtime/boundaries.rs)，修复前七项失败。同步回调取消、关闭预览、撤销模板授权或收紧策略后，原路径仍可能启动工具或模型。结构化校验期间取消或交付值转换后不符合策略时，也可能错误交付。
- Runtime 在实际分派及最终交付前复查授权、策略、取消信号、预览连接和截止时间。结构化结果按校验后的值复核。新检查不再次消耗已扣步骤，最后一步仍可正常完成。[宿主回调约定](../protocols/README.md)要求策略可重复调用且无业务副作用。已开始的外部操作仍需单独核对。
- cargo test --locked -p toma --test runtime boundaries 八项全部通过。原生工具和沙盒桩的拒绝路径调用数均为零。bash scripts/check.sh 本地共 144 项测试、十一个离线示例、CLI 和文档检查通过。

## 2026-12-24 · 提交收件后唤醒本地消费者

- [d6c387a 的推送检查](https://github.com/kyf/toma/actions/runs/51431045147)通过。toma-scheduler 提供作用域固定的 EventInbox 与单槽通知通道。InstancePool::event_worker 将消费者绑定到同一存储和作用域，由宿主驱动 next_batch。首次主动扫描，处理完当前页后保留游标，期间新收到的通知触发下一次从头扫描。
- [七项测试](../../integrations/storage/sqlite/tests/instances/worker.rs)覆盖信号合并、等待中入队、游标前插入、跨作用域拒绝、撤权、离线后重开、名额耗尽、批内取消与结束。cargo test --locked -p toma-storage-sqlite 共 44 项通过。[订单示例](../../examples/event-worker/README.md)收到一次更新，处理一次后保存 Completed 和修订号 4。
- bash scripts/check.sh 本地通过，含 151 项测试、十二个离线示例、CLI 和文档检查。生产者释放后，消费者处理完已触发的扫描即可退出。
- 信号只在同一进程内生效。其他连接写入、未确认的提交、临时缺少权限或名额需要重新核对后由宿主 request_scan。没有后台轮询，不保证跨进程即时唤醒。

## 2026-12-24 · 运行事件的脱敏审计

- [00b59c4 的推送检查](https://github.com/kyf/toma/actions/runs/51431802784)通过。toma-observability 对 RunEvent 按字段白名单生成版本 1 的 AuditEvent。Runtime::audit 为每次运行绑定宿主分配的进程、租户、主体、根任务和操作代号。启用后映射缺失即拒绝执行。原始观察器可独立使用。RunReport 的 Debug 输出不再包含结果、工具名或错误正文。
- [六项 SDK 测试](../../crates/toma/tests/audit.rs)验证投影、关联、并发隔离、未绑定拒绝、取消、失败、流式预览和回调停止工具执行。[消费者测试](../../integrations/storage/sqlite/tests/instances/batch.rs)验证同一作用域内的并发实例能通过 BatchDelivery.run_id 关联到各自的成功和失败事件。
- cargo test --locked -p toma --test audit 六项通过。cargo test --locked -p toma-storage-sqlite 共 45 项通过。bash scripts/check.sh 本地 158 项测试、十二个离线示例、CLI 与文档检查通过。
- 宿主负责代号映射与审计归档。运行结束不保证外部副作用或休眠提交已确认。独立 WriteRun 事务、可靠归档及到期删除尚未接入此通道。

## 2026-12-24 · 同一作用域共享模型额度

- [024f986 的推送检查](https://github.com/kyf/toma/actions/runs/51432634270)通过。模型别名可配置宿主账户与整数费率。按裁剪后的输入估值和适配器输出上限原子预留 Token 与费用。SDK 与 TOML 可进一步限制单次 Run，子模板禁止放宽。普通与流式请求均发出可审计的 ModelReserved。
- [预算测试](../../crates/toma/tests/runtime/meter.rs)首次跑出 10 项通过、1 项失败，非空请求估算为零仍触发模型。修复后 cargo test --locked -p toma --test runtime meter:: 共 11 项通过。四个线程争用一份额度重复 40 次，每次只调用一次模型。覆盖溢出、作用域、工具回填、取消、撤权与提供者失败。
- bash scripts/check.sh 本地 169 项测试、十二个离线示例、CLI 及文档检查通过。未调用真实付费模型。
- [接入指南](../guides/README.md)区分输入窗口、单轮额度与共享余额。余额目前仅在进程内共享，预留后失败不自动退款。预留量不能作为实际结算凭据。

## 2026-12-24 · 重启后核对模型预留

- [49246b2 的推送检查](https://github.com/kyf/toma/actions/runs/51433713278)通过。新增 [BudgetStore](../../crates/toma-storage/src/budget.rs) 及内存与 SQLite 实现。Runtime::stored_model_meter 通过宿主分配的账户键和稳定预留 ID 去重，只有首次提交成功且复核授权通过的调用才可能发送。重复开户和重复 ID 均返回 Conflict。
- [八项存储测试](../../integrations/storage/sqlite/tests/budgets.rs)通过。独立连接同时申请同一 ID 和争用最后一份余额的测试重复 40 次，每轮两个场景均只调用一次模型。子进程在提交预留后退出，重开后同一操作被拒绝，余额只够一次新操作。还验证了更换模型别名、取消、提交回执丢失、作用域、容量和损坏数据。
- 追加损坏样本后复现了单独丢失明细会恢复余额的问题。现在解码时按全部预留重算并比对保存的余额，异常即拒绝。该检查无法识别完整旧备份回滚。
- cargo run --locked -p toma-storage-sqlite --example model-budget 输出 reserved=2 tokens_left=0 cost_left=0。bash scripts/check.sh 本地 177 项测试、十三个离线示例、CLI、静态检查及文档检查通过。
- [使用边界](../../examples/model-budget/README.md)包括每账户最多 1024 条、1 MiB、无自动退款。宿主需保存具体动作与预留 ID 的对应关系。实际结算、完整多步恢复和跨系统事务仍未实现。

## 2026-12-24 · 固定版本的声明式模板

- [e71f4af 的推送检查](https://github.com/kyf/toma/actions/runs/51434892066)通过。AgentTemplate::pin 将默认 ToolLoop 的完整定义和固定版本子模板清单写入内存或 SQLite。相同内容可重复登记，改动必须使用新版本。restore 按确切版本读取并要求宿主核对声明、重新授权。
- cargo test --locked -p toma-storage-sqlite --test templates 的[七项测试](../../integrations/storage/sqlite/tests/templates.rs)通过。覆盖 SDK 与 TOML 等价、子模板顺序、定义冲突、非法记录、有效但未获准的内容、缺少工具、重开时撤权与恢复。独立连接竞争登记不同定义的测试重复 40 次，均只有一个成功。
- [长期实例示例](../../examples/sleeping-instance/main.rs)先用 TOML 登记，重开 SQLite 后以 SDK 定义核对，继续消费待处理事件。cargo run --locked -p toma-storage-sqlite --example sleeping-instance 输出两轮对话，剩余步骤依次为 4 和 2。bash scripts/check.sh 本地 184 项测试通过，无失败或忽略，十三个离线示例、CLI、Clippy 与文档检查通过。
- 保护范围限同一宿主目录内显式登记的声明式模板，单条上限 1 MiB。现有实例不会自动生成模板。自定义 Rust 策略禁止落盘，模型、工具、账户和权限必须由当前宿主绑定。

## 2026-12-24 · 默认 ToolLoop 的逐动作检查点

- [33f08ea 的推送检查](https://github.com/kyf/toma/actions/runs/51435926360)通过。[create_loop 与 advance_loop](../../crates/toma-runtime/src/instance/resumable.rs)复用运行时的动作分派，用已固定的声明式模板逐步提交模型回复、工具结果与最终输出。内存和 SQLite 使用同一[存储协议](../architecture/tool-loop.md)。领取与提交比较完整快照，恢复时重检权限、隔离、时限、累计步数与模型额度。
- cargo test --locked -p toma-storage-sqlite --test loops 共 15 项通过。[双连接争用](../../integrations/storage/sqlite/tests/loops.rs)重复 50 次，每次只有一次工具调用。子进程在模型回复已保存、工具结果已保存、工具已执行但未提交三个位置退出，各重复 10 次。前两种从下一步恢复，第三种留在 InFlight，重开后模型与工具调用均为零。
- 新增的输出上限变化测试首次失败，预留时采用旧报价仍能进入模型。修复后在扣减前和实际调用前复核，额度已扣减时不退款。[其他测试](../../integrations/storage/sqlite/tests/loops/boundaries.rs)覆盖拒绝隔离降级、审批别名、重复调用 ID、输出校验、撤权与取消。
- [离线示例](../../examples/resumable-loop/README.md)在修订号 3 释放连接和运行时，重开后第 4 步提交结果，修订号为 9。bash scripts/check.sh 本地 199 项测试通过，无失败或忽略。十四个离线示例、CLI、Clippy 和文档检查通过。
- 当前仅支持显式启用的默认 ToolLoop。每个动作独立领取，已领取但未确认的动作禁止自动重放。快照含业务原文，单条上限 1 MiB。自定义策略、流式恢复和循环内自动审批暂未接入。

## 2026-12-24 · ToolLoop 中断动作的受权核对终结

- [bb5db48 的推送检查](https://github.com/kyf/toma/actions/runs/51483830869)通过。仅在原作用域、固定模板、当前权限、已领取动作和完整快照匹配，并由同租户审核人确认旧执行者已停止、外部证据已核对时，`close_interrupted_loop` 才终结为 Interrupted。只保留核对元数据和必要身份、时间信息，不生成执行结果，不重放，不自动退款。
- [核对测试](../../integrations/storage/sqlite/tests/loops/review.rs)新增五项。双连接并发审核并重开数据库的场景重复 40 次，每次只有一个成功，迟到写回均失败。测试还覆盖了业务结果先提交、过期、撤权、跨租户、快照替换和损坏数据。子进程在工具完成、结果未写入时退出，父进程验证退出后核对终结。
- `cargo test --locked -p toma-storage-sqlite --test loops` 的 20 项通过。`bash scripts/check.sh` 本地 204 项测试、十四个离线示例、CLI 与文档检查通过。格式 1 保持原样，首次核对终结使用格式 2，旧读取器不能读取此终态。核对本身不能终止活跃进程或撤销外部操作。

## 2026-12-24 · 已完成 ToolLoop 的最终交付恢复

- [4050dab 的推送检查](https://github.com/kyf/toma/actions/runs/51484650788)通过。新增 `InstancePool::read_loop_output`。重用受信模板与作用域检查，复核有效期、审计映射、原始候选值策略、当前输出契约和最终值。只读操作不领取动作、不重置时限、不重复计费。
- [进程测试](../../integrations/storage/sqlite/tests/loops.rs)在最终提交后、API 返回前退出，父进程重开后模型与工具调用均为零。四个退出边界和[双连接读取](../../integrations/storage/sqlite/tests/loops/output.rs)重复 30 轮通过。实测最后一条事件撤销原始回答权限时曾错误返回解码文本，已修复首次交付与恢复读取的双重检查，保留回归用例。
- `cargo test --locked -p toma-storage-sqlite --test loops` 的 26 项通过。`bash scripts/check.sh` 本地 210 项测试、十四个离线示例、CLI、文档与静态检查通过。[示例](../../examples/resumable-loop/README.md)在四步额度用完后重开并读取修订号 9。读取可以重复成功，业务系统仍需按请求标识去重。

## 2026-12-24 · 循环内写入申请与审批

- [12e832c 的推送检查](https://github.com/kyf/toma/actions/runs/51485427086)通过。新增 [LoopApproval](../../crates/toma-runtime/src/instance/resumable/approval.rs)。宿主显式绑定强类型工具和稳定操作 ID，原模型调用 ID 保留在历史。校验参数无损往返、两个 ID 对应的策略、模板、工具版本、时限与授权。审批由 WriteRun 处理，写入子状态与父检查点使用同一事务。格式 3 需要升级读写方。
- [审批测试](../../integrations/storage/sqlite/tests/loops/approval.rs)覆盖未声明工具、撤权、取消、拒绝、批准、撤回、同修订号快照替换和损坏数据。独立连接争用提交再给出相反审批决定，重复 50 轮，每轮各只有一次成功，重开验证结果。业务写入与凭证查询次数均为零。
- `cargo test --locked -p toma-storage-sqlite --test loops` 的 32 项通过。`bash scripts/check.sh` 本地 216 项测试、十四个离线示例、CLI、文档和静态检查通过。当前 WaitingWrite 限于审批流程，批准也不分派写入。不得用独立写入通道补交同一操作。

## 2026-12-24 · 循环内独占写入与凭证核对

- [0b2c1ab 的推送检查](https://github.com/kyf/toma/actions/runs/51486338094)通过。新增 `LoopApproval::resume`。受信宿主显式请求执行，只有拿到确切预留回执的调用者才可写入。嵌套写入使用格式 4 保存 Reconciling 和 Completed，凭证仅供宿主核查。结果不明的动作只查凭证。
- [七项测试](../../integrations/storage/sqlite/tests/loops/approval/dispatch.rs)重复 40 轮通过。覆盖双连接独占、提交后撤权或取消、回执丢失或替换、过期、缺少审计映射和凭证异常。子进程在取得资格后、模拟业务写入后、凭证提交后分别退出，父进程每次重开均为零次写入。
- `cargo test --locked -p toma-storage-sqlite --test loops` 的 39 项通过。`bash scripts/check.sh` 本地 223 项测试、十四个离线示例、CLI、文档和静态检查通过。业务系统仍需自行去重和鉴权。父任务到期后不自动延长核对窗口。

## 2026-12-24 · 受权回传写入状态并继续执行

- [2bead29 的推送检查](https://github.com/kyf/toma/actions/runs/51487946652)通过。新增 `LoopApproval::share_status`。宿主同意后只回传固定终态，关联原模型调用 ID。每次写入保留受信审批记录，拒绝同工具在一次运行中复用业务操作 ID。原始凭证不会追加到模型历史。披露后使用格式 5，后续中断核对终结按最小保留规则清理明细。
- [六项状态回传测试](../../integrations/storage/sqlite/tests/loops/approval/share.rs)重复 40 轮通过，覆盖双连接争用、重开、未确认写入、撤权、审计、操作 ID 复用和损坏记录。新增[离线跟进单](../../examples/approved-loop/README.md)，审批后重开数据库，四个动作步骤、父修订号 12 完成交付。
- `cargo test --locked -p toma-storage-sqlite --test loops` 的 45 项通过。`bash scripts/check.sh` 本地 229 项测试、十五个离线示例、CLI、文档与静态检查通过。业务系统仍要独立鉴权和去重，生产联调未验收。

## 2026-12-26 · 本机跨进程事件唤醒

- [f734b7f 的推送检查](https://github.com/kyf/toma/actions/runs/51488923324)通过。新增可选 [toma-local](../../integrations/communication/local/README.md)。发送端只在入队成功后尝试写入一个字节。消费者复用原有受权分页和原子领取。提示失败仍返回已提交的实例状态。
- 修复工作区 Clippy 检出的弃用接口，改用 Tokio 管道接收器。离线用例在从未打开的 FIFO 上验证无读者，排除并行子进程可能短暂继承描述符的干扰。[七项测试](../../integrations/communication/local/tests/wake.rs)在 1、3、5、7 个测试线程间轮换，共 100 轮通过，覆盖子进程、重复提示、跨作用域、背压、离线恢复、非法端点及双连接争用。
- Linux 上 `cargo test --locked -p toma-local --test wake` 与 `bash scripts/check.sh` 通过。工作区 236 项测试、十五个离线示例、CLI、静态检查与文档通过。依赖宿主隔离本机 FIFO，不提供跨主机传输或可靠消息投递。

## 2026-12-26 · 独立 SQLite 审计归档与到期清理

- [5d22eb8 的推送检查](https://github.com/kyf/toma/actions/runs/51864006900)通过。新增 [SqliteAuditArchive](../../integrations/storage/sqlite/src/audit.rs)，建表时拒绝混用业务快照库。每次读写核对完整审计代号与保留期限，按序追加、分页读取。显式清理保留最小运行键，防止迟到重试恢复已删除记录。
- [八项专项测试](../../integrations/storage/sqlite/tests/audit.rs)在 1、3、5、7 个测试线程间轮换 100 轮通过，覆盖双连接、身份与期限替换、损坏记录、页边界、到期竞争和失败回滚。[真实回调示例](../../examples/audit-archive/README.md)在本地临时库重开后确认终态，到期清理后剩余 0 条。
- `cargo test --locked -p toma-storage-sqlite --test audit` 和 `bash scripts/check.sh` 通过。工作区 244 项测试、十六个离线示例、CLI、文档和静态检查通过。宿主负责可靠收集、独立授权与触发清理。未提供物理擦除或防篡改。

## 2026-12-26 · 持久模型用量核对

- [f31d901 的推送检查](https://github.com/kyf/toma/actions/runs/51864671945)通过。新增 ModelUsage 和 BudgetState::reconcile。宿主核实后按原预留绑定和费率入账。Token 与费用分开补扣，超出余额后保留证据并拒绝新预留。重复核对不重复扣减或授予调用资格。首次核对写入格式 2，需先升级读写方。
- [八项专项测试](../../integrations/storage/sqlite/tests/budgets/usage.rs)轮换 1、3、5、7 个测试线程共 100 轮通过。覆盖跨作用域拒绝、过量与零用量、双连接争用、重开、损坏检查和事务失败。[工单示例](../../examples/model-budget/README.md)模拟实际 8 个 Token 和 28 个费用单位，余额用尽后确认超额。
- `cargo test --locked -p toma-storage-sqlite --test budgets` 的 16 项通过。`bash scripts/check.sh` 本地 252 项测试、十六个离线示例、CLI、文档和静态检查通过。仅核对宿主确认的数字用量，不自动采集供应商账单或退还额度。

## 2026-12-26 · Linux 同机跨进程租户名额

- [45e50a9 的推送检查](https://github.com/kyf/toma/actions/runs/51865241637)通过。InstancePool 可安装受信的 InstanceQuota。[Linux 本机适配器](../../integrations/communication/local/README.md)用私有文件的排他锁限制同租户各进程持有的实例总数。原模板授权和池内上限继续生效。仅面向使用同一组固定文件的协作进程。
- [八项配额测试](../../integrations/communication/local/tests/quota.rs)轮换 1、3、5、7 个测试线程共 100 轮通过。12 个池竞争 3 个名额，验证父子实例和不同租户、局部拒绝、撤权、无效路径、满额不领取。子进程在模型分派中退出后，其他任务取得名额，旧收件仍为修订号 3 的 Processing，未自动重放。
- `cargo test --locked -p toma-local` 的 15 项与 `bash scripts/check.sh` 通过。Linux 本地工作区 260 项测试、十六个离线示例、CLI、文档和静态检查通过。未验证跨主机配额。当前环境无本地 PostgreSQL 服务端工具，PostgreSQL 契约仍待验证。

## 2026-12-26 · 权限感知的课程知识检索

- [425f674 的推送检查](https://github.com/kyf/toma/actions/runs/51865718297)通过。[KnowledgeBase](../../crates/toma-knowledge/src/lib.rs)先按完整作用域、用途和当前资源权限过滤，再按词项匹配排序。原文按完整片段计入字节预算，本次 Retrieval 只接受已选入的来源、版本和片段名。读取与交付复核全部候选授权。
- [六项 SDK 测试](../../crates/toma/tests/knowledge.rs)验证跨作用域、用途和版本隔离、撤权、UTF-8 预算、同分排序以及结构化引用拒绝。[教育助手](../../examples/lesson-evidence/README.md)用强类型工具取得授权课程，离线模型选出 physics/v2/water，宿主输出对应原文。
- `cargo test --locked -p toma --test knowledge`、`cargo run --locked -p toma --example lesson-evidence` 和 `bash scripts/check.sh` 通过。工作区 266 项测试、十七个离线示例、CLI、文档和静态检查通过。当前为有界内存词项检索，不验证自由文本事实或接入外部索引。

## 2026-12-26 · 经审核的事实记忆与删除

- [22cf0e0 的推送检查](https://github.com/kyf/toma/actions/runs/51866248330)通过。[MemoryBank](../../crates/toma-memory/src/lib.rs)按作用域、用途与名称隔离，宿主分别审核读取、披露、保存及删除。内存与 SQLite 共用修订检查。过期不再展示，显式删除清除当前记录中的来源和正文，保留键和修订号以拒绝旧请求。
- [八项专项测试](../../integrations/storage/sqlite/tests/facts.rs)轮换 1、3、5、7 个测试线程共 100 轮通过，覆盖双连接纠正与删除、等待中撤权、时钟故障、过期边界、损坏记录及跨作用域隔离。[课程记忆示例](../../examples/lesson-memory/README.md)两次重开，修订号 2 完成纠正、3 完成删除，迟到请求被拒绝。
- `cargo test --locked -p toma-storage-sqlite --test facts`、`cargo run --locked -p toma-storage-sqlite --example lesson-memory` 和 `bash scripts/check.sh` 通过。本地工作区 274 项测试、十八个离线示例、CLI、静态检查和文档通过。仅显式读写事实，不自动把记忆加入模型或清理备份。

## 2026-12-26 · 带来源的知识与记忆输入

- [441098a 的推送检查](https://github.com/kyf/toma/actions/runs/51866785864)通过。EvidenceRequest 先保留问题，再按紧凑 JSON 的实际字节数选择完整知识和事实。PreparedEvidence 在输入与交付前重新检查当前授权、已选事实的修订与有效期，拒绝引用被裁掉的片段。
- [六项 SDK 测试](../../crates/toma/tests/evidence.rs)覆盖精确字节边界、多字节与转义、过期、撤权、同文修订、重复键、跨作用域与原 Runtime 预算。[课程记忆示例](../../examples/lesson-memory/README.md)验证删除后原答案所依赖的引用不能通过复核。
- `cargo test --locked -p toma --test evidence`、`cargo run --locked -p toma-storage-sqlite --example lesson-memory` 和 `bash scripts/check.sh` 通过。工作区 280 项测试、十八个离线示例、CLI、文档与静态检查通过。多键读取不提供跨记录事务，不能撤回已发送的内容。

## 2026-12-26 · 受审的 Skill 文本引用

- [5c7bac4 的推送检查](https://github.com/kyf/toma/actions/runs/51867265968)通过。[SkillReference](../../crates/toma/src/skill_reference.rs)按宿主指定的版本与代号读取 references 内的有界文本。登记前核对内容和受众，披露时复用知识权限与引用检查。参考资料不会自动添加系统指令、工具或脚本。
- [五项 SDK 测试](../../crates/toma/tests/skill_reference.rs)覆盖文件与路径边界、版本替换、审批拒绝、跨作用域、撤权和未经授权的工具请求。[技能示例](../../examples/skill-agent/main.rs)验证模型输入带引用，系统指令不包含资料正文，工具列表为空。
- `cargo test --locked -p toma --test skill_reference`、`cargo run --locked -p toma --example skill-agent` 和 `bash scripts/check.sh` 通过。工作区 285 项测试、十八个离线示例、CLI、文档与静态检查通过。依赖宿主保护只读目录、核实版本与信任来源。

## 2026-12-26 · MCP Server 显式导出与进程内往返

- [dec2a53 的推送检查](https://github.com/kyf/toma/actions/runs/51867652086)通过。新增[嵌入式 MCP Server](../../integrations/tools/mcp/src/server.rs) 的 tools/list、tools/call 子集。只公开宿主选择的 Agent 别名和说明，调用绑定受信身份，复用 Runtime 策略与输出校验。撤权后不交付结果。显式含 write_tools 的定义不接受导出。
- [六项服务端测试](../../integrations/tools/mcp/tests/server.rs)覆盖作用域替换、发现后撤权、交付前撤权、参数与版本错误、限额、策略失败、超长结果及脱敏。[离线示例](../../examples/mcp-agent/README.md)已从手写响应改为 Client 和 Server 往返，实际返回 pong。
- `cargo test --locked -p toma-mcp` 的 28 项测试、`cargo run --locked -p toma-mcp --example mcp-agent` 和 `bash scripts/check.sh` 通过。工作区 291 项测试、十八个离线示例、CLI、静态检查与文档通过。当前只验证本仓库的进程内协议子集，未开放外部监听或部署通用 Server。

## 2026-12-26 · 嵌入式固定工作流

- [e5684fb 的推送检查](https://github.com/kyf/toma/actions/runs/51868119326)通过。新增 [Workflow](../../crates/toma-workflow/src/lib.rs) 策略，包含顺序执行、布尔分支与汇合后的必经步骤。模型只能给出节点结果，不能指定下一个工具、提前结束流程或通过流式预览交付中间文本。工具调用、取消、预算与最终交付仍由 Runtime 控制。
- [11 项专项测试](../../crates/toma/tests/workflow.rs)连续执行 100 轮通过，包含伪造关联、跳步请求、权限回收、隔离不匹配、只写工具、预览、并发复用、步骤及上下文限制。用 `cargo test --locked -p toma --test workflow` 复验。[订单分流示例](../../examples/fixed-workflow/README.md)在两条分支分别用四步返回复核与常规处理建议，没有写入。
- `cargo run --locked -p toma --example fixed-workflow` 和 `bash scripts/check.sh` 通过。工作区 302 项测试、十九个离线示例、CLI、静态检查及文档通过。首版为 Rust SDK 内存策略，每条路径至多一个模型节点。持久化、流程内审批和中断恢复尚未支持。

## 2026-12-26 · 固定地址的只读 HTTP 工具

- [35161c6 的推送检查](https://github.com/kyf/toma/actions/runs/51918582716)通过。新增可选 [toma-http](../../integrations/tools/http/README.md)，按记录授权后向宿主指定的 HTTPS 接口查询。只允许单一 id 参数，拒绝跳转、错误类型和过大响应。宿主检查记录归属并明确筛选交付字段，交付前重新检查权限。
- [11 项离线测试](../../integrations/tools/http/tests/lookup.rs)连续 40 轮通过。覆盖参数、租户与身份、固定请求、跨块 UTF-8、分块超限、断流、撤权、响应关联、超时、错误脱敏及写入与隔离边界。[示例](../../examples/http-lookup/README.md)只向有权主体返回订单状态。
- `cargo test --locked -p toma-http`、`cargo run --locked -p toma-http --example http-lookup` 与 `bash scripts/check.sh` 通过。工作区 313 项测试、二十个离线示例、CLI、静态检查及文档通过。验证使用内存传输，真实 TLS 和业务服务未联调。宿主须确认端点的只读语义和网络范围。

## 2026-12-26 · 固定 Workflow 的模板版本与恢复

- [3ebb501 的推送检查](https://github.com/kyf/toma/actions/runs/51919738034)通过。[AgentTemplate](../../crates/toma-runtime/src/instance/template.rs) 通过 with_workflow 显式绑定受信流程，核对所有分支的工具权限。格式 2 保存完整计划，恢复时由宿主提供期望流程，重新编码逐字节比对后才验收定义、子模板和当前权限。保留格式 1 与普通自定义策略的原行为。
- [六项工作流模板测试](../../integrations/storage/sqlite/tests/templates/workflow.rs)连续 30 轮通过。覆盖内存与 SQLite、分支变更、错误版本、超限、损坏、只写工具、重开后重新授权，以及误用 ToolLoop 检查点的拒绝。[工单示例](../../examples/pinned-workflow/README.md)重开 SQLite 后按原计划处理排队事件，消耗全部三个动作步骤。
- `cargo test --locked -p toma-storage-sqlite --test templates` 的 13 项、`cargo run --locked -p toma-storage-sqlite --example pinned-workflow` 与 `bash scripts/check.sh` 通过。工作区 319 项测试、二十一个离线示例、CLI、静态检查及文档通过。这里只恢复模板与轮次间状态，不能恢复执行到一半的工作流。

## 2026-12-26 · 只读固定流程逐动作恢复

- [630235b 的推送检查](https://github.com/kyf/toma/actions/runs/51920345941)通过。新增[独立检查点协议](../architecture/workflow.md)，在内存与 SQLite 比较完整旧快照并先领取再分派。工具调用及结果占一个动作，重启按原计划核对分支、参数、权限、预算和沙盒绑定。已完成的结果经当前策略和输出契约验收后可重新交付。保留 ToolLoop 原有格式。
- [17 项专项测试](../../integrations/storage/sqlite/tests/workflows.rs)在 1、3、5、7 个测试线程间轮换，连续 30 轮通过。双连接争用只调用一次。四处子进程退出覆盖创建、工具完成但未提交、结果已提交和交付前中断。补测发现复核时相同前缀不能证明整份计划一致，已改为核对原绑定的完整模板。未知结果只能核对后终结，不能自动重放。
- `cargo test --locked -p toma-storage-sqlite --test workflows`、[重启示例](../../examples/resumable-workflow/README.md)和 `bash scripts/check.sh` 通过。工作区 336 项测试、二十二个离线示例、CLI、静态检查与文档通过。此增量只接收只读模板，未增加写入权限。

## 2026-12-26 · 固定流程的交付前审批

- [a5185f5 的推送检查](https://github.com/kyf/toma/actions/runs/51923205712)通过。[审批节点](../architecture/workflow.md)限于固定流程的最外层末尾。校验完成后只保存候选值，进入 WaitingApproval。宿主针对原快照提交同租户审核人的决定，拒绝后禁止交付，批准后仍需在有效期内重新验权读取。[教学反馈示例](../../examples/reviewed-workflow/README.md)重开 SQLite 后审核并读取结果，无需再生成。
- `advance_workflow` 现在返回带 phase 的 WorkflowReport。使用显式返回类型的调用方需同步调整。等待审批与决定使用格式 2，普通流程保持格式 1。增加 OutputReviewRequested 元数据审计事件。普通 run 和 Session 拒绝缺少持久检查点的审批流程。
- `cargo test --locked -p toma --test workflow` 的 13 项和 `cargo test --locked -p toma-storage-sqlite --test workflows` 的 24 项通过。后者轮换线程数连续 30 轮通过，包含[审核与交付测试](../../integrations/storage/sqlite/tests/workflows/approval.rs)，覆盖分支汇合、空值、并发决定、撤权、过期、候选替换、回执丢失和脱敏审计。`bash scripts/check.sh` 通过，工作区 345 项测试、二十三个离线示例、CLI、静态检查及文档均通过。当前审批只涉及交付，不授予业务写入权限。

## 2026-12-27 · 固定工作流写入与凭证核对

- [48f897a 的推送检查](https://github.com/kyf/toma/actions/runs/51924054516)通过。[固定流程写入](../architecture/workflow.md)显式绑定工具、版本与强类型参数，和 ToolLoop 共用 WriteRun 审批、独占执行及查证逻辑。审核与执行分离，普通动作不能分派写工具。回传只允许归档后生成的状态对象，可按 completed 选择分支。写入审批与交付审批独立。
- [写入用例](../../integrations/storage/sqlite/tests/workflows/writes.rs)覆盖多节点、参数漂移、权限变化、重复操作、拒绝、撤回、脱敏及终结。双连接竞争仅成功一次。[子进程退出和丢失回执](../../integrations/storage/sqlite/tests/workflows/writes/recovery.rs)验证批准后、独立业务记录已落盘和凭证已保存后的重启。36 项工作流测试轮换 1、3、5、7 个线程连续通过 30 轮。
- `cargo test --locked -p toma-storage-sqlite --test workflows`、[跟进单示例](../../examples/write-workflow/README.md)及 `bash scripts/check.sh` 通过。工作区 357 项测试、24 个离线示例、CLI、静态检查及文档通过。新增 Write 动作与检查点格式 3，旧读写方需要升级。业务端幂等和凭证使用本地替身验证。

## 2026-12-27 · 三领域离线评估基线

- [7857cf5 的推送检查](https://github.com/kyf/toma/actions/runs/51972447452)通过。SDK 新增 [toma::eval](../../crates/toma-eval/src/lib.rs)，按数据集版本和样本 ID 比较业务断言，独立标出退步、改善、越权成功和重复写入。未采集的模型消耗保持未知。
- [六个离线样本](../../examples/domain-eval/README.md)覆盖审批与越权拒绝、当前及过期引用、无导入的 WASM 交付与 fuel 超限。二进制独立运行 20 轮，每轮 6 项通过，9 个步骤，越权成功和重复写入均为 0。耗时单独记录，仅作本机观察。
- `cargo test --locked -p toma-eval` 的 5 项、`cargo run --locked -p toma-wasmtime --example domain-eval` 与 `bash scripts/check.sh` 通过。工作区 362 项测试、25 个离线示例、CLI、静态检查和文档通过。尚未使用真实业务数据、付费模型和文件工作区。

## 2026-12-27 · 管理实例与本地 Team

- [8478dfa 的推送检查](https://github.com/kyf/toma/actions/runs/51973305039)通过。管理实例通过 [into_team](../../crates/toma-runtime/src/instance/team.rs) 绑定一个有界任务表。运行时使用原模板和父子授权执行，按任务 ID 关联结果。验收、取消、过期与中断不会释放原 ID，退出后回收并发名额。
- [11 项 Team 测试](../../crates/toma/tests/team.rs)单独通过，再以 1、3、5、7 个测试线程轮换运行 30 轮。双线程同时委派只调用一次模型，覆盖父子取消、撤权、超时、迟到回调、跨租户拒绝与已预留额度不重复消费。
- [双成员汇总](../../examples/team-delegation/README.md)和 `bash scripts/check.sh` 通过。工作区 373 项测试、26 个示例、CLI、静态检查和文档通过。团队账本只在进程内有效，不提供跨进程幂等。

## 2026-12-27 · 本地会话移交和主题订阅

- [dc94718 的推送检查](https://github.com/kyf/toma/actions/runs/51974136987)通过。新增[双向确认与状态通知](../../examples/session-handoff/README.md)。会话独占轮次、授权复核、提议有效期和身份绑定阻止并发接管或迟到确认。主题按动作授权，接收时核对订阅者、发布者和时限。
- `cargo test --locked -p toma-communication` 的 18 项通过。新增 10 项按 1、3、5、7 个测试线程轮换运行 50 轮通过，覆盖确认竞争、撤回、同名重绑、慢订阅者落后、退订与排队期间撤权。
- `bash scripts/check.sh` 通过。工作区 383 项测试、27 个离线示例、CLI、静态检查和文档通过。当前只移交会话处理权，不复制历史。主题通知不持久化。

## 2026-12-27 · Server HTTP 处理器与 Embedded 对照

- [5d577df 的推送检查](https://github.com/kyf/toma/actions/runs/51974837703)通过。新增 [toma-server](../../apps/toma-server/README.md)。宿主解析身份，显式导出固定版本的别名。请求与 Embedded 共用实例池，逐动作复核请求授权，交付前重新检查模板和当前身份。
- [10 项 HTTP 测试](../../apps/toma-server/tests/http.rs)单独通过，再以 1、3、5、7 个线程轮换运行 30 轮。两入口输出、步骤、拒绝规则及脱敏事件一致。覆盖伪造身份、撤权、分帧长度、请求体超时、超大响应、配额竞争和归还配额时撤权。
- [HTTP 离线示例](../../examples/http-server/README.md)和 `bash scripts/check.sh` 通过。工作区 393 项测试、28 个示例、CLI、静态检查和文档通过。验证范围是宿主挂载处理器，未启动网络监听、接入真实身份源或部署服务。

## 2026-12-27 · 编程助手的版本化补丁与独立审查

- [3d9973d 的推送检查](https://github.com/kyf/toma/actions/runs/51975439732)通过。新增[受权临时工作区](../../integrations/storage/temporary/README.md)，文件后端不接收用户路径。审查和交付分别检查引用、权限、版本及内容摘要。拒绝和审批均绑定当前版本。
- [12 项专项测试](../../integrations/storage/temporary/tests/workspace.rs)通过，轮换线程数运行 50 轮通过。覆盖修改时竞争、同时确认、审查中换版与取消、独立主体、摘要不一致、同名跨工作区、越权和文件句柄释放。
- [编程助手](../../examples/coding-agent/README.md)与 `bash scripts/check.sh` 通过。工作区 405 项测试、29 个离线示例、CLI、静态检查和文档通过。样本使用独立的离线模型实例，未执行生成代码。未接入通用容器或真实业务服务。

## 2026-12-27 · 可选纯文本模型

- [8b9c8e6 的推送检查](https://github.com/kyf/toma/actions/runs/51976552981)通过。[纯文本适配器](../../integrations/providers/text/README.md)支持 Ollama、Anthropic 和 Gemini。使用固定目标、显式输出上限，拒绝不能无损转换的工具历史、混合内容和未正常结束的回复。
- 本地 `cargo test --offline -p toma-text-transport -p toma-ollama -p toma-anthropic -p toma-gemini` 通过 9 项。完整工作区以该版本的 GitHub CI 为准。没有发送模型请求或验证真实账单。

## 2026-12-27 · 同机跨进程委派与额度结算

- [e404999 的推送检查](https://github.com/kyf/toma/actions/runs/52041442117)通过 414 项测试。新增 [StoredTeam 示例](../../examples/stored-team/README.md)。任务领取、步骤、模型预留和宿主账单核对由同一个预算账户串行处理。任务关闭保留消耗和 ID。验收成功后不保存输入或结果正文。
- [13 项专项测试](../../integrations/storage/sqlite/tests/teams.rs)轮换线程数运行 30 轮通过。验证进程退出、两个进程竞争同一 ID、跨连接取消、迟到回复、隔离、提交后回执丢失、损坏拒绝和满额后的账单核对。原本地团队 11 项和预算 16 项测试通过。
- 本地 `bash scripts/check.sh` 通过 427 项测试、30 个离线示例、CLI、格式、Clippy、Rustdoc 与链接检查。仅验收可信宿主共用同一 SQLite 文件的任务结算。中断后由宿主核对，不自动接管或重放。

## 2026-12-27 · Unix 进程间邮箱与共用协议测试

- [6bf9e9a 的推送检查](https://github.com/kyf/toma/actions/runs/52044430621)通过 427 项测试。[Unix 邮箱](../../examples/unix-mailbox/README.md)沿用宿主的 LocalRouter 和原始回复凭证，每条认证连接只绑定一个邮箱，收件、发件、回复分别验权。
- [9 项专项测试](../../integrations/communication/local/tests/mailbox.rs)轮换线程数运行 20 轮通过。进程内和双进程共用请求与回复测试。另测过期、主动放弃、跨租户同名邮箱、地址重绑、撤权、取消等待、原始伪造帧与重复回复。测试与示例由宿主传递已连接的套接字，不需要监听地址。
- 本地 Linux `bash scripts/check.sh` 通过 436 项测试、31 个离线示例、CLI、格式、Clippy、Rustdoc 与链接检查。Unix 连接本身不承担离线重投。跨主机访问和外部身份认证未验收。

## 2026-12-27 · 长期实例持久发件与离线重投

- [fbf719a 的推送检查](https://github.com/kyf/toma/actions/runs/52045011093)通过 436 项测试。新增[持久发件箱](../../examples/event-outbox/README.md)。内存与 SQLite 共用状态转换。重启可按作用域分页发现待发 ID。转入实例收件槽与记录发件回执同事务提交。
- [10 项发件专项测试](../../integrations/storage/sqlite/tests/instances/outbox.rs)轮换线程数运行 30 轮通过，实例测试合计 43 项通过。验证双连接争用、入队后进程退出、回执写入失败回滚、过期、撤回、分页扫描、重复 ID、作用域和事务内撤权。
- 本地 Linux `bash scripts/check.sh` 通过 446 项测试、32 个离线示例、CLI、格式、Clippy、Rustdoc 与链接检查。范围为同一存储中的已登记实例。没有跨库原子提交、跨机消息代理或自动重发未知的外部操作。

## 2026-12-27 · HTTP 单次写入恢复

- [6d65b6b 的推送检查](https://github.com/kyf/toma/actions/runs/52045994899)通过 446 项测试。[销售助手 HTTP 示例](../../examples/http-write-recovery/README.md)从已认证的主体、导出别名和操作代号解析固定 RunKey，沿用实例池、写入授权和原有审批，响应仅含阶段。
- [8 项恢复测试](../../apps/toma-server/tests/writes.rs)轮换线程数运行 30 轮通过。对审批后、预留后和 CRM 提交后退出的三种情况分别恢复三次，跟进单数为 1、0、1。写入结果未知时仅查凭证。另测作用域变更、凭据失效、操作映射改变、错误回执、竞争和名额回收。
- 本地 Linux `bash scripts/check.sh` 通过 454 项测试、33 个离线示例、CLI、格式、Clippy、Rustdoc 与链接检查。验证直接调用 HTTP 处理器，没有暴露端口、接入真实 CRM 或启动外部服务。

## 2026-12-27 · HTTP 调用追踪与宿主接入

- [39f5978 的推送检查](https://github.com/kyf/toma/actions/runs/52074601171)通过 454 项测试。[双处理器示例](../../examples/http-trace/README.md)通过强类型工具向受权目标传递调用标识。两个服务独立认证，使用相同追踪 ID、不同 span 和运行 ID。[宿主接入说明](../../apps/toma-server/hosting.md)记录装配、传输边界、复验与停用方式。
- [7 项追踪测试](../../apps/toma-server/tests/trace.rs)运行 40 轮通过。覆盖并发隔离、嵌套处理器、脱离当前任务、取消、异常标识、作用域和目标限制、撤权与错误脱敏。[恢复测试](../../apps/toma-server/tests/writes.rs)另验证单次写入恢复只返回阶段，追踪扩展不伪造模型运行 ID。
- 本地 Linux `bash scripts/check.sh` 通过 462 项测试、34 个离线示例、CLI、格式、Clippy、Rustdoc 与链接检查。默认关闭追踪。仅验证进程内挂载和显式传递请求头，未启动监听器或外部遥测服务。

## 2026-12-27 · HTTP/1.1 连接和回环监听

- [ecc7c60 的主线检查](https://github.com/kyf/toma/actions/runs/52075410211)通过 462 项测试。[首轮连接检查](https://github.com/kyf/toma/actions/runs/52075907077)在 GitHub Linux 运行 `bash scripts/check.sh`，通过 468 项测试、35 个示例、CLI、格式、Clippy、Rustdoc 和文档链接检查。开发机离线缓存缺少 httpdate，本增量的编译、运行与网络验证以 [PR #2](https://github.com/kyf/toma/pull/2) 的 CI 为准。
- [连接测试](../../integrations/communication/http1/tests/transport.rs)验证报文目标、头部上限、冲突长度、不支持的编码、单次请求、时限、取消及名额回收。[写入恢复](../../apps/toma-server/tests/writes.rs)用双向字节流验证未挂载、无效凭据、连续两次恢复，跟进单数依次为 0、0、1、1。
- [回环示例](../../examples/http-loopback/README.md)在临时端口通过 TCP 分别得到 401 和 200。首轮后增加在应答前触发停机的收尾断言和无效端口检查，连接适配器调整为宿主显式引入。没有对外部署或接入真实身份源。HTTP/1.1 仅支持单次定长请求，独立常驻进程、TLS 终止和 gRPC 未验收。

## 2026-12-27 · 独立本机 Echo 服务

- [HTTP/1.1 最终分支检查](https://github.com/kyf/toma/actions/runs/52076488274)通过 468 项测试和 35 个示例，包括停机收尾、无效端口和可选依赖调整。合入 d29837d 后逐文件核对 20 个变更文件。
- [本机服务进程](../../apps/toma-local-server/README.md)只加载一个宿主所选的 SDK 模板，凭据与作用域由私有标准输入提供。仅支持回环地址上的短期 Echo 运行，无工具、写入、付费服务、外部身份源或公网监听。
- [子进程验收](../../apps/toma-local-server/tests/process.rs)包括拒绝无效模板和授权、就绪、401、403、400、404、200、关闭管道和主动停止。[Python 宿主](../../examples/local-server/README.md)运行同一程序并检查完整应答。开发机通过格式、元数据、测试代码类型与链接检查。因离线缓存缺少 httpdate，运行结果以对应 PR 的 `bash scripts/check.sh` 记录为准。

## 2026-12-27 · 本机多模板注册和授权

- [6537211 的推送检查](https://github.com/kyf/toma/actions/runs/52077590968)通过 472 项测试。新增 [--registry 启动方式](../../apps/toma-local-server/README.md)。单模板保持原命令和授权协议。多模板按宿主清单绑定固定名称、版本与别名，所有条目完成注册后才开放回环端口。
- [8 项注册表测试](../../apps/toma-local-server/src/registry_tests.rs)在本地使用缓存的 Rust 依赖编译，Clippy 通过，轮换线程数运行 30 轮通过。覆盖同名多版本、重复作用域与凭据拒绝、跨目录访问、租户配额共享与回收。未授权别名不进入运行时。另增[子进程验收](../../apps/toma-local-server/tests/process.rs)和[双租户 Python 示例](../../examples/local-server/README.md)。
- 本地缺少 httpdate 离线依赖，子进程及完整工作区运行以本次 GitHub CI 为准。只支持本机 Echo，域内权限配置随进程启动固定。未部署外部服务。

## 2026-12-27 · 可挂载的 gRPC 单次运行

- [e365e45 的推送检查](https://github.com/kyf/toma/actions/runs/52091836017)通过 482 项测试，双租户示例的三次授权和一次拒绝均符合预期。[gRPC 契约](../../integrations/communication/grpc/proto/toma/v1/agent.proto)定义 RunRequest 和 RunResponse。适配器将单次运行交给同一个 Server，不注册额外模型或放宽权限。
- [首次分支检查](https://github.com/kyf/toma/actions/runs/52092089579)通过 490 项测试。8 项新增测试覆盖实际 HTTP/2 客户端与服务端在内存流上往返、响应尾部、授权前不读取正文、拒绝非法报文、取消、撤权和运行结果一致性。后续补充跨协议双向争用、长度与 JSON 转义膨胀检查及[示例](../../examples/grpc-agent/README.md)。
- 开发机离线缓存缺少 prost 等依赖，完整运行以 [PR #5](https://github.com/kyf/toma/pull/5) 的工作区检查为准。未启动外部服务，未做跨语言、独立网络入口、持久写入 RPC 或跨机邮箱验证。

## 2026-12-27 · MCP HTTP 服务端与现有客户端互通

- [gRPC 最终分支检查](https://github.com/kyf/toma/actions/runs/52107930189)和 [10e6fd3 的主线检查](https://github.com/kyf/toma/actions/runs/52108450642)均通过 492 项测试、36 个 Rust 示例、2 个 Python 场景、CLI、格式、Clippy、Rustdoc 及文档链接检查。双向争用和取消后名额回收均通过。
- [HTTP 处理器](../../integrations/tools/mcp/src/endpoint.rs)复用已导出的目录和策略。短期运行增加按请求检查的 Runtime::run_authorized。传输检查版本、方法、工具名、重复字段、凭据、作用域、消息上限和时限。限本仓库固定版本及单条 JSON 响应。
- 本地在离线可解析的工作区子集运行 toma-mcp 的 40 项测试及 [mcp-http 示例](../../examples/mcp-http/README.md)，验证一项可见、正常返回工单、另一租户零项可见、撤权后拒绝。toma-mcp 和 toma-runtime 的全部目标通过 Clippy。完整工作区缺少 prost、httpdate 缓存，[HTTP/1.1 内存连接](../../integrations/communication/http1/tests/mcp.rs)和完整检查以对应提交的 GitHub CI 为准。未联调外部 MCP、真实 TLS 或隔离进程。

## 2026-12-27 · gRPC 跨语言回环验证

- [MCP HTTP 分支检查](https://github.com/kyf/toma/actions/runs/52109466186)通过 505 项测试、37 个 Rust 示例、2 个 Python 场景、CLI、格式、Clippy、Rustdoc 和文档链接检查。确认实际 HTTP/1.1 内存双向流上的拒绝、发现和调用。另在本地轮换线程数执行 20 轮 MCP 入口测试，每轮 11 项通过。
- [Node.js 客户端](../../examples/grpc-interop/run.mjs)独立处理两个 Protobuf 消息，校验多字节文本、步骤、状态尾部、错误正文、流取消和名额回收。[Rust 宿主](../../examples/grpc-interop/main.rs)仅提供回环单连接 Echo。开发机通过固定字节向量和临时 Node.js HTTP/2 测试对端检查。因离线依赖不全，跨语言运行以 GitHub CI 中的 grpc-node 输出为准。没有对外部署或引入 npm 包，未验收第三方 SDK 或 TLS。

## 2026-12-27 · 恢复时验证写入空间与公共存储契约

- [MCP 主线检查](https://github.com/kyf/toma/actions/runs/52110056918)与 [Node.js 分支检查](https://github.com/kyf/toma/actions/runs/52110225043)均通过 505 项测试、37 个 Rust 示例和两个 Python 场景。后者在真实 HTTP/2 回环连接上完成 Rust 与 Node.js 通信。取消占用名额的流后，无效凭据探针从 8 恢复至 16，下一次合法调用成功并返回两步。
- [边界测试](../../crates/toma-storage/tests/write_limits.rs)先复现首条提交少预留一字节时仍可恢复的问题。修复后，初始提交恰好预留 4 KiB 能通过审批、独占写入和完成，四个阶段均拒绝还原超限提交。格式保持 v1，不改写异常数据。
- 将 [RunStore 公共验收](../../tests/compatibility/README.md)移至独立目录，内存与 SQLite 各自执行，新增失败提交、非法审批、无效回执和修订冲突的原子性检查。开发机离线工作区子集通过 7 项定向测试和对应 Clippy。工作区全量结果以 GitHub CI 为准。PostgreSQL 尚无实现或运行证据。

## 2026-12-27 · 跨后端收发契约与回执恢复

- [86fc330 的主线检查](https://github.com/kyf/toma/actions/runs/52111643843)通过 508 项测试。将[公共收发用例](../../tests/compatibility/mailbox.rs)用于内存双句柄和 SQLite 双连接。实际暂存、投递成功后模拟丢失响应，验证旧消息重试不会影响下一条消息。另测正文转义后超限的整体回滚、作用域隔离和撤权。
- 先复现两处错误。SQLite 重投已入队消息仍执行更新，触发写入故障后无法返回已有回执。另一个案例中，第 4 次修订入队的事件接受了不可能的第 2 次修订回执。现在重投仍在锁内验证权限，发件修订未变时不更新记录。按收件顺序核对已知回执与直接唤醒的组合，异常时保留原数据。
- 开发机离线可解析的子集通过 55 项测试，其中入队顺序 2 项、内存消息 6 项、SQLite 实例测试组 47 项。轮换线程数另跑 10 轮均通过，相关 Clippy 和 [event-outbox](../../examples/event-outbox/README.md) 示例通过。完整工作区离线缓存缺少 prost 等依赖，最终结果以对应提交的 GitHub CI 为准。未运行 PostgreSQL。

## 2026-12-28 · 长期实例恢复时复核容量

- [收发契约分支检查](https://github.com/kyf/toma/actions/runs/52115827539)通过 520 项测试、37 个 Rust 示例、两个 Python 场景、Node.js 回环互通与 CLI。合并提交为 [650acdc](https://github.com/kyf/toma/commit/650acdc8c8fb65e14552ecb1ceea23bb6d1d2daa)。
- [容量测试](../../crates/toma-storage/tests/instance_limits.rs)与 [SQLite 重开测试](../../integrations/storage/sqlite/tests/instances/inbox.rs)先复现写入会拒绝、恢复仍接收的超限快照。恢复时按紧凑 JSON 重新计量，分别为休眠、排队留出 64 和 256 字节。处理中按领取前的阶段和修订号核对，修订号从 9 变 10 时也能还原。原始输入仍受 1 MiB 限制，未改变快照格式。
- 本地离线子集通过 59 项测试，另按 1、4、2 条测试线程复跑三轮。少预留一字节时重开数据库会拒绝唤醒、领取、投递和关闭，模型调用次数为零，两张表保留原值。对应 Clippy、格式、文档检查及 sleeping-instance、event-outbox、event-batch 示例通过。全工作区本地缺少 prost 索引，完整检查以对应 GitHub CI 为准。

## 2026-12-28 · 分页发现与发件查询的授权边界

- [收发契约主线](https://github.com/kyf/toma/actions/runs/52207669156)通过 520 项测试，[容量恢复分支](https://github.com/kyf/toma/actions/runs/52208158634)通过 523 项测试。两次均运行 37 个 Rust 示例、两个 Python 场景、Node.js 回环 gRPC 和 CLI。
- [公共发现用例](../../tests/compatibility/discovery.rs)在内存和 SQLite 都复现了撤权后仍加载发件箱的行为。三次查询合计读取次数从 3 降至 0。运行时先查实例快照以核验模板，并在读取发件箱后再次验权。权限在读取期间被撤回时也不交付回执或发件箱错误。另一连接在两次读取之间投递成功时，最多再取一次实例快照核验回执。
- 两个句柄可接续收发分页，跨作用域游标被拒绝且不读取快照。SQLite 重开后，已撤权实例的损坏发件箱不会阻断下一页。恢复授权后读取异常记录返回 Storage。开发机离线子集通过 71 项测试，七项发现用例轮换线程数复跑 10 轮。相关 Clippy、格式、文档检查和 event-worker、event-outbox、event-batch 示例通过。本地完整检查仍缺少 prost，完整结果以 GitHub CI 为准。

## 2026-12-28 · 按页转交离线发件

- [容量恢复主线](https://github.com/kyf/toma/actions/runs/52208717823)通过 523 项测试，[授权分页分支](https://github.com/kyf/toma/actions/runs/52208958380)通过 529 项测试。两者均通过 37 个 Rust 示例、两个 Python 场景、Node.js 回环互通及 CLI。
- [SDK 示例](../../examples/event-outbox/main.rs)重开 SQLite 后使用 InstancePool::flush_batch，按宿主给出的作用域单页转交。每个实例最多转交一条，独立提交。收件槽已满不影响其他实例。取消会等当前转交结束，撤权后隐藏相应明细。没有新增后台任务、自动重试或数据库迁移。
- [跨后端测试](../../tests/compatibility/flush.rs)覆盖翻页、背压、撤权、提交后丢失回执和取消接续。[SQLite 测试](../../integrations/storage/sqlite/tests/instances/outbox.rs)让子进程在第一项提交后退出，重开后仅转交另外两项。损坏的当前页不触发任何写入。开发机重新编译离线子集通过 79 项测试，八项批量转交测试轮换线程数另跑 10 轮。相关 Clippy、SDK 与 Runtime 严格 Rustdoc、格式、文档检查及三个事件示例通过。完整工作区缺少本地 prost 缓存，以 GitHub CI 为准。

## 2026-12-28 · 批量转交与同机进程唤醒

- [发件查询主线](https://github.com/kyf/toma/actions/runs/52209440011)通过 529 项测试，[批量转交分支](https://github.com/kyf/toma/actions/runs/52209795482)通过 537 项测试。两次均验证 37 个 Rust 示例、两个 Python 场景、Node.js 回环互通和 CLI。
- [本机 Unix 适配器](../../integrations/communication/local/README.md)新增 UnixWakeSender::flush_batch。按发送端固定的作用域转交，报告和提示结果分别返回。一页内至少一条可见入队回执才尝试一次通知。满管道或无接收端不会撤销已经提交的收件。无定时任务、跨主机传输或自动重试。
- [双进程测试](../../integrations/communication/local/tests/wake/flush.rs)使用 SQLite 和真实 FIFO。两条入队只写一个字节，重复提示和两个消费者竞争后每个实例只提交一次问答。另一个子进程在两笔提交后未发送提示就退出，重启接收端逐页扫描后两项均完成。跨作用域游标、取消、收件槽占用、管道满及离线接收另有验证。
- Linux 本地离线子集通过 toma-local 的 27 项测试，其中 10 项唤醒测试换用不同线程数另跑 10 轮。Clippy、严格 Rustdoc、格式、文档检查和 unix-mailbox 示例通过。开发机完整工作区缺少 prost 缓存，完整验证以 GitHub CI 为准。

## 2026-12-28 · 并发邮箱请求和 Server 准入

- [此前主线](https://github.com/kyf/toma/actions/runs/52211227257)通过 540 项测试。新增[固定端点请求通道](../../crates/toma-communication/src/call.rs)，每次等待使用独立一次性通道。普通消息与并发倒序回复互不影响。地址重绑、重复回复、排队过期和放弃等待均有测试。
- [Server 邮箱入口](../../apps/toma-server/README.md)显式绑定完整作用域、别名、通道和授权函数。投递和交付都核对凭据与授权，复用正常调用的并发名额。等待中撤权阻止交付，不能撤销已开始的业务操作。
- 本地离线子集通过 72 项测试，含通信 23、本机适配器 27、Server 22。新增的 10 项用例变更线程数复跑 10 轮通过，相关 Clippy、严格 Rustdoc、格式和文档检查通过。开发机缓存缺少 prost 等依赖，完整工作区由对应 GitHub CI 验证。此步仅验证进程内与可挂载处理器。

## 2026-12-28 · 可挂载的 gRPC 邮箱

- [并发邮箱主线](https://github.com/kyf/toma/actions/runs/52245393365)通过 550 项测试、37 个 Rust 示例、两个 Python 场景、Node.js 回环和 CLI。
- [邮箱方法](../../integrations/communication/grpc/README.md)与 Agent.Run 共用 Server。投递和交付分别验权。默认和最长等待均为 60 秒，读取正文计入总时限。并发回复由专用通道关联，客户端不选择收发端点。
- 新增[六项集成测试](../../integrations/communication/grpc/tests/unary/mailbox.rs)和 [Node.js 回环场景](../../examples/grpc-interop/README.md)。客户端在收到宿主收件信号后重置流，再验证迟到回复失败和同一连接继续可用。只涉及可信本机回环，不覆盖 TLS、跨主机身份或第三方 SDK。
- 本地 Node.js 语法和固定报文校验通过，包括超过安全整数范围的 ID、非法 UTF-8 和长度错误。本地缺少 prost，完整编译、测试和回环执行以当前提交的 GitHub Actions 记录为准。

## 2026-12-28 · 用协议生成 gRPC 验收客户端

- [邮箱适配器 CI](https://github.com/kyf/toma/actions/runs/52246385151)通过 556 项 Rust 测试、37 个 Rust 示例、两个 Python 本机服务场景、Node.js 的运行与邮箱回环、CLI 和文档检查。收件后重置流已验证，重复回复和迟到回复均被拒绝。
- [Python 示例](../../examples/grpc-interop/README.md)用独立环境里的 grpcio-tools 从仓库协议生成两个客户端。通过同一条本机连接核对成功回复、权限错误、无效参数、共享名额、主动取消、超时和再次请求。只使用一次性令牌与固定样本，不读取业务数据或发布客户端。
- 本地通过 Python 语法、Node.js 固定样本、Rust 格式和文档检查。离线缓存缺少 grpcio 和 prost。完整执行结果以对应的 GitHub Actions 和合并记录为准。

## 2026-12-28 · 同一 HTTP/2 连接的邮箱隔离

- [Python grpcio 验收](https://github.com/kyf/toma/actions/runs/52247294327)使用 1.78.0 版 SDK 从协议生成客户端。运行、邮箱、拒绝、取消、到期和恢复均通过。另有 556 项 Rust 测试、37 个 Rust 示例、两个 Python 本机服务场景、Node.js 回环、CLI 及文档检查通过。
- [多租户测试](../../integrations/communication/grpc/tests/unary/multiplex.rs)在同一 HTTP/2 连接上故意使用相同别名、地址与路由器编号。一方保持等待，另一方经历授权撤回、恢复授权、客户取消和目标地址重绑。验证状态尾部、错误正文为空、共享名额归还、新端点未收到旧请求和原流回复内容。
- 传输使用内存字节流上的 Hyper HTTP/2。仅在测试中添加身份映射，不修改生产凭据解析或通信接口。本地通过格式及文档检查，完整执行需要 CI 中的 prost 依赖。

## 2026-12-28 · MCP HTTP 双进程回环

- [多租户 gRPC 验收](https://github.com/kyf/toma/actions/runs/52248327728)覆盖同一连接上的同名邮箱、相同请求编号、撤权、取消、端点重绑和另一方正常交付。
- [回环宿主和 Python 客户端](../../examples/mcp-http/README.md)使用独立进程，验证服务端已有的固定版本工具子集、中文工单、64 位 ID、原始错误脱敏、断开后名额归还、读入时撤权及管道关闭后退出。旧版 initialize 只验证拒绝。使用临时本机地址与合成身份，不接入外部业务服务。
- 本地通过 Python 语法和报文构造、Bash 语法、Rust 格式与文档检查。离线依赖不完整，实际编译和双进程运行以对应 CI 记录为准。

## 2026-12-28 · MCP stdio 双进程验证

- [MCP HTTP CI](https://github.com/kyf/toma/actions/runs/52249610199)完成独立 Python 客户端对 Rust 宿主的本机 TCP 验收，覆盖读入时撤权、断开回收与停止接收。
- [Unix 管道用例](../../integrations/tools/mcp/tests/stdio_process.rs)由宿主创建受信子进程，MCP 适配器仅取得管道。校验工具 Schema、含换行的中文参数、关联取消通知、管道结束、半帧截断与异常退出。进程控制权始终在测试宿主。未开放通用命令或验证容器隔离。
- Linux 本地离线工作区子集通过 toma-mcp 原有 40 项及新增 3 项，新增用例按 1、2、3 个线程另跑 10 轮通过。toma-mcp 全目标 Clippy 和严格 Rustdoc 检查通过。完整工作区依赖 CI 环境提供的 prost。

## 2026-12-28 · MCP 回复解码

- [stdio 管道 CI](https://github.com/kyf/toma/actions/runs/52250635679)通过 560 项 Rust 测试，包含三个真实子进程用例。独立 MCP HTTP 回环和两种 gRPC 客户端均通过。
- [回归用例](../../integrations/tools/mcp/src/response_tests.rs)在修复前复现两个失败。HTTP JSON、SSE 和 stdio 均会接纳末项 ID 正确的重复字段。后两者也会跳过字段冲突的进度通知并继续交付后面的结果。
- [请求与回复共用解码器](../../integrations/tools/mcp/src/wire.rs)在构造对象时逐层检查字段。回复接受合法的 JSON 类型，原有请求类型限制不变。内置传输拒绝重复键后不把内容交给模型。自定义传输仍须在转换为 Value 前自行验证。
- Linux 本地离线工作区子集通过 toma-mcp 的 47 项测试，包含三种传输的同组报文、服务器请求范围和真实子进程管道。模块 Clippy、严格 Rustdoc 均通过。完整工作区由对应 CI 验证。

## 2026-12-28 · MCP 分页目录刷新

- [此前主线](https://github.com/kyf/toma/actions/runs/52252354671)通过 564 项 Rust 测试。新增[显式刷新入口](../../integrations/tools/mcp/README.md)，与重复发现共用一次扫描。开始扫描即撤销旧引用，完整校验后返回新目录。禁止自动注册或恢复旧权限。不同客户端互不影响。
- [回归测试](../../integrations/tools/mcp/tests/refresh.rs)在修复前复现三项失败。移除工具和第二页冲突后仍能通过旧引用发出请求，等待中的调用不会因重新发现而结束。修复后另测输入输出 Schema 更新、刷新冲突与取消、同名恢复、同时到达的回复和客户端隔离。
- [HTTP 示例](../../examples/mcp-http/README.md)演示移除后重新导出，区分旧引用本地失效和服务端拒绝凭据。仅验证显式刷新，不订阅远端变更，不能撤销已执行的外部动作。
- Linux 离线工作区子集通过 55 项 MCP 测试，新增 8 项切换线程数复跑 10 轮。模块 Clippy、严格 Rustdoc、HTTP 示例、格式和文档检查通过。本地完整脚本缺少 prost，工作区全量以 GitHub CI 为准。

## 2026-12-28 · 模型请求前校验工具绑定

- [目录刷新主线](https://github.com/kyf/toma/actions/runs/52296979854)通过 572 项 Rust 测试和 37 个 Rust 示例。继续用[四项回归测试](../../integrations/tools/mcp/tests/runtime_offers.rs)复现身份不匹配、旧引用、工具完成后刷新及预算预留前后刷新仍会调用模型的问题。
- 新增 `DynTool::check_binding`，静态工具保留默认行为。Runtime 在每轮准备模型请求、提交预算预留和分派前校验选中工具的绑定。MCP 复用目录版本和可选作用域检查。预留后撤销保留已有账目。已发出的请求和历史无法收回。
- 补测无预留的流式调用及[隐藏定义、混合工具和其他 Agent](../../crates/toma/tests/runtime/boundaries.rs)。Linux 离线子工作区通过 SDK、Runtime、Tool 与 MCP 共 168 项测试，四个包的 Clippy 与严格 Rustdoc 通过。本地完整脚本因离线缓存缺少 prost 中止，完整工作区以对应 GitHub CI 为准。

## 2026-12-28 · MCP 工具目录审核与身份绑定

- [模型分派前校验](https://github.com/kyf/toma/actions/runs/52298279653)通过 579 项 Rust 测试和 37 个 Rust 示例。新增[目录审核入口](../../integrations/tools/mcp/src/catalog.rs)，完整发现后只提供元数据。按同一客户端的基准比较全名、说明和输入输出 Schema，接受时交付原批次工具，无自动调用或注册。
- [目录测试](../../integrations/tools/mcp/tests/refresh/review.rs)覆盖跨页差异、输出契约增删、不同客户端、空目录、审核期间重复发现及失败和取消。快照不持有活动连接，不能代替宿主授权。[真实 Unix 管道](../../integrations/tools/mcp/tests/stdio_process.rs)验证 `Client::scoped` 拒绝会话错配、Scope 不随请求发送，保留快照时子进程仍能正常退出。仅使用固定受信对端。
- Linux 离线子工作区通过 SDK、Runtime、Tool 和 MCP 共 176 项测试，四个包的 Clippy 与严格 Rustdoc 通过。[HTTP 示例](../../examples/mcp-http/README.md)验证收回后重新导出的差异。完整工作区因本地缺少 prost 由 GitHub CI 验证。

## 2026-12-28 · 持久任务的工具绑定与存储回执

- [目录审核 CI](https://github.com/kyf/toma/actions/runs/52299182525)通过 587 项 Rust 测试和 37 个 Rust 示例。继续检查[动态绑定和动作领取](../../integrations/storage/sqlite/tests/checkpoint_bindings.rs)。修复前可在错误身份下保存含工具定义的计划，已撤权步骤也会先被领取。修复后创建计划前核对全部绑定，后续按实际动作检查。领取后才撤权的动作仍须核对，不自动重放。
- 默认 ToolLoop 的直接唤醒和事件投递在领取前检查工具。SQLite 关闭重开后验证原事件、预算、步骤和修订号保持不变，重新绑定后只处理一次。自定义策略不提前推演。已完成输出仍按既有政策与契约交付。
- [故障注入](../../integrations/storage/sqlite/tests/loops/ack.rs)复现修订号相同但领取条件不符时仍调用工具。ToolLoop 现与 Workflow 一样核对完整存储回执。测试覆盖创建到完成的九个修订号及中断核对记录。回执错误不能证明底层回滚，需重读原记录。
- Linux、Rust 1.100.1 离线子工作区通过 SDK、Runtime、Tool、MCP 和 SQLite 五个包的 392 项测试、Clippy 和严格 Rustdoc。运行仓库冒烟脚本中相关的 27 个示例，输出符合断言。完整脚本本地缺少 prost，工作区全量由 GitHub CI 复核。

## 2026-12-28 · 长期实例与发件回执

- [动作检查点 CI](https://github.com/kyf/toma/actions/runs/52300721635)通过 596 项 Rust 测试和 37 个 Rust 示例。后续故障注入复现 11 项失败。实例存储可返回同修订号的不同快照，提交后撤权仍会交付，转交可能接受与收件方不符的入队修订号。
- [长期实例](../../integrations/storage/sqlite/tests/instances/ack.rs)在创建、入队、处理结束和关闭时核对预期状态和当前模板授权。中断核对回调撤权后不能关闭实例。使用 SQLite 关闭重开验证成功、模型错误和输出超限后均不重复执行。领取仍使用原有完整字段比较。
- [发件箱](../../integrations/storage/sqlite/tests/instances/outbox_ack.rs)核对收件实例与固定模板、暂存正文与生效期限、转交和撤回的终态。新入队记录可能需要重读收件方，拒绝无法与收件方状态对应的修订号。回执失败须由受权宿主按原 ID 核实，不能假设回滚。
- Linux 离线子工作区 25 个包的 465 项测试、Clippy、严格 Rustdoc 和 27 个示例通过。包含内存故障注入和真实 SQLite 事务，不涉及外部服务。本地完整脚本缺少 prost，完整工作区由 GitHub CI 复核。

## 2026-12-29 · 独立写入回执与模型工具批次

- [独立写入](../../crates/toma-runtime/src/write.rs)以受审的上一份快照推导本次提交的完整结果。修复前可复现提交申请和写入完成时接收不匹配回执。修复后覆盖审批、拒绝、过期、撤回、领取、查证和完成，提交后撤权不返回凭证。回执不符时须保留原操作 ID 核实。
- [Responses](../../integrations/providers/openai/README.md)支持固定 HTTPS 目标、无服务端存储的文本与函数、输出上限、流式终态核对。现有模型接口保留默认行为。普通 ToolLoop 可显式接收同轮多工具，按序耗用步骤和验权。持久任务和自定义策略拒绝批次，已执行的调用不能回滚。
- Linux 离线验证涉及 11 个包，445 项测试、Clippy 和严格 Rustdoc 通过。另复测 16 项 OpenAI 测试，包含流式函数身份和参数错配。本地完整工作区缺少 prost，完整结果以 [PR #26](https://github.com/kyf/toma/pull/26) 的最新 CI 为准。

## 2026-12-29 · 容器与业务交接

- [首个 Docker 适配器](../../integrations/sandbox/process/README.md)面向 Linux 和 cgroup v2。宿主绑定固定镜像，禁止传入任意命令。CI 从受信安装生成测试镜像，检查非特权运行、文件系统、网络、资源限制、取消和输出超限。首次实验暴露动态加载器缺少执行权限，镜像生成器已补正。
- [业务验收](../../examples/business-acceptance/README.md)使用合成业务输入和 Responses 协议样本。销售和教育可单独执行。完整模式还要求编程 Agent 的工件在隔离的 MCP 进程中完成限定补丁、编译和测试，随后按版本复核交付。保留显式真实模型入口。本轮没有使用真实客户、外部模型凭证、第三方 MCP 服务或生产部署。
- [首轮完整通过的 CI](https://github.com/kyf/toma/actions/runs/52433883094)记录 616 项 Rust 测试、容器内 Python 和 Node.js 探针、三个业务场景、六个离线基线样本和跨语言通信。后续增加查证与交付撤权、批次取消与自定义策略测试，最新结果见 PR。

## 2026-12-29 · 模型接入地址与方舟方案

- [5 个联网适配器](../../integrations/providers/README.md)支持按实例绑定 API 前缀。默认地址保持原样，HTTP 限回环。OpenAI 示例和真实模型业务验收可显式加载环境配置，固定样本路径不读取模型环境变量。
- [方舟方案](../guides/volcengine-ark.md)记录北京区的协议选择、接入点标识、配置和验证边界。[探针](../../integrations/providers/openai/examples/ark.rs)独立使用方舟凭据，需要显式选择真实请求。
- 本地离线子工作区的相关 6 个包通过 36 项测试、Clippy 和严格 Rustdoc。回环网关验证普通及流式请求、凭据隔离、重定向拒绝。另用本机服务并发执行 5 个适配器，检查两个 OpenAI 示例和异常配置。补测工具调用缺少可回放的推理状态与流式终态，未调用外部模型。完整本地脚本因缺少 prost 停止，工作区和容器结果以本次 PR 的 CI 为准。

## 2026-12-29 · OpenAI 模型协议与方舟差异

- [模型调用](../../integrations/providers/openai/README.md)新增多模态、结构化输出、推理和缓存选项。Responses 支持按 Session 保存密文回放或显式开启服务端续接。保留默认无状态模式。宿主可单独访问 JSON、SSE、WebSocket、会话和文件等接口。
- [方舟配置](../guides/volcengine-ark.md)复用已有适配器，显式处理思考、视频、缓存及指令差异。增加按模型、按能力独立运行的合成探针。供应商内置工具由宿主另行授权，持续动作检查点和自定义策略尚未启用模型续接。
- 离线验证覆盖回环网关、工具结果、错误终态和跨会话隔离。真实模型、数据保留、权限和费用由业务方验证。工作区及容器结果以该变更的 CI 为准。

## 2026-12-30 · 运行时与会话改进

- [主分支检查](https://github.com/kyf/toma/actions/runs/52476597777)通过。依次合入业务验收、接入地址、OpenAI 模型协议与方舟适配三个 PR。每次合并的文件树与通过测试的提交一致。
- [Codex 源码对照](../architecture/codex-runtime.md)记录选取的运行时机制和保留边界。新增模型别名限制、Chat 与 Responses 用量报告、会话分支与回退、摘要压缩、按需工具发现、受限并发、文本裁剪和进度回调。
- [订单示例](../../examples/order-lookup/main.rs)用合成模型驱动两个真实的本地查询处理器。检查覆盖权限变更、取消清理、调用顺序、无效用量与续接状态隔离。未访问真实模型或外部业务系统。

## 2026-12-30 · 分阶段加载 Skill

- 保留静态指令，增加按需检索、本次显式选择、别名读取和隔离脚本入口。接入方法见[指南](../guides/README.md)第 38 节。
- [退货资格示例](../../examples/progressive-skills/README.md)使用确定性模型和实际 Wasmtime 计算。新增 OpenAI 和方舟缓存回环用例，覆盖动态激活前后的续接及重置。
- 动态技能尚未接入持久化动作恢复。检查点在建档前拒绝不支持的组合。未调用真实模型或操作业务数据。

## 2026-12-30 · 运行诊断与密钥遮盖

- [指南第 39 节](../guides/README.md#39-按日志级别查看提示词和工具参数)介绍运行时、工具、Skill、模型和沙盒调试点。只在正文目标达到 trace 时构造脱敏副本，保留现有审计和业务输出。
- [SDK 测试](../../crates/toma/tests/logging.rs)在宿主日志边界检查提示词和工具输入输出。[CLI 测试](../../apps/toma-cli/tests/logging.rs)检查级别切换、标准输出和无效配置。模型适配使用合成密钥与回环样本，真实环境验证仍由业务方负责。

## 2026-12-30 · 过程追踪与中文时间线

- [指南第 40 节](../guides/README.md#40-用时间线排查-skill工具和调度过程)说明按运行、步骤和模块过滤。新增 Skill 排名与指令注入、工具并发与中断、计划校验与发布、批次调度和持久化检查点诊断。
- [并发与失败路径测试](../../crates/toma/tests/flow.rs)核对同名调用、未授权候选、错误分类和被拒计划。[时间线检查](../../scripts/check_trace.py)使用本地计划示例验证正文开关。示例采用合成模型，不涉及生产业务数据。

## 2026-12-31 · 交互历史和工具结果复用

- 普通会话按完整交互原地追加、回退和压缩，默认聊天视图隐藏工具步骤。模型复用和休眠存储分别需要宿主授权，见[会话指南](../guides/session-history.md)。
- 离线测试检查 4 MiB 图片缓冲区跨轮地址、异步中断、撤权、完整轮次预算和 SQLite 重启恢复。[示例](../../examples/session-history/main.rs)两轮共执行一次查询。真实模型和业务权限仍由宿主验证。

## 交接后的验收

由业务方按[交接指南](../../examples/business-acceptance/README.md)验证授权模型、目标平台和业务系统。分别记录真实用量、授权范围、版本以及故障恢复证据。第三方服务联调、真实项目验证和许可证选择仍保留在[未决清单](questions.md)。PostgreSQL 独立连接事务、跨主机协作和正式发布见[路线图](README.md)。
