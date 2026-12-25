# 激活技能正文

使用 SkillCatalog 从示例目录发现并按需加载 SKILL.md，预览送入离线模型的指令。技能不能添加工具权限。不要在生产环境打印完整指令。

从仓库根目录运行 `cargo run --locked -p toma --example skill-agent`。参见[示例源码](main.rs)。

## 单独接入参考资料

示例还显式读取 [status.md](summary/references/status.md)，用 v1 和片段名 status 标识经审核的内容。模型收到的用户输入包含来源 skill:summary。示例在本地验证这段材料未进入系统指令，工具列表保持为空，终端只显示技能正文预览。

宿主可选择只加载正文或只登记参考资料。参考资料不会激活技能。更新内容需重新核对来源与版本。详见[接入指南](../../docs/guides/README.md)第 36 节及[权限与路径测试](../../crates/toma/tests/skill_reference.rs)。
