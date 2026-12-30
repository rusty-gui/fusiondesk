# v1.2 苹果风动效

方法来源：公开动效规范参数（spring 曲线、时长分级、Liquid Glass），只借鉴规范，不抄原文/代码。

## Tokens（fusion-proto MotionSpec，皮肤可覆盖）
spring [.34,1.56,.64,1]、micro 120ms、state 250ms、page 450ms、press_scale .96、stagger 40ms、rise 8px、glass_blur 24px、glass_saturate 1.8、reduced_motion 开关。fusion-theme 校验范围并输出 CSS 变量 `--motion-*`/`--glass-*`；原生侧 ThemeRenderCache 同步携带。

## WebView
按钮按压 squash+spring 回弹、hover lift+影深、segmented 滑动 pill（UI 内存模式/动效，ack 失败滑回）、staggered fade-rise、弹窗 scale .96 入场、骨架 shimmer（transform 扫光）、耗时 count-up、毛玻璃卡片。只 transform/opacity，will-change 仅交互元素。

## 原生
fusion-capture::motion 纯逻辑（Anim/toolbar_entrance/hover_blend/pin_entrance/lerp_color，单测覆盖）；overlay 工具栏淡入上浮（颜色混合近似 alpha）+hover 交叉淡入，贴图 layered alpha+中心 scale 入场，拖拽/滚轮取消入场。WM_TIMER 16ms 仅动画期间，结束即 KillTimer；冻结/选区路径无动画。

## 开关与持久化
设置「动效」全开/减弱/关 -> IPC motion_mode -> core RPC /ui/motion 校验 -> features.json motion_mode；spawn_ui 注入各页 data-motion；capture worker 读同一 config（env FUSIONDESK_MOTION 可覆盖）。减弱=80ms 纯淡入无 scale/rise，关=瞬时；prefers-reduced-motion 同样生效。

## 待 Gui Windows 实测
工具栏/贴图入场手感、hover 过渡、pill 滑动、毛玻璃在 WebView2 的 backdrop-filter 效果、减弱/关即时生效、冻结延迟无回归。
