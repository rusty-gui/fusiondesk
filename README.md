# FusionDesk

**PixPin 级截图/贴图 + Pot 级划词翻译，装进一个空载目标 10–18 MB 的微内核里。**

FusionDesk 把截图、贴图、OCR、划词翻译、JS 插件与自定义皮肤做成「微内核守护进程 + 按需子进程池」：重型模块（OCR、录屏、WebView UI）只在用时启动，闲置超时直接退出进程，由操作系统 100% 回收物理内存。没开启的功能不占内存、不抢热键、不装钩子。

> 状态：**v1.2.0（M1–M5 + 审查修复 + 苹果风动效）**，见 [docs/m5.md](docs/m5.md)。内存与延迟数字为设计目标，待 Windows 实测，不作实测宣称。

## 为什么多进程

`drop()` / `delete` 不等于把内存还给操作系统：堆碎片与 WebView 进程树会长期扣留物理页。把重型、低频模块拆成独立子进程，闲置退出即毫秒级 100% 回收——这是本项目全部内存预算的地基。

## 内存预算（Linux core 空载 RSS 实测约 3 MB；Windows 待实测）

| 状态 | 存活进程 | 目标 RSS |
|---|---|---|
| 待机（仅 core） | fusion-core | 10–18 MB |
| 划词翻译空闲 | core + 取词钩子 | 12–20 MB |
| 翻译弹窗中 | + ui（WebView）+ plugin（QuickJS） | 75–140 MB，关窗闲置后回落 |
| 截图/标注中 | + capture（原生，无 WebView） | 30–55 MB |
| 离线 OCR 中 | + ocr（ONNX + PP-OCR） | 180–320 MB 峰值，闲置退出归零 |
| 长截图/录屏 | + media（FFmpeg） | 80–160 MB 峰值，导出后退出 |

## 架构

单二进制多角色（`fusiondesk --role=core|capture|ocr|media|plugin|ui`），共享只读代码段，也避免多 exe 触发杀软启发式。

- **控制面 IPC**：32 字节固定帧头 + JSON/MessagePack，Windows Named Pipe / Unix Domain Socket
- **数据面 SHM**：4K 截图（31.6 MB BGRA）走共享内存零拷贝，0 次 Base64、0 次落盘、0 次整图拷贝
- **防孤儿**：Windows Job Object（`KILL_ON_JOB_CLOSE`）/ Linux `PR_SET_PDEATHSIG` / IPC 管道 EOF 三重保险
- **本地 HTTP RPC**：`127.0.0.1:60828`，兼容 Pot 路由（`/selection_translate`、`/ocr_recognize`…）并扩展 `/capture`、`/feature/enable`、`/theme/set` 等
- **功能开关 DAG**：19 个 FeatureId 声明依赖与资源等级；关闭即卸载热键/钩子、取消在途任务、引用计数归零则回收 Worker
- **统一皮肤 Token**：一份 `tokens.json` 同时喂原生覆盖层与 WebView（CSS 变量），`.fskin` 禁脚本、CSS 清洗防外链

完整方案见 [docs/architecture.md](docs/architecture.md)。

### M1 取舍说明

- core 用 **std 单线程 + 一连接一线程** 而非 tokio：RPC 是极低频小请求，std 方案常驻更小、依赖更少；热键/托盘的原生实现随 M2 capture 一起落地，M1 先把状态机与 teardown 逻辑做对并测透。
- 依赖只有 serde/serde_json（+ Windows 下 windows-sys）。

## 路线图与验收

| 里程碑 | 内容 | 硬验收 |
|---|---|---|
| **M1** ✅ | 微内核、功能开关、IPC/SHM 骨架、皮肤 Token 引擎 | CI（Windows+Linux）全绿；空载 RSS <18 MB（待实测）；强杀 core 无残留子进程 |
| **M2** ✅ | 极速截图/贴图/标注 + 皮肤双端热更 | 热键→冻结层 <35 ms（待实测）；换肤双端同步机制已备 |
| **M3** ✅ | 划词翻译 + QuickJS `.potext` 插件 + 按需 WebView | 关窗 45 s 后总内存回落 <20 MB（待实测）；截图直译零落盘（管线已测） |
| **M4** ✅ 本版 | 三级 OCR、贴图选字、自动马赛克、TTS | OCR 闲置退出后物理内存 100% 归还（待实测）；PP-OCR 解码下一迭代 |
| **M5** ✅ 本版 | 滚动长图、录屏、皮肤编辑器、PP-OCR 解码 | 瓦片溢写防爆内存；无录制时 media 不启动；Windows 实测待 Gui |

## 开发

```bash
cargo test --workspace
cargo run -p fusion-core          # 启动 core，监听 127.0.0.1:60828
curl http://127.0.0.1:60828/health
curl http://127.0.0.1:60828/feature/list
curl "http://127.0.0.1:60828/feature/disable?id=ocr.local"
```

配置：`%APPDATA%/FusionDesk/features.json`（或 `$FUSIONDESK_CONFIG`），schema 见 docs。

## 参考与许可证

功能与交互参考 PixPin、Pot、ShareX、Flameshot 等同类软件的公开行为与文档，**只学方法、不复制代码**；Pot 为 GPL-3.0，其代码不进入本仓库。本项目 MIT，见 [LICENSE](LICENSE)。

## 动效（v1.2.0，苹果风）

- **规范**：spring `cubic-bezier(.34,1.56,.64,1)` 过冲回弹；时长分级 120ms 微交互 / 250ms 状态 / 450ms 弹窗；只动画 `transform`+`opacity`；Liquid Glass 毛玻璃（backdrop blur+saturate、半透明填充、发丝边框、多层柔影）。
- **WebView**（翻译窗/设置/皮肤编辑器）：按钮按压 squash（scale .96）回弹、hover lift、设置滑动 pill、卡片 staggered fade-rise 入场、弹窗从 .96 放大、骨架 shimmer、耗时数字滚动。
- **原生**（截图工具栏/贴图）：工具栏淡入上浮、hover 高亮交叉淡入、贴图 scale+淡入；16ms 定时器仅动画期间存在，**截图冻结路径零动画延迟**。
- **开关**：设置页「动效」全开/减弱/关，持久化到 features.json `motion_mode`；减弱=80ms 纯淡入，关=无动画；同时尊重系统 `prefers-reduced-motion`。皮肤 tokens.json 的 `motion` 段可覆盖曲线/时长/按压 scale/stagger/毛玻璃参数，皮肤编辑器有动效滑杆。

## 使用说明（v1.2.0）

下载 Release 的 `fusiondesk-portable.zip` 解压，运行 `fusiondesk.exe`（core 常驻托盘）。
热键：截图 Ctrl+Alt+A、划词翻译 Alt+D、截图翻译 Alt+S、皮肤急救重置 Ctrl+Shift+Alt+R（以 features.json 为准）。
本地 RPC：`http://127.0.0.1:60828/health`、`/feature/list`、`/selection_translate`、`/capture`、`/theme/set?id=default-light`。
皮肤：`skins/` 内置深/浅两套；设置页皮肤编辑器可改色板并导出 `.fskin`。
OCR/录屏重型模块按需启动、闲置退出；PP-OCR 模型与 FFmpeg 均为 sidecar 按需下载 + SHA-256 校验，不在安装包内。
配置示例见 `fusiondesk.ini.example`。任何 API key 只由用户运行时自备，仓库与程序内无内置 key。
