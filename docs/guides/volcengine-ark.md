# 火山方舟接入与验证

## 结论

截至 2026-12-29，Toma 的 [OpenAI 适配器](../../integrations/providers/openai/README.md)可以复用方舟的 Chat Completions 和 Responses 协议。只换 Base URL 适合两端字段完全相同的请求。需要思考控制、显式缓存和视频等差异时，在同一适配器上启用 [Ark 配置](../../integrations/providers/openai/src/ark.rs)。不根据域名猜测协议，也不在失败后切换账户或重发工具。

当前证据来自官方文档、合成报文和本机网关。没有调用真实模型。不能承诺所有方舟模型、版本、推理接入点或供应商工具均兼容。方舟官方还说明向量模型不支持直接使用 OpenAI API，Responses 对部分接入方式有限制。不能由文本成功推断其他接口或模型成功。

## 接入

```rust
use toma::{Agent, Runtime};
use toma_openai::{Continuation, Responses, ark::{Ark, BEIJING}};

let provider = Responses::new(ark_model, ark_key, 2048)?
    .with_base_url(BEIJING)?
    .ark(Ark::default())
    .continuation(Continuation::Replay);
let runtime = Runtime::new(provider);
let agent = Agent::builder("support").build()?;
let mut session = runtime.session(&agent, scope, 8)?;
let answer = session.send("请用一句话解释多轮对话。").await.output?;
```

- 北京前缀为 `https://ark.cn-beijing.volces.com/api/v3`，无需再拼 `/v1`。适配器追加 `/responses` 或 `/chat/completions`。选择已开通的 Model ID 或推理接入点 ID（`ep-…`），按环境和版本记录。
- 仅使用该服务专属凭据。启用 `.ark(...)` 不会修改地址或密钥。Chat 用 `OpenAi::new(model, key)?.with_base_url(BEIJING)?.ark(Ark::default())`。多服务应用用 `Runtime::model` 和 Agent 别名隔离实例。
- 需要方舟显式缓存时，只有在获准存储并接受费用后，才把上面的两项改为 `.ark(Ark::default().explicit_cache()).continuation(Continuation::PreviousResponse)`。可按支持情况通过 `.thinking(true)` 或 `.thinking(false)` 控制思考。未配置时沿用模型行为。

## 按能力验收

| 能力 | 当前实现与离线检查 | 真实接入点还需验证 |
| --- | --- | --- |
| 普通对话 | Chat 模式将首条 developer 指令写成 system 并省略 store。Responses 默认明确发送 store=false | 角色、输出上限、存储策略和用量。思考会占用输出额度 |
| 流式与函数 | SSE 检查完整终态，函数按 call_id 回传。方舟 Responses 省略 parallel_tool_calls 和非严格的 strict，拒绝强制 strict。Runtime 仍检查批量权限 | 事件顺序、截断、参数分片、工具可用性、是否返回并行调用。不能只看结束标记 |
| 推理回放 | Replay 在本地保留输出项原序、推理项 ID 和 encrypted_content，方舟不主动发送 OpenAI 专用 include。缺少所需状态会停止。Chat 无法保留推理数据时先拒绝工具调用 | 验证具体版本是否返回密文、明文或仅摘要。只返回摘要时不能重建密文 |
| 服务端续接 | PreviousResponse 显式设置 store=true，后续携带 previous_response_id 和增量输入。会话清空、历史裁剪或前缀变化后重新建链 | 校验可用期限、权限、存储和删除。过期不自动重试，清空本地记录不会删除远端响应 |
| 显式缓存 | 需选择服务端续接。写入 caching.type=enabled，首轮把指令放入 system 消息，后续复用，不与顶层 instructions 混用。拒绝链中改变指令 | 核对模型资格、缓存命中量、计费与到期行为。隐式缓存另行核对 |
| 图片与其他媒体 | 统一 ContentPart。方舟 Responses 的视频使用 input_video（URL、字节或文件 ID），OpenAI 使用 input_video_reference。方舟也可传音频 URL | 按模型测试图片识别、清晰度、格式、时长、文件 ID 权限和地域 |
| 托管工具与其他服务 | 受信宿主可通过 provider.api() 发送原始 JSON 并读取完整事件。此路径不自动转换 Ark 字段，也不派发本地工具 | 搜索、代码、联网、MCP 等托管工具按方舟各自协议单独审核。不能推断 Conversations、WebSocket 或嵌入等服务互通 |

普通 Session 跨轮只保留成功的用户和回答。中间工具消息在当轮内参与续接，跨轮历史发生变化会重建上下文。不要跨租户共享 ModelState。持久化检查点和自定义策略暂不启用续接。更完整的边界见[会话状态](../../integrations/providers/openai/src/responses/state.rs)。

## 验证命令

`cargo test --locked -p toma-openai` 无需密钥。[回环测试](../../integrations/providers/openai/tests/base_url.rs)覆盖两种配置的相同工具循环、缓存指令、会话隔离与回滚等。

真实验证会产生费用。安全注入 `ARK_MODEL` 和 `ARK_API_KEY` 后，先用[单次探针](../../integrations/providers/openai/examples/ark.rs)做普通 Responses 请求。再按需选择[独立探针](../../integrations/providers/openai/examples/compatibility.rs)，每次运行一个场景。对照 OpenAI 时，将第二个示例的参数 ark 换成 openai，使用独立的 `OPENAI_MODEL` 和 `OPENAI_API_KEY`。探针固定使用各自官方地址，不读取自定义网关配置。

```bash
cargo run --locked -p toma-openai --example ark -- --live
cargo run --locked -p toma-openai --example compatibility -- --live ark chat
cargo run --locked -p toma-openai --example compatibility -- --live ark stream
cargo run --locked -p toma-openai --example compatibility -- --live ark image
cargo run --locked -p toma-openai --example compatibility -- --live ark tools
```

图片是内嵌纯色方块。工具场景只检查无参数的 lookup 调用并在内存中构造合成结果。需另外授权远端存储的双轮场景使用 `--live ark stored`，会保留远端响应，不启用显式缓存。探针只打印通过标记。未得到指定文本也会失败，应先区分模型偏离指令、权限、用量和协议错误。

通过功能检查后，按[业务交接指南](../../examples/business-acceptance/README.md)验证同一模型版本。记录地区、模型与版本、接口、脱敏的请求标识、终态、耗时、实际用量和费用。注意业务示例使用自己的 Provider 配置，不会通过 Base URL 自动启用 Ark。

## 方舟官方依据

- [兼容 OpenAI SDK](https://console.volcengine.com/ark/region:cn-beijing/docs/compatible-with-openai-sdk)与[模型接入常见问题](https://console.volcengine.com/ark/region:cn-beijing/docs/go-live-faq)
- [创建 Response](https://console.volcengine.com/ark/region:cn-beijing/docs/create-model-responses-api)、[Agent 调用实践](https://console.volcengine.com/ark/region:cn-beijing/docs/agent-model-invocation-practice)与[上下文缓存](https://console.volcengine.com/ark/region:cn-beijing/docs/context-cache)
- [Responses 工具调用](https://console.volcengine.com/ark/region:cn-beijing/docs/responses-api-tool-calling)与[Chat 函数调用](https://console.volcengine.com/ark/region:cn-beijing/docs/function-calling)
