# Gemini 纯文本适配器

通过 `toma_gemini::Gemini::new("model-id", &key, 512)?` 构造，可接着调用 [`.with_base_url(...)?`](../README.md) 绑定受信接口前缀，再传给 `Runtime::new` 或登记为模型别名。固定 generateContent 路由，凭据放在 x-goog-api-key 请求头。设置 systemInstruction 和 maxOutputTokens。只接受单个 STOP 候选的纯文本片段。拦截、多候选、签名或混合内容均显式失败。

只支持文本问答。工具、流式、多模态和无法无损转换的历史均不支持。请求约束与使用边界见[共用传输](../text/README.md)。

执行 `cargo test --locked -p toma-gemini`，测试只构造请求并解析固定响应，不发送任何网络请求。尚未验证真实模型、令牌消耗和服务可用性。协议依据为 [Gemini generateContent](https://ai.google.dev/api/generate-content)。
