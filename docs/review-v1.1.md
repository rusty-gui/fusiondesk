# FusionDesk v1.1 全面审查

审查者：Xin 主审 + DeepSeek 代码评审（成功一次）+ GLM-5.3-Flash 设计评审（返回空内容，未采用）。
Gui 指定的「GPT 6.3 Astra」我们没有接入，如实标注，未假装调用。
方法：静态读源码 + 调用链追踪；测试存在只算 intended coverage，不算运行时证明。
指定文件实际路径：`Cargo.toml`、`docs/architecture.md`、
`crates/fusion-core/src/main.rs`、`crates/fusion-ui/src/{lib.rs,pages.rs}`、
`crates/fusion-capture/src/windows.rs`、`crates/fusion-plugin/src/lib.rs`、
`crates/fusion-core/src/plugin_client.rs`，全部存在。

## 1. 端到端能力矩阵

### Verified by reading（代码存在且接线，非运行时验证）
- 截图：DXGI 主输出 + GDI 兜底、冻结 overlay、拖拽选区、Esc/右键取消
  （`fusion-capture/src/windows.rs::capture_virtual_screen/run_capture_flow/overlay::wnd_proc`）
- 贴图：置顶/拖动/缩放/透明度/双击关闭（`pin.rs::PinState` + `windows.rs::pin_window`）
- 标注纯逻辑：Rect/Arrow/Pen/Text/Mosaic + undo/redo + 栅格化（`annotate.rs`，UI 未接线）
- 划词取词算法、并行翻译调度、QuickJS 插件模块、皮肤 Token 引擎、
  Feature 状态机/DAG、SHM 引用计数、OCR 三级链、自动马赛克校验码、TTS
- 页面渲染 textContent 防 XSS（`fusion-ui/src/pages.rs`）

### Uncertain（需 Windows 实测）
- Overlay 可见性（WS_EX_LAYERED 未设属性）、键盘焦点、DXGI 首帧、
  混合 DPI 多屏、WebView 真机视觉与关窗内存回落、WinRT OCR 真机识别、
  PP-OCR 真模型、FFmpeg sidecar、剪贴板后端真机行为

### Missing / 断链（v1.1 补丁目标）
- P0 RPC 无认证：DNS rebinding 可读选区、GET 副作用可被跨源触发
  （`fusion-core/src/rpc.rs::parse_request/serve`）
- P0 capture 子进程 pid 永不回收，第二次截图被挡；pin 时无法再截图
  （`fusion-core/src/main.rs::run_core` worker_pids 只存 u32）
- P0 完成工具栏不存在，mouse_up 直接贴图；标注/复制/保存未接线
- P0 UI 命令假闭环：copy/tts/ui_mode/feature_* 只打日志，复制按钮乐观假反馈
  （`main.rs::handle_ui_ipc`、`pages.rs::translate_page/settings_page`）
- P0 持久化缺位：FeaturesFile::save 零调用，设置页显示默认值非真实配置
- P0 云 OCR 隐含 opt-in：默认 tiers 含 Cloud，填 key 后本地失败自动上传整图；
  mosaic 先上传再打码且 hits 回明文（`fusion-ocr/src/lib.rs/worker.rs`）
- P1 plugin 请求无超时、非幂等重试、取消在生产路径是死的
- P1 payload 多处无界：RPC header、plugin 行、SSE 累积、BMP 巨额分配、TTS 文本
- P1 剪贴板恢复静默丢失：跳过格式后 EmptyClipboard 回填、错误被吞、无序列号复核
- P1 滚轮 delta 未归一（一格撞缩放极限）、DXGI 右/下副屏静默截断、brush 泄漏

## 2. 最小补丁（依赖顺序，v1.1 落地）
A. core：RPC 认证/Host/Origin/限流超时、子进程 Child 所有权+回收+adopt、
   持久化单一事实源、plugin 超时与非幂等不重试、UI IPC 统一处理
B. capture：完成工具栏（贴图/复制/保存/取消，键盘/hover/disabled/error）、
   native 正确性小修、pin 键盘操作
C. ocr/ui：云 OCR 显式 opt-in、payload 上限、有界 pending、elapsed 计时；
   UI ack 状态、注入修复、token 化间距/目标尺寸/焦点态

## 3. UI 设计（语义 token）
- 桌面：翻译窗卡片纵排，原文区在上、引擎卡片在下；主操作（复制译文）
  右下、次操作（朗读/重试）左下；按钮 min-height 36px、padding 8/14、
  圆角 var(--radius-window)、间距 8/12/16 三档
- Overlay 工具栏：选区下方 8px，贴边翻转到上方；按钮 36px 高、图标+文字、
  hover 提亮、pressed 内陷、focus-visible 2px accent 环、disabled 40% 不透明
- 状态：loading 骨架+禁用重复触发；error 红字条保留编辑态可重试；
  成功反馈只在 ack 后显示
- 高 DPI：物理像素绘制、工具栏尺寸按 monitor scale 缩放、meta viewport；
  窄窗卡片单列、长文本滚动不撑窗
- 安全：动态文本只走 textContent，禁止 innerHTML

## 4. 隐私与生命周期检查
- 远程 OCR：显式 allow_cloud_fallback 开关默认关，目的地展示，首次开启确认
- 取消：有界 pending、busy 回报、kill+respawn 语义；disable 停 worker
- Payload：RPC 1MiB/413、header 16KiB、OCR 行 64MiB、BMP 64Mpx、TTS 2000 字
- 剪贴板：全有或全无恢复、序列号复核、错误上报（部分落地，见补丁清单）
- 线程：RPC 并发上限 16、读写超时；plugin 读超时杀进程重生
- Shutdown/reset：托盘退出先停子进程；皮肤急救重置保留

## 5. 内存与延迟测量计划（不承诺具体 RSS）
- 脚本：scripts/measure.ps1（Windows Get-Process）/ measure.sh（Linux /proc）
  测 core 冷启、截图首帧、OCR 单次、idle 退出前后 RSS 与耗时
- 回归用例：空载 RSS 相对基线 +20% 报警、热键→冻结层 p95、
  翻译关窗 45s 后进程数归零、OCR idle 90s 后 worker 退出、
  连续 20 次截图不泄漏句柄/内存单调增长检测
- 每 tier elapsed_ms 进 TierReport，翻译 elapsed 已有

## 编译与 Windows 手动测试清单
- [ ] cargo test workspace（CI Windows+Linux）
- [ ] 热键截图→工具栏贴图/复制/保存/取消，键盘 P/C/S/Esc，hover 高亮
- [ ] 关 pin 后再截图；pin 存在时再截图（多 pin）
- [ ] 副屏在右/下、混合 DPI、负原点多屏选区
- [ ] 划词翻译真机、剪贴板原内容恢复（含图片剪贴板）
- [ ] 设置开关重启后保持；复制按钮 ack 后才显示已复制
- [ ] 云 OCR 默认关：本地失败不上传；开启后结果标注云端
- [ ] RPC 无 token 请求被拒；带 token 的 本地 RPC 兼容调用可用
- [ ] 空载/截图/OCR/关窗后任务管理器内存曲线
