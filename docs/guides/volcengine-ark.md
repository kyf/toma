# 火山方舟接入方案

## 建议与当前状态

先用 [Responses](../../integrations/providers/openai/README.md) 验证北京区的纯文本请求。若目标模型只提供 Chat Completions，就显式改用 `OpenAi`。两者分别验收，失败时不自动切换协议、账户或地区。现有适配器已支持按实例配置[接入前缀](../../integrations/providers/README.md)，本次验证了请求构造和本机模拟网关。方舟真实账户、模型及账单仍待验证。

| 选择 | 示例 | 由谁管理 |
| --- | --- | --- |
| 协议与地区 | OpenAI 兼容，北京区 `https://ark.cn-beijing.volces.com/api/v3` | 受信宿主选择适配器与前缀 |
| 操作 | `POST /api/v3/responses` 或 `POST /api/v3/chat/completions` | 适配器追加操作路径，前缀中无需再写 `/v1` |
| 目标 | `model` 填已开通的 Model ID，或自定义推理接入点 ID `ep-…` | 首次验证可用 Model ID。生产建议按环境绑定接入点，分别控制版本、限流和监控 |
| 凭据 | `Authorization: Bearer …` | 示例只从 `ARK_API_KEY` 读取方舟密钥。不要将其他供应商的密钥交给方舟 |
| 业务选择 | `Runtime::model("ark-text", provider)?` 和 `Agent::builder("support").model("ark-text")` | Agent 根据别名选择。模型轮次、工具参数及检查点均无需保存凭据和地址 |

同一地区另有 Anthropic 兼容前缀 `https://ark.cn-beijing.volces.com/api/compatible`。如需该协议，单独检查版本头、鉴权和消息块。目前 Toma 的 Anthropic 适配器只接收纯文本。

## 首次验证

在授权环境中安全注入 `ARK_API_KEY` 和 `ARK_MODEL`。后者是本示例选择的环境变量名。确认账户权限与费用后再运行。

```bash
cargo run --locked -p toma-openai --example ark -- --live
```

[示例](../../integrations/providers/openai/examples/ark.rs)使用北京区 Responses 发送一条合成测试指令，要求只回答 `TOMA_OK`，输出预算 1024 tokens。成功时只打印 `ark responses text=ok`。它不会读取 `OPENAI_*`，也不会发送工具、文件或真实业务数据。缺少参数或配置时在本地停止。未获得预期文本时应分别排查权限、响应结构、模型输出及思考消耗的额度。

## 分步验收

| 阶段 | 核对内容 | 失败处理 |
| --- | --- | --- |
| 普通文本 | 先用上面的示例。核对模型版本、`status=completed`、文本、实际存储状态和用量。Toma 发送 `store:false`，由宿主重放历史 | 方舟文档给出的存储默认值为 true。不得把关闭响应存储等同于关闭所有缓存或平台日志 |
| 多轮与工具 | 以一个只读查询开始。用 `function_call.call_id` 关联 `function_call_output`，保留调用及结果。验证第二轮答案，再测多个工具。核对 `strict` 与 `parallel_tool_calls` 是否被目标接入点接受且生效 | 禁止以输出项 `id` 替代 `call_id`。如需回传思考项，当前无状态适配器会拒绝携带推理项的工具回复。不得丢弃所需上下文继续执行 |
| 流式 | 对照普通结果，核对 SSE 事件名称、顺序号、输出项 ID、函数分片和完整终态。测试截断、取消与错误 | 方舟文档描述流以 `[DONE]` 结束。Toma Responses 在 `response.completed` 核对完整结果。只有结束标记无法证明工具参数已完整，不允许派发 |
| 业务 | 针对已通过前述测试的同一模型版本，按[业务验收指南](../../examples/business-acceptance/README.md)执行三领域检查。记录脱敏的请求标识、版本、耗时、实际用量和费用 | 401/403 先查权限，429 先查限流。拒绝自动重放工具或跨供应商重发。核对销售幂等、教育引用、编程沙盒三项结果 |

方舟与 OpenAI 的协议兼容度需要按接口、模型版本和功能组合记录。特别是 `max_output_tokens` 包含思考消耗。Toma 当前会在有指令时发送 `instructions`，方舟文档说明该字段与显式缓存有兼容限制。首版不使用 `previous_response_id` 或显式缓存。

## 多轮推理的设计边界

方舟的[Agent 调用说明](https://console.volcengine.com/ark/region:cn-beijing/docs/agent-model-invocation-practice)区分多种推理状态格式。同一模型换版本也可能改变要求。当前 [ModelRequest](../../crates/toma-model/src/lib.rs) 只有指令、历史和工具，[Turn](../../crates/toma-core/src/lib.rs) 没有放置供应商续接状态的字段。单纯替换地址不能解决这类模型的多轮调用。

建议先用无需回传推理项的模型版本验收工具，再按数据授权范围选择一种方式。

- **宿主维护历史**。保留 `store:false`。对需要密文回放的模型，将原始推理项 ID、`encrypted_content` 和顺序存入仅适配器可读的续接状态。下一轮按原顺序重放最近一条用户消息后的全部推理项、函数请求及结果。仅有摘要时不能恢复密文。该状态不进入工具参数、预览或审计正文。
- **方舟维护历史**。只有在允许云端存储时，才新增显式的 `store:true` 与 `previous_response_id` 选项。续接句柄须绑定作用域、会话和接入点，具备过期和撤销处理。禁止在句柄过期后静默重放已执行过的动作。

两种方式均为后续设计。若要实现，先在模型边界增加可选的续接状态输入与输出，并让检查点同时保存经授权的状态引用。一个 Provider 可同时服务多个会话，不能在实例上缓存一个全局的“上一次回复”。目前的[离线反例](../../integrations/providers/openai/src/responses/tests.rs)验证了携带推理项的工具回复和未完成就收到 `[DONE]` 的函数流均不会交给运行时执行。

## 何时增加专用实现

1. **仅地址、模型和密钥变化**。继续用现有适配器和独立别名。选择 Chat 时还要验证 `developer` 角色、`store`、`max_completion_tokens` 和工具消息是否受支持。
2. **需要方舟特有参数或事件转换**。在 `integrations/providers` 内实现方舟专用配置和编解码，复用共享传输。仅开放已验证的类型化选项，例如按模型支持范围设置 `thinking.type` 或 `reasoning.effort`，不允许任意 JSON 覆盖地址、鉴权、工具或预算。
3. **需要供应商状态、内置工具或多模态**。再引入独立的 `ModelProvider` 实现和专项测试。续接状态需绑定租户、会话、模型版本及接入点。禁止把远端内置工具视为本地已授权动作。Runtime 继续负责审批、预算、工具派发及沙盒，避免按域名分支。

## 方舟官方依据

- [产品简介](https://console.volcengine.com/ark/region:cn-beijing/docs/product-overview?projectName=default)与[兼容 OpenAI SDK](https://console.volcengine.com/ark/region:cn-beijing/docs/compatible-with-openai-sdk)
- [模型接入常见问题](https://console.volcengine.com/ark/region:cn-beijing/docs/go-live-faq)说明协议地址与推理接入点 ID
- [创建 Response](https://console.volcengine.com/ark/region:cn-beijing/docs/create-model-responses-api)与[文本生成](https://console.volcengine.com/ark/region:cn-beijing/docs/responses-api-text-generation)
- [Responses 工具调用](https://console.volcengine.com/ark/region:cn-beijing/docs/responses-api-tool-calling)、[Chat 函数调用](https://console.volcengine.com/ark/region:cn-beijing/docs/function-calling)与[迁移至 Responses API](https://console.volcengine.com/ark/region:cn-beijing/docs/responses-api-migration)
