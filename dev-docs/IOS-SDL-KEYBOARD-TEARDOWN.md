# iOS SDL controller teardown after Play (2026-12-09)

本文件记录 Duo 外屏 Play 后、首帧前的两段 SDL/UIKit 生命周期崩溃与修复。两段都
发生在 launcher 的 SDL window 被销毁、guest 尚未显示首帧之间；不涉及 AOT、相机
或 Play-lock 画幅计算。

## 第一停：旧 controller 键盘 observer

- 原始报告：`D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/duo-play-lock-4fc2c4f/mac-sdk-20261209/strict-aot/DSNoJITHost-2026-12-09-071621.ips`
- PID `80427`，`EXC_BAD_ACCESS`，地址 `0x000000043001b890`。
- 主线程：

```text
objc_retain
UIKit_ComputeViewFrame
-[SDL_uikitviewcontroller updateKeyboard]
CFNotificationCenter ... observer
UIApplication _deactivateForReason:notify:
...
```

宿主日志 Play 时：

```text
Unbalanced calls to begin/end appearance transitions for <SDL_uikitviewcontroller: 0x107dd8000>.
```

SDL 2.26.4 的 `initKeyboard` 注册键盘 observer，`deinitKeyboard` 只在 `dealloc`
调用；UIKit appearance transition 可能继续持有旧 controller，而 SDL window 已
销毁，键盘通知命中 stale window/screen。

第一版修复 `ef46898`：

- 新增 `sdl2-uikit-keyboard-teardown.patch`；
- `detachFromSDLWindow` 移除三个键盘 observer、resign/移除 text field、清
  keyboard 状态、`window = NULL`；
- `updateKeyboard` 检查 window/view/screen；
- `UIKit_DestroyWindow` 在 root controller 释放前 detach；
- 新 guest controller 的 `initKeyboard`、`SDL_StartTextInput → showKeyboard`
  路径未改。

## 第二停：detached controller 的方向查询

- 报告：`D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/duo-play-lock-4fc2c4f-fix/mac-sdk-20261209/simulator/DSNoJITHost-2026-12-09-081132.ips`
- PID `39655`，capture `2026-12-09 08:10:37.4951 +0800`；
  `EXC_BAD_ACCESS`，**fault address `0x00000000000000d8`**。
- 宿主日志先出现：

```text
[SDL] keyboard detached from destroyed window 0x104488000
```

- 主线程：

```text
UIKit_GetSupportedOrientations +52
-[UIViewController __supportedInterfaceOrientations]
__57-[UIWindow _supportedInterfaceOrientationsConsultingApp:]_block_invoke
...
_UISafelyGetOrientationMask
-[UIWindow _updateOrientationPreferencesAnimated:]
-[UIPresentationController runTransitionForCurrentStateAnimated:]
-[UIWindow _removeAllViewControllersFromWindowHierarchyFromDealloc:]
-[UIWindow setRootViewController:]
-[SDL_uikitview setSDLWindow:]
UIKit_DestroyWindow
SDL_DestroyWindow
touchHLE::ios_landing::show
```

第一版已经让旧 controller 的 `window` 为 NULL；但
`-[SDL_uikitviewcontroller supportedInterfaceOrientations]` 仍无条件调用
`UIKit_GetSupportedOrientations(window)`。`SDL_uikitview setSDLWindow:NULL`
触发 `rootViewController` 过渡，UIKit 在 transition completion 查询方向，
`UIKit_GetSupportedOrientations` 的 `ldr x0,[window,#0xd8]` 命中 NULL 并崩在
`0xd8`。这不是画幅/坐标问题，而是 **detached controller 的正常 UIKit 入口仍会
解引用已清空的 SDL window**。

同一生命周期还可能有相邻解引用：

- `prefersStatusBarHidden`、`preferredScreenEdgesDeferringSystemGestures`
  使用 `window->flags`；
- `viewDidLayoutSubviews` 用 window 发 resize 事件；
- `startAnimation`/`doLoop` 使用 `window->driverdata` / game loop；
- `handleCommand`、`keyCommands`、text field delegate 和 keyboard 回调；
- `SDL_uikitview` 的 touch/press/pointer 回调使用旧 `sdlwindow`；
- `SDL_HINT_IOS_HIDE_HOME_INDICATOR` / TV hint callback；
- `UIKit_GetSupportedOrientations` 自身没有空 window/driverdata fallback。

所以第二版修复不是只补 `supportedInterfaceOrientations`，而是把旧 controller
的所有正常宿主入口统一成 **detached 只读 fallback**。

## 最终 patch 链

按顺序应用：

1. `sdl2-uikit-scenes.patch`（既有 scene/drawable 适配，未改）；
2. `sdl2-uikit-keyboard-teardown.patch`（`ef46898` 的键盘 teardown，未改）；
3. `sdl2-uikit-detached-controller.patch`（本停新增）。

第三个 patch：

- `SDL_uikitviewcontroller` 增加 `BOOL detachedFromWindow`，init 为 NO；
- `detachFromSDLWindow` 幂等：置 flag、停止 display link、移除键盘 observer、
  text field、卸载 hint callback、清 window；
- `dealloc` 只在未 detached 时重复清理，避免双注销；
- **detached fallback**：
  - `supportedInterfaceOrientations` → `UIInterfaceOrientationMaskAll`；
  - `prefersStatusBarHidden` → `NO`；
  - `preferredScreenEdgesDeferringSystemGestures` → `UIRectEdgeNone`；
  - `prefersHomeIndicatorAutoHidden` / `prefersPointerLocked` → `NO`；
  - `viewDidLayoutSubviews`、`startAnimation`、`doLoop` → 直接返回；
  - `showKeyboard`/`hideKeyboard`、`keyboardWillShow/Hide`、
    `textFieldTextDidChange`、`updateKeyboard`、`setKeyboardHeight`、
    text field delegate、`handleCommand`/`keyCommands` → detached/window NULL
    时 no-op；
- `SDL_uikitview setSDLWindow:NULL` 在 root controller 过渡前再次
  `[data.viewcontroller detachFromSDLWindow]`，覆盖任何未走
  `UIKit_DestroyWindow` 的拆窗路径；
- `SDL_uikitwindow` 的 `UIKit_GetSupportedOrientations` 对
  `window == NULL` / `driverdata == NULL` / `data.uiwindow == nil` 返回
  `UIInterfaceOrientationMaskAll`；
- `SDL_uikitview` 的 touch/press/pointer 回调在 `sdlwindow == NULL` 时 no-op。

`build.py::prepare_sdl_scenes` 按上述顺序应用三个 patch；先 reverse-check 最新
patch，若其已应用则整条链已完成并直接返回；否则逐个 reverse-check/forward
apply，兼容：

- 原始 vendor；
- 仅 scenes-patched；
- ef46898 的 scenes+keyboard vendor（只补第三个）；
- 已打全三个的 vendor（第二次 prepare 为 no-op）。

**键盘输入未禁用**：新 guest controller 仍是 NO detached、window 有效，原
`initKeyboard` observer 注册和 `SDL_StartTextInput → UIKit_ShowScreenKeyboard →
showKeyboard` 路径不变；只有旧 controller/view 的迟到宿主入口被 no-op。

## 验证

Windows 本地：

- `python -m py_compile tools/ios-ci/build.py` 通过；
- 用固定 SDL 2.26.4 副本模拟 `prepare_sdl_scenes`：原始、scenes-only、
  scenes+keyboard（ef46898）、全量四态均通过；
- 全量 vendor 第二次 prepare 为 no-op（最新 patch reverse-check 直接返回）；
- 静态检查 `initKeyboard` 三个 addObserver、`showKeyboard` 输入入口、
  detach 调用、hint/bookkeeping 注销、方向/状态栏/布局/键盘/touch guard；
- 详见 `WINDOWS-DETACHED-VERIFY.txt`。

未验证：

- Windows 不能编译 Objective-C/UIKit；必须 Mac/Xcode 编译；
- 真机/模拟器 Play、首帧、键盘显示/输入、Duo 四态仍未跑；
- 不把静态 lifecycle 检查或 Windows 结果当设备证据。

## 独立观察：screen/window axis mismatch

同一份 4fc2c4f 日志还显示：

```text
source-locked ... panel=1398x2034 drawable=2034x1398 points=678x466 orientation=3
...
output-change ... panel=1398x2034 drawable=1398x2034 points=466x678 orientation=3
```

这是 drawable/window 轴与固定 panel 轴不一致的真实证据，属于 Play-lock 输出
合成路径；本崩溃修复**不改** `Window::viewport`、`ios_display`、相机或直渲
判断。若后续确认该轴变化造成的画面/触控问题，应单独按 coordinate-space 修复。
