# R7 iOS 运行期 guest 旋转与宿主 fullscreen 分离（父 9d2f329）

工单 `MACIOS-DSH-20261209-005`。基于 9d2f329 的源码干净基线做窄修；
不操作设备，设备由 Mac 固定 DSH 协调会话独占。

## 3924 实测证据（不是 9d2f329 实测）

- 路径：
  `D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/3924e9b-inner-launcher/mac-verify-005/fold-and-touch/`
- 时间：`2026-12-09 11:38:38–11:38:49 +08:00`（Asia/Hong_Kong）。
  - `host-log.txt:22614–22622`：`launcher-play-callback` →
    `launcher-play-intent` → `play-intent accepted` → `attempting original guest`；
    `source-locked scene=1 display=0x19c02709 orientation=3 panel=2007x2853
    drawable=2853x2007 points=951x669`。
  - `host-log.txt:22762–22764`：宿主 drawable 一度变成 `2007x2853`，但同一
    scene orientation 仍为 `3`（destination 更新为 2007×1412+0+720）。
  - `host-log.txt:23341–23356`：exact 栈
    `src/window.rs:4245:18 Window::rotate_device →
    set_fullscreen(FullscreenType::True).unwrap()`
    `"Screen orientation does not match display mode size"`。panic 本身无时间戳，
    紧邻的 NS 日志在 `11:38:49.387`。
- 这是 **first guest start 已成功、source 已锁定后** 的间歇首停，不是 launcher
  未启动；不能再说 3924 未实测。
- 同 log 中的另一独立 PID53077 曾到 EA 原版开机帧，但画面方向未证；3924
  首停是间歇的，仍不能说 3924 完全不工作。
- `meta.txt`：PID=61875；`state-game.json`：hingeAngle=180、activeScreen=inner、
  displayId=3、rotation=rot90、orientation=landscape、951×669 pt。

**上一包 9d2f329 的 HANDOFF 写“3924 未测”现已过时；本条为补丁时间戳与证据。**
9d2f329 本身仍没有设备实测。

## 运行期首错

`rotate_device` 在 R7 source 已锁定后仍走：

```text
set_sdl2_orientation(new)
set_fullscreen(Off)
resizable false/true
set_fullscreen(True).unwrap()
```

该路不检查 active scene/已锁 source，触发 SDL `UIKit_SetDisplayMode` 的
orientation/mode 轴错误。`device_orientation` 随后还会改变
`rotation_matrix`，造成 180 倒的风险；因此不能只删/忽略 `unwrap`，也不能只
更新 field。

## 窄修

只改 `Window::rotate_device` 的 R7 已锁路径：

- 在 `ios_display::active()` 为 true 时，记录
  `[IOSDisplay] runtime-rotate-locked requested=... current=...
  source_orientation=... source=... destination=... action=keep-source-locked`
  并 **直接 return**。
- 不调用 `set_sdl2_orientation`、不 `set_fullscreen(Off/True)`、不碰任何其他
  SDL 窗口/显示模式；因此没有新的 panic 路径，也不吞 panic。
- 不更新 `device_orientation`；`rotation_matrix`、`viewport`、guest 输入和
  display 合成继续使用 Play 时锁定的 source orientation。
- 客方 `UIApplication.statusBarOrientation`、`UIDevice.orientation`、
  `UIViewController.interfaceOrientation` 仍读同一个 `device_orientation`，
  即 source-locked 语义；不会出现“语义已变但画面没变”或 180 倒。
- 源 drawable/FBO/aspect/camera 不变；物理/scene 变化仍只走已有
  `ios_display::refresh` 的目的输出更新。

非 R7（`ios_display::active()` false）和所有非 iOS 平台走原来的
`rotate_device`，不改 UIApplication/UIDevice/UIViewController 的读写端。
这不是全局禁用旋转：只是在 R7 source 锁之后禁止宿主 exclusive mode churn。

## Windows 可验项

- `runtime-rotate-locked` 位于 `rotate_device` 的 `ios_display::active()` 分支，
  在 equality return、`set_sdl2_orientation`、`set_fullscreen` 之前。
- R7 分支内无 `set_fullscreen`/`unwrap`/`set_sdl2_orientation`；
  非 R7 旧路径仍完整。
- `rotation_matrix`/`viewport` 未改动；source/destination atomics 未改动。
- Rust parse/py compile/static diff；实际 ObjC/Rust iOS 编译仍只能 Mac。
- 预期可观测：`runtime-rotate-locked` 出现后，不再有该时刻的
  `uikit-display-mode phase=error`，源 2853×2007/FBO/camera 不变；物理翻盖仍
  只改 destination/黑边/输入。

## 待 Mac 实测

- 3924→最终候选内屏冷启 Play、第一条 guest start、运行期方向通知；
- 确认 `runtime-rotate-locked` 出现，drawable 不再因 guest rotate 变为
  2007×2853（真正的物理翻盖除外）；
- 翻盖 source/destination、B 面回落、输入/黑边；
- 外屏 b909 Play/fit 回归；
- 若仍 panic，必须保留同一 PID 栈和该日志后的原始行。
