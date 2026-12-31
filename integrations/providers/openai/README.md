# OpenAI 模型接入

Toma 提供两个入口。需要 Agent 执行本地工具时，把 `Responses` 或 `OpenAi` 注册到 Runtime。需要供应商托管工具、完整输出项、用量或会话资源时，宿主显式调用 [api()](src/api.rs)。二者共用本实例的密钥和[接入地址](../README.md)，不自动切换协议、重试或跟随重定向。

## Agent 接入

```rust
use toma::{Agent, ContentPart, ImageDetail, MediaSource, Runtime, Scope};
use toma_openai::{Continuation, Responses};

let provider = Responses::from_env(2048)?
    .continuation(Continuation::PreviousResponse);
let runtime = Runtime::new(provider);
let agent = Agent::builder("reader").instructions("只回答图片中可见的事实。").build()?;
let mut session = runtime.session(&agent, Scope::new("tenant", "user", "thread")?, 8)?;
let first = session.send_parts(vec![
    ContentPart::Text("图片中有哪些商品？".into()),
    ContentPart::Image {
        source: MediaSource::FileId(file_id),
        detail: ImageDetail::High,
    },
]).await.output?;
let second = session.send("哪种商品的数量最多？").await.output?;
```

上述示例显式授权 OpenAI 存储响应。避免把敏感图片或签名 URL 发给未获授权的服务。图片、音频和文件会消耗上下文，宿主的估算器应覆盖媒体与续接历史。响应链不会免除历史输入费用。

- `new` 只用显式参数。`from_env` 读取 `OPENAI_API_KEY`、`OPENAI_MODEL` 和可选的 `OPENAI_BASE_URL`。默认前缀为 `https://api.openai.com/v1`。版本放在前缀内。
- 普通文本继续使用 `run`、`run_stream`、`send`。多模态使用 `run_parts`、`run_parts_stream`、`send_parts`、`send_parts_stream`。新增的 `Turn::UserParts` 需要下游穷举匹配代码补充分支。未声明支持的提供商会提前失败。
- 有序内容由 [ContentPart](../../../crates/toma-core/src/lib.rs) 表示。[编码器](src/content.rs)将字节转换为对应的 Base64 格式。不会打开本地文件或自行下载 URL。Chat 支持文本、图片 URL 或字节、WAV/MP3 字节、文件 ID 或字节。Responses 还支持图片 ID、音频 ID、文件 URL 和托管视频文件引用。须选择支持对应模态的模型。
- `Responses::new(model, key, max_output_tokens)?` 必须指定正数输出上限。`OpenAi::new(model, key)?.max_completion_tokens(512)?` 为 Chat 设置可选上限。通过 `option` 设置[允许的调优字段](src/options.rs)，例如 Responses 的 `reasoning`、`prompt_cache_key` 和 `prompt_cache_retention`。两种协议的 `json_schema(name, schema)?` 均按严格格式发送。宿主仍需验证最终结果。
- Chat 的 Agent 接口接受单个文本或单个函数。Responses 用 `strict_functions()` 显式要求严格函数参数，用 `allow_batches()` 启用 2 至 32 个函数的批次。默认串行，宿主可选择[只读并发](../../../docs/architecture/codex-runtime.md)。批次限非持久化默认 ToolLoop。部分执行不能回滚。写操作仍需审批。
- 流式预览仅输出可见文本。Chat 要求合法 finish_reason 和结束标记，Responses 核对 `response.completed` 的消息、函数标识及参数。缺失终态、截断、拒答、重复 JSON 键、混合动作或超过 4 MiB 的 Agent 响应都会失败。

Chat 与 Responses 将完成请求的输入、输出、缓存命中和推理 Token 写入运行事件。Chat 流式用量需显式调用 `include_stream_usage()`。通过 `report.token_usage()?` 读取汇总，缺少用量时返回 None。供应商报告不触发自动扣款或退还预留。

## Responses 续接

| 模式 | 请求行为 | 适用边界 |
| --- | --- | --- |
| `Stateless`（默认） | `store:false`，重放可见历史 | 不能无损恢复的推理与工具组合会被拒绝 |
| `Replay` | `store:false`，请求加密推理项，按原顺序回放完整输出、阶段标识和增量输入 | 缺少必须的加密内容或 ID 时停止，不用摘要代替 |
| `PreviousResponse` | `store:true`，按链发送 `previous_response_id` 与增量输入，每轮重发 instructions | 仅在获准存储响应且服务支持时开启。过期、失败时不自动重发 |

[状态](src/responses/state.rs)由单个 Session 持有。每次运行先暂存，交付成功才更新。不同会话可共享 Provider。清空、历史裁剪或历史前缀变化后按可见历史开始新链。普通 Session 默认跨轮只发送问答，可[按授权复用工具结果](../../../docs/guides/session-history.md)。重新编码时遇到不同轮次的重复调用 ID，成对重命名较早的调用和结果，保留最新 ID。工具回传期间如找不到匹配的调用记录则失败。清空本地历史不会删除已存储的远端响应。状态不进入审计、工具参数或持久化快照。持久动作检查点和自定义策略暂不接受续接模式。

自行使用模型接口时，为每个经认证的会话单独保管 `ModelState`，用 `generate_in` 或 `stream_in`，不能跨会话复用。普通的 `generate` 和 `stream` 没有状态参数，仅适用于 Stateless。

## 宿主直接调用协议

```rust
use serde_json::json;
use toma_openai::api::Operation;

let api = provider.api();
let response = api.call(Operation::Respond, json!({
    "input": "Summarize the latest public release notes.",
    "tools": [{"type": "web_search"}],
    "include": ["web_search_call.action.sources"],
    "store": false
}), &[]).await?;
let usage = &response["usage"];
```

这是受信应用入口。启用供应商托管的搜索、文件、代码、MCP 等工具可能传出数据、产生费用或直接造成远端操作。仅向它传入宿主审核的配置。它不调用 Toma 的工具注册表、审批、预算或输出校验，不应暴露给模型作为通用工具。

| 入口 | 能力 |
| --- | --- |
| `api.call(operation, body, query)` | 完整 JSON 请求和响应。创建 Chat 或 Responses 时默认注入当前模型及 `store:false`，可显式覆盖。其他提供商字段由宿主按协议传入，不继承 Agent 的调优或预算设置 |
| Responses | 创建、查询、取消、删除、列出输入项、计算输入 Token、压缩上下文。支持宿主显式指定后台执行、会话、工具选择和结构化输出等字段 |
| Chat Completions | 创建，列出、读取、更新、删除已存储的完成记录，查询消息 |
| Conversations | 会话创建、读取、更新、删除；项目列表、添加、读取和删除。conversation 与 previous_response_id 互斥 |
| 模型与文件 | 模型列表与详情，上传、下载、列出、查询和删除文件。另有嵌入和内容审核请求 |
| `api.stream(...)` | Responses、Chat SSE，以及按 starting_after 恢复已存储的 Responses 流。循环调用 `next_event()`，保留工具事件、用量、错误与不完整状态 |
| `api.socket()` | Responses WebSocket，支持 `create`、`send_event`、`next_event`、`close`。宿主用 stream_id 分流、用 previous_response_id 指定前驱，显式管理失败和重连 |

无请求体用 `Value::Null`，分页等参数用 `&[("limit", "10")]`。HTTP 非成功状态只返回脱敏错误。成功 JSON 或事件仍需检查协议内的 status、error、refusal 和 incomplete_details。宿主 JSON、SSE 总量及文件传输上限为 64 MiB。HTTP 单次请求超时 60 秒，长任务可用后台创建后查询。WebSocket 连接和每次读写分别限制 60 秒。

这里的范围是模型调用与相邻会话、文件接口。实时语音 Realtime、训练、管理、独立媒体生成服务等有各自的 API。运行时只执行明确支持的动作，新的原始 JSON 字段不会自动成为可执行能力。

## 验证与依据

`cargo test --locked -p toma-openai` 使用合成协议样本、本机 HTTP 和 WebSocket。经授权后可运行 `cargo run --locked -p toma-openai --example responses -- --live` 测试普通和流式文本，可能计费。参见[方舟差异与验证](../../../docs/guides/volcengine-ark.md)。

核对日期为 2026-12-29。参见官方 [Responses](https://developers.openai.com/api/reference/typescript/resources/responses)、[Chat](https://developers.openai.com/api/reference/typescript/resources/chat)、[Conversations](https://developers.openai.com/api/reference/typescript/resources/conversations)、[图像](https://developers.openai.com/api/docs/guides/images-vision/)、[推理状态](https://developers.openai.com/api/docs/guides/reasoning)、[WebSocket](https://developers.openai.com/api/docs/guides/websocket-mode/)。
