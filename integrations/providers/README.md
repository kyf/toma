# 模型接入地址

宿主在构造联网适配器时选择协议、Base URL、模型标识和配套凭据。每个实例可独立设置 `.with_base_url(...)?`。沿用 `new(...)?` 会使用下表默认值，不读取进程环境。地址是 API 前缀，可含端口、租户路径和版本。Agent 入口追加表中后缀，OpenAI 宿主 API 按操作选择路径，末尾斜杠可省略。

| 适配器 | 默认 Base URL | 自动追加 |
| --- | --- | --- |
| [OpenAi](openai/README.md) | `https://api.openai.com/v1` | `/chat/completions` |
| [Responses](openai/README.md) | `https://api.openai.com/v1` | `/responses` |
| [Anthropic](anthropic/README.md) | `https://api.anthropic.com` | `/v1/messages` |
| [Gemini](gemini/README.md) | `https://generativelanguage.googleapis.com/v1beta` | `/models/{model}:generateContent` |
| [Ollama](ollama/README.md) | `http://127.0.0.1:11434` | `/api/chat` |

例如下列两个实例分别请求 `/ai/v1/chat/completions` 和 `/api/v3/responses`。宿主把第二个实例登记为别名，Agent 只选择该别名。调整接入点不需要改 Agent 的历史、工具或业务配置。

```rust
use toma::{Agent, Runtime};
use toma_openai::{OpenAi, Responses, ark::Ark};

let default = OpenAi::new(model, gateway_key)?
    .with_base_url("https://gateway.example/ai/v1")?;
let ark = Responses::new(ark_model, ark_key, 1024)?
    .with_base_url("https://ark.cn-beijing.volces.com/api/v3")?
    .ark(Ark::default());
let runtime = Runtime::new(default).model("ark-text", ark)?;
let agent = Agent::builder("support").model("ark-text").build()?;
```

## 传输约束

- 仅使用受信宿主配置。自定义网关会收到本实例的凭据、历史和可见工具信息。按目标隔离密钥，检查允许发送的数据。不要从模型结果、用户输入或不受信 TOML 接受 URL。
- 远端使用 HTTPS。HTTP 仅允许回环 IP 和固定解析到回环的 localhost。拒绝 URL 内的用户名、密码、查询参数、片段及含路径穿越的前缀。无效配置返回脱敏的配置错误，不切换到默认服务。禁用系统代理、重定向及自动重试。
- 自定义地址只改变传输目标。鉴权头、消息格式、输出限制与解析规则由协议决定。工具、流式、思考内容等能力还需逐个模型核验。离线 Echo 和 Scripted 不建立网络连接。
- 仅显式调用 `OpenAi::from_env()?` 或 `Responses::from_env(1024)?` 时读取 `OPENAI_MODEL`、`OPENAI_API_KEY` 和可选的 `OPENAI_BASE_URL`。未设置地址时使用默认值，空值会报错。多接入点应用应分别构造实例。

[火山方舟接入方案](../../docs/guides/volcengine-ark.md)说明北京区的协议、接入点 ID 和验收顺序。

## 离线验证

```bash
cargo test --locked -p toma-text-transport -p toma-openai -p toma-anthropic -p toma-gemini -p toma-ollama
```

[地址校验](text/src/endpoint.rs)覆盖多级路径、端口、斜杠、IPv4、IPv6 和错误脱敏。[回环网关](openai/tests/base_url.rs)接收两种 OpenAI 协议的普通和 SSE 请求，核对路径、密钥隔离、输出上限及重定向拒绝。其他三个适配器在发送前核对构造的 HTTP 请求。
