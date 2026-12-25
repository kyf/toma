# 课程记忆纠正与删除

执行 `cargo run --locked -p toma-storage-sqlite --example lesson-memory`。使用临时 SQLite 文件和模拟时钟，不需要真实学生资料、网络或模型凭证。

```text
corrected=2 deleted=3 stale_rejected=true
```

[程序](main.rs)将受信测评结果绑定到学生、学期会话和复习用途。首次写入后重开数据库，从原修订号纠正级别。删除后再次重开，只能读取空值和修订号 3。仍携带旧修订号的纠正请求不会恢复内容。

示例用固定白名单演示候选审核。接入真实业务时要验证测评来源、版本、用途、敏感性、授权与保存期限。不要把模型提出的偏好直接写入。参见[接入指南](../../docs/guides/README.md)第 34 节与[存储契约测试](../../integrations/storage/sqlite/tests/facts.rs)。

## 交付前的复核

纠正后，示例把授权的课程原文与修订号 2 的级别放入同一个 512 字节输入。在同一作用域验证课程引用后删除级别。即使课程自身没有变化，再次用旧输入验证也会返回 Conflict，避免交付依据已删除记忆生成的回答。参见[多来源输入测试](../../crates/toma/tests/evidence.rs)。
