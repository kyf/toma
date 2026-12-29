# Anthropic 纯文本适配器

通过 `toma_anthropic::Anthropic::new("model-id", &key, 512)?` 构造，可接着调用 [`.with_base_url(...)?`](../README.md) 绑定受信接口前缀，再传给 `Runtime::new` 或登记为模型别名。请求使用 2026-10-21 版本、Bearer 凭据、顶层 system 和 max_tokens。仅接收 end_turn 的单个纯文本块，拒绝工具调用、引用和额外的思考块。

只支持文本问答。工具、流式、多模态和无法无损转换的历史均不支持。请求约束与使用边界见[共用传输](../text/README.md)。

执行 `cargo test --locked -p toma-anthropic`，测试只构造请求并解析固定响应，不发送任何网络请求。尚未验证真实模型、令牌消耗和服务可用性。协议依据为 [Anthropic Messages](https://platform.claude.com/docs/en/api/messages/create)。
