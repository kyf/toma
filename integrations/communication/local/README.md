# 进程内消息

[LocalRouter](../../../crates/toma-communication/src/lib.rs) 通过有界 Tokio 通道提供名字绑定、请求、回复和背压。宿主按租户分别创建 Router。发送者由已绑定的 Mailbox 决定。消息 ID 只在同一个 Router 实例内唯一。当前消息为文本，最大 64 KiB，关闭邮箱会注销地址。

[示例](../../../examples/multi-agent/main.rs)展示宿主协调下的请求回复。收件箱没有持久化、重投递、网络认证或团队级预算管理。
