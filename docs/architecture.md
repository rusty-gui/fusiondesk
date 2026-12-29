# FusionDesk 架构方案要点

> 本文件保存项目发起人（Gui）给出的完整架构方案要点，作为 M1–M5 的施工依据。
> 原始方案的核心矛盾：PixPin 级毫秒截图/贴图/录屏（原生 GPU、低延迟）+ Pot 级划词翻译/并行接口/JS 插件（富排版、扩展生态）+ 自由开关模块与极限省内存 + 自定义皮肤。
> 解法：**微内核守护进程 + 按需子进程池 + 双端统一 Token 皮肤引擎**。

## 1. 路线选型

| 路线 | 空载常驻 | 截图延迟 | 生态 | 内存归还 | 结论 |
|---|---|---|---|---|---|
| 纯 Tauri/Electron | 100–250 MB | 中 | 极佳 | 否 | 不满足省内存 |
| 纯 C++20 + Qt6 | 35–60 MB | <30 ms | 弱 | 较差 | 移植成本高 |
| **Rust 微内核 + 按需子进程** | **10–18 MB（目标）** | **<25 ms（目标）** | 强（按需 WebView + QuickJS） | **是** | 采用 |

铁律：`drop()` 不归还物理页（堆碎片、WebView 进程树扣留）；重型低频模块独立子进程，闲置退出由内核 100% 回收。

## 2. 进程拓扑

单二进制多角色 `--role=core|capture|ocr|media|plugin|ui`：

- **core**（常驻）：托盘、热键、剪贴板监听、HTTP RPC `127.0.0.1:60828`（兼容 Pot 路由）、FeatureManager、皮肤分发、Reaper 看门狗。单线程运行时。
- **capture**（原生，无 WebView）：DXGI/WGC/ScreenCaptureKit 抓屏、混合 DPI 覆盖层、UIA/AX 探测、矢量标注、静态贴图、DWM Thumbnail 实时贴图、贴图 OCR 选字叠加。
- **ocr**：ONNX + PP-OCR、二维码、自动马赛克（正则校验 + 人脸聚类）、智能擦除（Telea/量化 LaMa）；懒加载单模型，Session 互斥。
- **media**：滚动长图（行差分 + 1D 梯度 + ZNCC + 回滚栈 + 2048px 瓦片）、FFmpeg 录屏/GIF/WebP、WASAPI 混音。
- **plugin**：多接口并发翻译（`服务名@uuid`）、流式 SSE、TTS、生词本；内嵌 QuickJS（rquickjs）跑 `.potext` 插件，内存上限 16 MB + 中断钩子。
- **ui**（按需 WebView/wry）：翻译卡片、设置、向导、皮肤编辑器；回收策略 strict/balanced(45s)/warm。

### IPC 与 SHM

- 控制面：Named Pipe / UDS（0600），32 字节帧头（magic `FUSN`、version、msg_type、req_id、payload_len、shm_id、flags）+ JSON/MessagePack。
- 数据面：共享内存（CreateFileMappingW / shm_open+mmap），`ShmImageHeader`（宽高/stride/像素格式/DPI/原子引用计数/色彩空间），截图→OCR 全程零拷贝。
- 防孤儿：Windows Job Object `KILL_ON_JOB_CLOSE`、Linux `PR_SET_PDEATHSIG`、IPC EOF 自退。
- IPC/SHM 命名拼用户 SID/UID，禁跨用户访问；管理员窗口 UIPI 限制给清晰提示。

## 3. 功能开关系统

19 个 FeatureId（见 `crates/fusion-core/src/features.rs` CATALOGUE）声明 DAG 依赖与资源等级。状态机：`Disabled → EnabledCold → Starting → Active → IdleGrace → Stopping`。运行期关闭执行五步硬清理：依赖联动、卸载钩子/热键、取消在途任务、Worker 引用计数归零则回收、隐藏入口。贴图打开时挂 pin 占位锁防误杀 capture。

`features.json` schema：`schema_version`、`active_preset`、`memory_profile`、`ui_keep_alive_secs`、`ocr_idle_unload_secs`、`media_idle_unload_secs`、`features{id:{enabled,hotkey,installed}}`。首次启动向导四预设：极简翻译（~12 MB）/ 极速截图贴图（~15 MB）/ 全能按需（~16 MB，推荐）/ 自定义（逐项显示闲置增量/峰值/下载体积）。

分发减重：Cargo feature flags 精简编译；主包 10–15 MB，重型资产（PP-OCR 模型、LaMa、FFmpeg）拆 `.fpack` 按需下载 + SHA-256 校验。

## 4. 融合流水线

1. 框选→零落盘原位直译（SHM→OCR→并发翻译→原位覆写或对照面板）
2. 贴图内拖选单词→翻译/发音/Anki
3. 长截图→自动打码/文档翻译
4. 统一 RPC 总线兼容 Pot 生态 + FusionDesk 扩展路由

划词取词三轨：热键模拟复制（剪贴板备份/恢复、序列号轮询、防死循环标志、IDE 黑名单）、X11 PRIMARY、外部工具 RPC。

三级 OCR：系统原生（零模型）→ ONNX PP-OCR（DirectML/CoreML，`EnableCpuMemArena(false)`）→ 云端兜底。选系统/云端时模型不用下载。

## 5. 皮肤引擎（.fskin）

ZIP 包：`manifest.json` + `tokens.json`（单点真相源）+ 可选 `overlay.json`/`custom.css`/`assets/`。core 解析校验（颜色格式、数值边界、对比度 WCAG >4.5:1 提示）→ 深合并默认 → IPC 广播 → WebView 注入 CSS 变量（无刷新）+ 原生端预编译 RGBA 缓存，下一 VSync 生效。材质对接 Win11 Mica/Acrylic、macOS NSVisualEffectView、Linux 降级纯色。安全：禁 JS、CSS 清洗外链、资源限皮肤目录防穿越、图片头校验防图片炸弹、单包 ≤10 MB。内置 Pure Flat 极简皮肤；急救热键一键重置。

## 6. 降内存清单（按收益）

1. 子进程空闲强杀（回收 150–400 MB）
2. core 单线程运行时（每进程省 5–15 MB）
3. WebView2 瘦身参数（省 20–40 MB）
4. 图像分块 LRU + PNG 溢写
5. mimalloc 激进 purge（长寿命 Worker）
6. ONNX 关内存池预占、限线程、Session 互斥
7. 编译裁剪 `opt-level=z + fat LTO + strip + panic=abort`（热点包单独 opt 3）
8. 字体/图标懒加载、系统字体优先
9. 不滥用 EmptyWorkingSet

冷启动平衡：capture 冷启 15–20 ms 可即用即退；WebView2 冷启 250–600 ms，用三档保活策略让用户选。

## 7. 路线图验收

M1 微内核+开关+IPC/SHM（空载 <18 MB 目标、强杀无残留）→ M2 截图贴图+皮肤双端（冻结层 <35 ms）→ M3 划词+插件+WebView（关窗 45 s 回落 <20 MB）→ M4 OCR/选字/马赛克（闲置 100% 归还）→ M5 长图/录屏/皮肤编辑器。

## 模型使用说明

设计评审可用 SCNet GLM-5.3-Flash（已接入并实测）；该 key 的其他模型（MiniMax-M4、DeepSeek 等）实测返回 402 余额不足，免费包只覆盖 GLM，不尝试调用、不编造。

## M1 设计评审记录（SCNet GLM-5.3-Flash，2026-12-30）

1. idle 杀进程致冷启动抖动 → 分级回收、LRU 热实例、阈值滞后防抖，p95 冷启动列 SLO 在 CI 压测（M3/M4 落实）。
2. SHM 生命周期无借用检查兜底 → 显式所有权握手：引用计数 + 版本化布局 + 魔术数校验 + 租约超时强制回收（M2 SHM 实现时落实）。
3. Feature DAG 组合爆炸 → 启动期静态校验拒绝非法组合（M1 已有环检测测试）、CI 按真实预设矩阵回归。
