<p align="center"><img src="assets/banner.svg" alt="FusionDesk" width="100%"></p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows%20x64-2563eb" alt="Windows x64">
  <img src="https://img.shields.io/badge/Rust-microkernel-orange" alt="Rust">
  <img src="https://img.shields.io/badge/license-MIT-green" alt="MIT">
  <img src="https://img.shields.io/github/v/release/rusty-gui/fusiondesk" alt="Release">
</p>

# FusionDesk

**一个常驻托盘的桌面效率工具：截图、贴图、OCR、划词翻译、滚动长图与录屏，全部装进微内核 + 按需子进程。**

重型模块只在用时启动，闲置超时直接退出进程，由操作系统回收物理内存。没开启的功能不占内存、不抢热键、不装钩子——功能开关由你掌控。

## ✨ 功能亮点

| | |
|---|---|
| 📸 **极速截图** | 区域/窗口吸附（Tab）、放大镜取色（HEX/RGB）、方向键微调、标注（画笔/矩形/箭头/马赛克/填充/文字）、撤销重做 |
| 📌 **贴图** | 剪贴板图片/文本贴到桌面最前，滚轮缩放、Ctrl+滚轮透明度、阴影与圆角、贴图内 OCR 选字复制 |
| 🔤 **OCR 与识别** | Windows 本地 OCR、二维码/条码解码、自动马赛克（手机号/邮箱/身份证/银行卡）、整图翻译覆盖原文、截图库归档 |
| 🌐 **划词翻译** | 选词即译、截图翻译、输入翻译（15 种目标语言）、中英自动互译、多服务并行、**离线中英全文翻译（本地 CPU，无需联网）**、JS 插件 |
| 🪟 **悬浮翻译窗** | 置顶、透明度滑杆、拖动标题栏、原文显隐，紧凑不挡视线 |
| 🎬 **长图与录屏** | 滚动拼接长截图（F8 追加/F7 撤销/F9 导出）、区域/桌面录屏 MP4·GIF·WebP |
| 🎨 **皮肤** | 深/浅主题、皮肤编辑器实时预览、`.fskin` 皮肤包导入导出、圆角与阴影可调 |
| ⌨️ **快捷键** | 16 个动作可视化改键，冲突检测，失败保留原绑定 |
| 🔒 **隐私优先** | OCR 本地运行；在线翻译默认需确认才发送；本地 RPC 带 token 认证；无遥测、无内置 API key |

## 🚀 快速开始

1. 从 [Releases](https://github.com/rusty-gui/fusiondesk/releases) 下载便携包，解压。
2. 运行 `FusionDesk.exe`（需要 Microsoft Edge WebView2，Win10/11 通常自带）。
3. 蓝色 F 图标出现在托盘；左键打开设置，右键查看全部动作。
4. 截图拖选区域，工具栏里贴图（P）/ 复制（C）/ 保存（S）/ 标注。

完整使用说明见 [docs/windows-pro.md](docs/windows-pro.md) 与 [docs/translation.md](docs/translation.md)。

## 🧠 为什么省内存

`drop()` 不等于把内存还给操作系统。FusionDesk 把 OCR、录屏、WebView UI、插件引擎拆成独立子进程：待机只有 core 常驻（Windows 实测约 13 MB 工作集，单次采样）；用时拉起 worker；闲置超时杀进程，物理内存归还；Job Object 保证 core 退出子进程全清。单二进制多角色（`--role=core|capture|ocr|media|plugin|ui`），截图走共享内存零拷贝，不落盘。

## 🏗 架构

```
fusion-core     托盘 / 热键 / 功能开关 DAG / 本地 RPC / 皮肤分发
fusion-capture  DXGI+GDI 截图 / 冻结层 / 标注 / 贴图
fusion-ocr      本地 OCR / 条码 / 马赛克 / TTS
fusion-media    滚动长图拼接 / 录屏编码
fusion-plugin   划词取词 / 并行翻译服务 / QuickJS 插件沙箱
fusion-ui       WebView2 设置与翻译窗（按需启动）
fusion-theme    皮肤 Token 引擎 / .fskin 包
fusion-shm      共享内存数据面
fusion-proto    IPC 协议与类型
```

细节见 [docs/architecture.md](docs/architecture.md)。

## 🛠 从源码构建

```powershell
cargo test --locked --workspace
cargo build --locked --release -p fusion-core --features webview
```

## 📜 版本迭代

见 [CHANGELOG.md](CHANGELOG.md)：v1.0 全功能 → v1.1 安全与生命周期审查 → v1.2 动效 → **v1.3 Windows 深度打磨**（悬浮翻译窗、快捷键编辑器、窗口吸附、取色、条码、录屏工作流）。

## 📄 许可证

MIT，见 [LICENSE](LICENSE)。所有 API key 由用户运行时自备，仓库与程序内无内置 key。
