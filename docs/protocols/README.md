# 协议、信任边界与协作标准

## 模型与能力

运行时以内部 Turn、Reply、ToolCall 和结果表达交互。供应商适配器负责线协议、凭证、原始标识与续接数据。模型请求只能携带可见的工具描述。文本、图片、音频、文件与结构化结果分块演进。无法无损映射的情况必须显式失败或按宿主选定的策略处理。

| 边界 | 约定 | 验收反例 |
| --- | --- | --- |
| 原生 Rust | 强类型输入输出，注册时生成 Schema，运行前反序列化，业务服务用 Scope 鉴权 | 不允许模型提供身份覆盖宿主 |
| [MCP](https://modelcontextprotocol.io/specification/latest/server/tools) | Client 先接入 tools/list、tools/call，按服务限定命名空间，处理分页和变化。stdio 与 Streamable HTTP 分开实现。Server 后续只导出白名单 | 连接失败、协议版本不兼容、重复定义、isError 或错误关联 ID 不得当作成功 |
| [Agent Skills](https://agentskills.io/specification) | 先索引名称描述，再按需加载 SKILL.md 正文，最后读取 references、assets、scripts。外部目录固定版本并校验路径 | allowed-tools 不可自行授权，拒绝目录穿越，脚本独立经过策略和沙盒 |
| [A2A](https://a2a-protocol.org/latest/specification/) | Adapter 转换 Agent Card、Message、Task、Artifact，支持发现、状态、取消和流式更新 | 对端声明身份不能替代端点认证，禁止透传内部凭证 |

第三方规范会变化。兼容性声明必须记录具体版本、传输方式、正反测试样本与未支持特性。动态 Schema 工具需要宿主和服务端共同验证。MCP 的远程执行环境由服务运营方负责，Toma 仅控制本地请求、凭证、数据和目标地址。

## 执行安全

安全策略要覆盖所有入口，包括自定义决策。有效权限取用户授权、租户约束、委派范围、目标实例能力与当前任务策略的交集。策略支持允许、拒绝、请求审批、调整参数再审。未满足条件时拒绝，取消和重试不能绕过策略。业务权限在写入系统中再次校验。

| 执行环境 | 信任假设与限制 |
| --- | --- |
| 进程内 Rust | 仅接受宿主信任的插件、策略和观察器。不能强制隔离其系统调用 |
| [Wasmtime](https://docs.wasmtime.dev/security.html) | 新建 Store，限制 fuel、线性内存和导入。未开启的文件、网络、环境及宿主能力一律不可用 |
| 容器 | 默认无网络，最小文件挂载、非特权身份、限制 CPU、内存、进程、输出、执行时长，结束时验证清理 |
| 操作系统进程 | 单独启动子进程不足以构成隔离，须明确平台限制和可证明的文件、网络控制 |
| MicroVM 与远端执行 | 声明并校验后端能力、短期凭证、产物与清理策略。声明不符即拒绝 |

本地 MCP 服务需约束整个服务进程。使用[进程监管契约](../../integrations/sandbox/process/README.md)和 [MCP 隔离绑定](../../integrations/tools/mcp/README.md)时，拒绝缺少约束的后端，清理不确定时停用该管理器。Skill 正文作为外部材料处理，不能改变宿主策略。敏感凭证只由宿主按需提供，禁入模型历史、日志和异常。参见 [MCP 安全建议](https://modelcontextprotocol.io/specification/latest/basic/security_best_practices)。

## Agent 通信

- 实例地址包含租户和实例 ID。Router 从绑定端点确定发送者，不能只相信载荷中的 from。Mailbox 有界，明确处理拥塞、离线和过期。消息投递和业务完成分别确认。
- 信封携带消息 ID、收发地址、Task、关联 ID、Trace、时间、有效期、版本和结构化载荷。回复绑定原请求。[当前本地邮箱](../../integrations/communication/local/README.md)为每次地址绑定分配独立身份，过期或地址复用后拒绝迟到回复。持久化传输按至少一次投递设计，使用收件箱去重、事务发件箱和状态版本控制。
- 请求响应保留调用方。委派产生独立子 Task 并返回进度和成果。移交变更会话处理者，需要双方确认并保证单一所有者。发布订阅按主题授权。Team 明确管理者、成员、可委派边和汇总规则。
- 默认上下文隔离，可按字段选择传递或授权共享工作区。共享成果引用同样要检查访问权限。传输先支持本地 Tokio，再扩展 Unix socket、gRPC、NATS、持久化事件流及 A2A。
- 根 Task 统一预留并结算子任务 Token、费用、时间、实例数量和调用深度。创建前验证模板版本与授权，检查祖先链，限制扇出。父任务取消向下传播，超时和重复结果不得重复计费或触发写入。
