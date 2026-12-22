# WEX_Nexus

独立的能力连接服务。让人和程序发现、调用、观察和组合获准使用的能力。优先使用 Rust，协议保持语言中立。

**当前处于设计和接口研究阶段。** 仓库还没有可运行的服务。第一项验证是从独立客户端只读查询 WEX-SP，再把结果交给通用汇总工具。

- [接续工作与验收清单](docs/research/HANDOFF.md)
- [设计意图与第一轮验证 v0.3](docs/WEX_Nexus-design-intent.md)
- [首轮研究：沙盘读接口、能力组合与实例生命周期](docs/research/first-integration.md)

WEX_1 先提供网页交互空间。WEX-SP 保持独立，负责实验计算、队列和恢复。Nexus 不依赖完整 WEX 启动。DSH 仅供机制研究，不引入其源码、运行时或插件格式。
