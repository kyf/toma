# 交付路线与验收

路线按能力依赖推进，不根据目录数估算完成度。每个增量都需要演示正常路径、失败路径和可以复现的检查命令。参见[当前检查点](progress.md)和[未决选择](questions.md)。

[运行时增强与设计依据](../architecture/codex-runtime.md)覆盖模型能力限制、供应商用量、会话压缩和编辑、工具发现、并发只读、长文本处理及计划展示。

## 当前实现矩阵

| 领域 | 可以运行 | 后续工作 |
| --- | --- | --- |
| 定义 | SDK、TOML、模型别名、固定版本模板、ToolLoop 与 Workflow 模板持久化、受权父子实例、长期身份、离线 CLI | 配置迁移与自定义策略版本绑定 |
| 运行 | 临时 Run、默认 ToolLoop 与固定工作流逐动作恢复和最终结果读取、有界 Session、树级步骤预算与取消、请求字节和 Token 预算、单次运行及内存与 SQLite 共享的模型费用额度和宿主核对、自定义 Strategy、固定工作流、布尔分支与交付前审批、步骤上限、超时、取消、元数据事件、带背压的流式预览、Linux 同机跨进程实例配额 | 完整多步恢复、跨主机配额 |
| 模型 | Echo、Scripted、流式能力预检、OpenAI 多模态输入、函数流与多工具、推理回放、会话续接、宿主 API、方舟配置、Ollama、Anthropic 和 Gemini 的纯文本请求和响应、输出上限 | 真实服务按版本联调、供应商工具专项验收、模型路由 |
| 工具 | 类型化 Tool、`#[tool]` 宏、Schema、白名单、宿主策略、固定地址的只读 HTTP 查询、工具 ID 对应、WriteTool 申请与审批、循环内挂起、审批、独占写入、凭证核对与状态回传 | 批量审批 |
| 扩展 | [Skill 三种加载模式、授权资料和隔离脚本](../../examples/progressive-skills/README.md)、版本化文本引用、MCP 工具发现、显式刷新与目录差异审核、旧引用撤销、输入输出校验、stdio 和 Streamable HTTP 客户端子集、MCP Server 进程内显式导出与可挂载 HTTP 处理器 | 动态技能动作检查点、外部服务与 TLS 联调 |
| 隔离 | Wasmtime 无导入计算、fuel 与线性内存限制、进程监管契约、Linux Docker 固定脚本与 MCP 绑定 | 通用平台进程、MicroVM、远端后端 |
| 协作 | 有界邮箱、限时单次回复、同机 Unix 跨进程请求与回复、地址复用隔离、受控子实例、长期实例持久收件、同库发件与离线重投、进程内和本机 Unix 跨进程唤醒、Team 委派、同机跨进程任务去重和预算结算、双向确认移交与授权订阅 | 跨主机协作与 A2A |
| 服务 | [HTTP 请求处理器](../../apps/toma-server/README.md)、宿主身份、导出别名、同池策略和配额、脱敏审计、销售助手写入恢复、可选的 HTTP 调用追踪、HTTP/1.1 单连接、本机回环监听与受宿主管理的多模板 Echo 子进程、可挂载 gRPC 单次运行与邮箱、Node.js 与 Python grpcio 回环示例 | 更多 SDK 与外部遥测接入 |
| 数据与治理 | [受权临时文件与版本化工件](../../examples/coding-agent/README.md)、进程内状态、回调、脱敏运行审计、独立 SQLite 归档与显式到期清理、单次写入、ToolLoop、固定工作流和长期实例的内存与 SQLite 检查点、授权知识片段与版本引用、宿主审核的持久事实记忆、离线回归评估与同集对比 | 外部知识索引、多类型记忆管理、追踪、计费、更多真实场景 |

21 个核心包中，capability 目前保留编译边界。目录存在不代表功能可用。部分初始行为暂随 runtime 提供。适配器在对应 Cargo.toml 加入 Workspace 后才参与编译。

## M1 · 可嵌入的开发者版本

- [x] 形成同一份定义、可替换策略、模型与工具闭环、基本权限、取消和受限执行示例。
- [x] 在不提供外部凭证的情况下，使用约 50 行以内的业务组装代码运行强类型工具、多轮对话和离线协议示例。
- [x] 结构化输出契约、业务校验、工具调用能力预检和强类型工具宏。失败结果不进入会话。
- [x] 流式预览和请求字节预算。验证断流、背压、取消和终态，不交付半成品。
- [x] 按模型别名注册 Token 估算器，校验请求窗口和输出预留。
- [x] 预检流式文本、工具调用和流式工具组合，验证输出额度字段和输入预留的交互。
- [x] [Responses 普通及流式协议](../../integrations/providers/openai/README.md)，覆盖同轮多个函数、权限撤回、步骤和取消、终态比对与协议拒绝。
- [ ] 验证真实模型的分词与输出上限。
- [x] MCP 动态 Schema 离线校验，技能目录发现与按需加载。
- [x] 验证 MCP POST 请求、JSON 和 SSE 离线兼容性，覆盖错误帧、截断、通知和总量限制。
- [x] 在模拟进程后端验证拒绝缺失隔离能力、管道执行、取消回收和清理失败停用。
- [x] [MCP HTTP 服务端](../../examples/mcp-http/README.md)按固定版本校验单次请求，与现有客户端在内存内完成显式导出、授权发现、调用、撤权与取消。
- [x] [MCP 独立 HTTP 客户端回环](../../examples/mcp-http/README.md)。同机双进程验证固定协议、授权发现、调用、身份收回、断开时名额归还和错误脱敏。
- [x] [Unix 真实 stdio 管道](../../integrations/tools/mcp/tests/stdio_process.rs)。固定受信子进程验证发现、调用、取消通知、输入关闭、半帧、异常退出和宿主回收。
- [x] [MCP 响应字段一致性](../../integrations/tools/mcp/src/response_tests.rs)。HTTP JSON、SSE 与 stdio 拒绝重名字段，包含转义后重名、数组内嵌套对象和进度通知。保留合法的结构化值。
- [x] [MCP 工具目录刷新](../../integrations/tools/mcp/tests/refresh.rs)。验证多页完整交付、旧引用撤销、输入与输出 Schema 更换、竞争刷新、失败或取消后权限不恢复。
- [x] [Runtime 工具说明校验](../../integrations/tools/mcp/tests/runtime_offers.rs)。跨身份或目录失效时拒绝公开缓存定义，验证流式请求、后续轮次和预算预留边界。
- [x] [MCP 目录差异审核](../../integrations/tools/mcp/tests/refresh/review.rs)。按同一客户端的快照比较增删、说明和输入输出 Schema，验证审核期间刷新、空目录及身份隔离，需宿主手动选用。
- [x] [Linux Docker 受审工作负载](../../integrations/sandbox/process/README.md)。核对非特权身份、只读根目录、无外部网络、资源上限、取消与回收，使用隔离的 MCP 工具。
- [ ] 在授权的外部环境验收第三方远端 MCP HTTP、TLS 和目标宿主的隔离策略。

## M2 · 可靠的长期任务

- [x] [独立写入回执](../../integrations/storage/sqlite/tests/recovery/receipts.rs)覆盖每次状态转换、查证、错误凭证、撤权和重开后不重复执行。

- [x] [单次写入的状态与事件](../architecture/write-runs.md)具备实例、任务、运行标识和版本检查，内存与 SQLite 复用同一套契约测试。
- [x] 强类型写入由宿主提交并审批，恢复时校验权限、版本和参数，业务写入前先独占资格。
- [x] 固定版本模板、独立的内存会话、临时实例、子实例权限收缩与租户名额回收。
- [x] [长期实例](../../examples/sleeping-instance/README.md)按轮次休眠和唤醒，重开 SQLite 验证模板版本、身份、历史、并发独占、有效期与剩余步骤。
- [x] [持久收件](../../integrations/storage/sqlite/tests/instances/inbox.rs)绑定固定实例、事件 ID 和修订号。内存与 SQLite 均验证重复投递、失败回执与关闭撤回，SQLite 重开后验证竞争和处理中断。
- [x] [受权分页查询](../../tests/compatibility/discovery.rs)按租户、主体、会话发现收发事件，重启后无须预存实例与事件 ID。两种后端验证跨句柄翻页、游标隔离、读取期间撤权与并发入队。发现不取得执行资格。
- [x] [宿主触发的单批事件处理](../../examples/event-batch/README.md)限制扫描量与并发，逐项确认结果。取消时等待已开始的任务结束，保留未领取事件。
- [x] [固定版本声明式模板](../../integrations/storage/sqlite/tests/templates.rs)持久化。SDK 与 TOML 复用规范化定义，恢复需重新验收定义和子模板清单，并绑定当前宿主授权。
- [x] [默认 ToolLoop 的动作检查点](../architecture/tool-loop.md)在模型回复、工具结果和最终验收后提交，验证重启、竞争、撤权、过期、预算不扩大和不重放未确认动作。
- [x] [动态工具与持久化领取](../../integrations/storage/sqlite/tests/checkpoint_bindings.rs)。首次保存计划、逐动作领取及默认 ToolLoop 的直接唤醒和事件投递均校验绑定。验证 SQLite 重开、原修订号接续和领取后撤权禁止重放。
- [x] [ToolLoop 存储回执确认](../../integrations/storage/sqlite/tests/loops/ack.rs)。核对完整状态转换，拒绝同修订号的错误输入、领取条件、工具参数和结果、最终交付与中断核对证据。
- [x] [中断动作核对终结](../../integrations/storage/sqlite/tests/loops/review.rs)绑定原领取修订号、步骤和动作。验证撤权、竞争、过期、重开与迟到回执。
- [x] [最终交付恢复](../../integrations/storage/sqlite/tests/loops/output.rs)在当前权限和契约下读取已完成结果。验证交付前进程退出、并发重读、预算和步骤用尽、撤权及审计。
- [x] [多步任务内显式挂起写入并审批](../../integrations/storage/sqlite/tests/loops/approval.rs)。模板、工具版本、原参数与宿主操作 ID 绑定，支持提交、批准、拒绝、撤回和重开核验。审批决定本身不执行写入。
- [x] [审批后独占执行与凭证核对](../../integrations/storage/sqlite/tests/loops/approval/dispatch.rs)。覆盖双连接竞争、写入资格提交后撤权、回执丢失、三处子进程退出及离线重开。
- [x] [审批后继续循环](../../examples/approved-loop/README.md)。宿主同意后仅向模型回传终态，用原模型调用 ID 关联。验证重开、并发回传、多个操作、历史校验与步骤上限。
- [x] [单次写入公共契约](../../tests/compatibility/README.md)可分别从内存与 SQLite 运行。创建和恢复统一验证首条提交的预留空间，测试失败写入不推进状态或事件。
- [x] [收件与发件公共契约](../../tests/compatibility/README.md)验证提交后回执丢失、容量失败回滚、跨作用域隔离与锁内撤权。已结算事件重投不再写回快照，拒绝不可能的入队修订组合。
- [x] [长期实例回执核验](../../integrations/storage/sqlite/tests/instances/ack.rs)。验证提交后撤权、同修订号快照错配、超大结果、撤回和中断核对，重开后不重复执行已结算事件。
- [x] [长期实例容量恢复](../../crates/toma-storage/tests/instance_limits.rs)按领取前的状态核对预留字节。SQLite 重开测试验证拒绝超限快照、禁止调用模型、保留收发两端记录。
- [ ] 在 PostgreSQL 的独立连接上执行公共契约，补充事务中断、重开、未知结果与损坏记录测试。
- [x] [销售助手子进程测试](../../examples/sales-assistant/README.md)在写入前、写入后回执前、审批后退出再恢复，均不重复创建订单。写入状态未知时只核对。[HTTP 处理器](../../apps/toma-server/tests/writes.rs)也已复测这三个位置。
- [x] [中断核对与终结](../../integrations/storage/sqlite/tests/instances/review.rs)要求同租户审核、固定版本、快照一致和宿主确认。关闭后拒绝迟到写回，不重放副作用。
- [x] [进程内事件唤醒](../../examples/event-worker/README.md)在入队提交后通知，启动时恢复扫描，按作用域合并信号。验证停止、撤权、重开与名额恢复。
- [x] [运行审计字段白名单](../../crates/toma/tests/audit.rs)使用宿主分配的关联代号。验证并发隔离、取消、流式文本、工具名和错误原文不进入审计输出。
- [x] [Token 与费用预留](../../crates/toma/tests/runtime/meter.rs)用宿主整数费率、输入估值与输出上限，验证单次运行和进程内共享余额、并发竞争与取消。
- [x] [持久预留](../../examples/model-budget/README.md)由宿主绑定稳定 ID，内存和 SQLite 共享规则。独立连接竞争、进程退出重开、提交回执丢失与损坏记录均有测试。
- [x] [本机跨进程唤醒](../../integrations/communication/local/README.md)采用 Unix FIFO 传递扫描提示。验证子进程提交、重复通知、隔离、背压和离线恢复。
- [x] [脱敏审计归档与保留](../../examples/audit-archive/README.md)独立于业务快照。验证作用域代号、顺序、分页、竞争、到期清理和迟到重试。
- [x] [宿主确认模型实际用量](../../integrations/storage/sqlite/tests/budgets/usage.rs)，核对原始费率、超额扣减、竞争、故障回滚和重启后的调用限制。验证采用离线凭据样本。
- [x] [Linux 同机跨进程配额](../../integrations/communication/local/tests/quota.rs)验证父子实例与多池争用、满额不领取、正常释放、进程退出回收和中断事件不重放。

## M3 · 领域扩展

- [x] [知识检索与版本引用](../../examples/lesson-evidence/README.md)按作用域和用途过滤，验证授权回收、字节预算和结构化引用拒绝。
- [x] [经审核的事实记忆](../../examples/lesson-memory/README.md)支持内存和 SQLite。验证纠正、撤权、到期、删除和过期请求拒绝。
- [x] [多来源上下文裁剪](../../crates/toma/tests/evidence.rs)优先保留问题，再按 JSON 字节数选择知识和记忆，验证交付前变更与引用边界。
- [x] [Skill 参考资料接入](../../examples/skill-agent/README.md)经宿主审查后作为授权知识片段使用，验证版本、引用、目录边界和权限隔离。
- [x] [嵌入式 MCP Server](../../integrations/tools/mcp/tests/server.rs)显式导出 Agent，验证作用域、参数、策略、撤权、错误脱敏和本仓库客户端往返。
- [x] [固定工作流](../../examples/fixed-workflow/README.md)在嵌入式运行时执行，验证分支汇合、必经步骤、模型调用限制、预算与撤权。
- [x] [只读 HTTP 工具](../../integrations/tools/http/README.md)固定目标，验证按记录授权、响应契约、重定向拒绝、分块长度、撤权和字段筛选。
- [x] [工作流模板版本绑定](../../examples/pinned-workflow/README.md)在内存与 SQLite 验证完整计划比对、错误类型拒绝、重启重新授权和轮次间待办恢复。
- [x] [只读 Workflow 逐动作恢复](../architecture/workflow.md)。验证分支与工具结果关联、竞争领取、进程退出、预算、沙盒绑定、交付验权和中断核对。
- [x] [Workflow 最终交付审批](../../examples/reviewed-workflow/README.md)。验证所有分支的必经审批、完整候选绑定、竞争决定、撤权、中断重开及拒绝后禁止交付。
- [x] [固定流程写入审批](../../examples/write-workflow/README.md)。验证版本和强类型参数绑定、竞争执行、撤回、进程退出、只查凭证、状态回传、多个写入与交付审批。
- [x] [可选纯文本模型适配器](../../integrations/providers/text/README.md)分别实现 Ollama、Anthropic、Gemini 请求和回复转换。离线验证历史、默认与自定义目标、凭据位置、输出限制与异常拒绝。
- [x] [三领域离线评估基线](../../examples/domain-eval/README.md)覆盖销售授权和副作用、教育引用版本、隔离计算与资源超限。支持同集比较、耗时与安全阻断。
- [x] [编程助手补丁交付](../../examples/coding-agent/README.md)使用私有临时文件，验证版本更新、摘要、异步只读审查、并发决定、权限撤回与取消清理。
- [x] [三个业务 Agent 的本地验收](../../examples/business-acceptance/README.md)。销售审批和去重、教学引用和记忆撤回、编程补丁的隔离编译、测试与独立交付。
- [ ] 在经授权的隔离环境复测真实项目补丁、构建与测试证据。

## M4 · 团队协作

- [x] [进程内请求与回复](../../examples/multi-agent/README.md)按端点和请求 ID 关联。[本地 Team](../../examples/team-delegation/README.md)验证成员授权、祖先循环限制、任务去重、取消与并发名额回收、步骤和模型预留、结果验收与显式汇总。
- [x] [本地会话移交与发布订阅](../../examples/session-handoff/README.md)验证双方确认、单一处理权、并发竞争、端点重绑、时限、权限撤回和慢订阅者积压。
- [x] [进程内共享工作区](../../integrations/storage/temporary/README.md)按租户、会话、角色和当前版本授权，拒绝跨工作区引用与自审。
- [x] [同机跨进程委派与额度结算](../../examples/stored-team/README.md)。验证 SQLite 双进程竞争、步骤扣减、模型预留和实际用量核对、迟到响应、取消、提交回执丢失、进程退出与作用域隔离。
- [x] [进程内与同机 Unix 邮箱共用协议测试](../../integrations/communication/local/tests/mailbox.rs)。真实子进程验证限时请求、单次回复、背压、过期队列和大消息。另测重绑、跨租户拒绝、撤权、断开和错误帧。
- [x] [长期实例同库发件与离线重投](../../examples/event-outbox/README.md)。验证双进程重开、同一入队回执、事务回滚、分页发现、收件去重、过期、撤权、撤回和跨作用域拒绝。
- [x] [发件箱回执核验](../../integrations/storage/sqlite/tests/instances/outbox_ack.rs)。验证目标实例、暂存正文与期限、转交和撤回的终态及收件方修订号。
- [x] [宿主按页转交离线事件](../../examples/event-outbox/README.md)。每个收件实例最多转交一条，逐项报告结果。验证独立背压、取消与未知提交结果、撤权后隐藏明细、子进程中断后接续和重投去重。
- [x] [同机批量转交与唤醒](../../integrations/communication/local/tests/wake/flush.rs)。验证两条入队共用一次提示、部分成功、满管道和接收端离线、进程退出未通知、重启扫描与并发独占。
- [x] [并发请求专用回复](../../crates/toma-communication/tests/call.rs)和[可选 Server 邮箱授权](../../apps/toma-server/tests/mailbox.rs)。验证乱序交付、单次回复、端点重绑、超时、断开、共享名额与撤权。
- [x] [可挂载的 gRPC 邮箱](../../integrations/communication/grpc/README.md)和[回环客户端](../../examples/grpc-interop/README.md)。单次请求与关联回复，覆盖反序交付、共享名额、截止时间、收件后重置与恢复。
- [x] [HTTP/2 同连接跨租户隔离](../../integrations/communication/grpc/tests/unary/multiplex.rs)。两个租户使用相同别名、地址和请求编号，单个流撤权、取消、端点重绑不影响另一租户交付。
- [ ] 按需求扩展跨主机 gRPC 邮箱、NATS 和 A2A，验证授权边界和兼容性。

## M5 · 服务化和生态

- [x] [可挂载的 HTTP 入口](../../apps/toma-server/README.md)与 Embedded 使用同一个实例池。验证宿主身份、别名、逐动作授权、结果和步骤一致、策略拒绝、资源限制与脱敏审计。
- [x] [可选的 HTTP 单次写入恢复](../../examples/http-write-recovery/README.md)绑定受权操作代号与固定模板，验证销售助手三处进程退出、并发恢复、配额、撤权和回执隔离。
- [x] [挂载式 HTTP 调用追踪](../../examples/http-trace/README.md)和[宿主接入说明](../../apps/toma-server/hosting.md)。验证双处理器关联、并发与取消隔离、下游授权、异常头、撤权和客户端响应脱敏。
- [x] [HTTP/1.1 连接与本机回环监听](../../examples/http-loopback/README.md)。覆盖真实 TCP 运行和拒绝、字节流写入恢复、异常报文、连接超时、取消、名额回收与停止接收。
- [x] [独立本机 Echo 服务](../../apps/toma-local-server/README.md)复用现有 TOML、固定授权与短期实例，附 [Python 宿主示例](../../examples/local-server/README.md)。验证就绪、身份拒绝、正常运行、错误脱敏、关闭管道和主动停止。
- [x] [本机多模板注册与逐别名授权](../../apps/toma-local-server/README.md)。覆盖同名多版本、不同租户与会话、共享配额、启动失败、目录边界和旧格式兼容。
- [x] [gRPC 单次运行](../../examples/grpc-agent/README.md)复用 Server 的身份、配额与授权。覆盖 HTTP/2 内存双向流往返、异常消息、超时、撤权和执行结果对照。
- [x] [Node.js 与 Rust gRPC 单次运行](../../examples/grpc-interop/README.md)覆盖独立编解码、多字节输入、状态尾部、共享名额、流重置与取消后的再次调用。
- [x] [Python grpcio 客户端](../../examples/grpc-interop/README.md)通过仓库协议生成。覆盖两个方法、错误状态、并发名额、取消与超时后的恢复。
- [ ] 补充其他 SDK 联调、部署说明与更多传输兼容性测试，按需扩展外部遥测接入。
- [ ] 分布式调度、外部沙盒、工具与技能分发、多语言 SDK 和管理体验按真实场景评估。对外发布及生产部署另行授权。
