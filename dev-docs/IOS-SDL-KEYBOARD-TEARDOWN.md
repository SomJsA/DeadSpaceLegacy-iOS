# iOS SDL keyboard teardown after Play (2026-12-09)

## 现象

Duo 外屏点击 Play 后、首帧前崩溃：

- 原始报告：`D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/duo-play-lock-4fc2c4f/mac-sdk-20261209/strict-aot/DSNoJITHost-2026-12-09-071621.ips`
- PID `80427`，模拟器 Duo，strict AOT 宿主；候选源码 `4fc2c4f`。
- 异常：`EXC_BAD_ACCESS` / `SIGSEGV`，`KERN_INVALID_ADDRESS at 0x000000043001b890`。
- 主线程栈：

```text
objc_retain
UIKit_ComputeViewFrame
-[SDL_uikitviewcontroller updateKeyboard]
__CFNOTIFICATIONCENTER_IS_CALLING_OUT_TO_AN_OBSERVER__
...
UIApplication _deactivateForReason:notify:
UIScene scene:didUpdateWithDiff:...
SDL_PumpEventsInternal
touchHLE::environment::run
touchHLE::main
ios_host::run_core
```

宿主日志在 Play 时出现：

```text
Unbalanced calls to begin/end appearance transitions for <SDL_uikitviewcontroller: 0x107dd8000>.
```

随后 launcher 的 SDL window 被销毁，guest 创建自己的 window；键盘跟踪通知仍发给旧
controller，`updateKeyboard` 在新 window 建立过程中访问已失效的 SDL window / screen。

## SDL 版本与原始实现

- `tools/ios-ci/fetch-public.py` 固定 `libsdl-org/SDL`
  `07d0f51fa292895443f563f0cbde4cb3802d87fa`，即 **SDL 2.26.4**。
- 原始 `src/video/uikit/SDL_uikitviewcontroller.m`：
  - `initKeyboard` 在 controller 初始化时注册 `UIKeyboardWillShowNotification`、
    `UIKeyboardWillHideNotification`、`UITextFieldTextDidChangeNotification`；
  - `deinitKeyboard` 移除 observer，但只在 `dealloc` 调用；
  - `updateKeyboard` 使用 **assign** 的 `window` 指针和
    `self.view.window.screen` 调 `UIKit_ComputeViewFrame`。
- 原始 `SDL_uikitwindow.m::UIKit_DestroyWindow` 只做
  `rootViewController = nil` 和 `hidden = YES`，没有提前移除键盘 observer。
- UIKit 的 appearance transition 可能继续持有 controller；此时 SDL window 已释放，
  controller 的 `dealloc` 尚未执行，于是键盘通知命中 stale 指针。

这不是 AOT/相机问题，也不是 Play-lock viewport 的计算问题；崩溃栈里没有相机或
`IOSDisplay` 代码。当前 launcher 返回后销毁 launcher SDL window、guest 再创建新
window 的顺序是正确的，不重排窗口，只修 teardown。

## 修复

新增 `tools/ios-ci/sdl2-uikit-keyboard-teardown.patch`，在
`sdl2-uikit-scenes.patch` 之后应用：

- `SDL_uikitviewcontroller.h/.m` 增加 `detachFromSDLWindow`：
  - 先 `deinitKeyboard`（移除三个 observer）；
  - `resignFirstResponder` 并移除 text field；
  - 清 `keyboardVisible` / `keyboardHeight`；
  - `self.window = NULL`；
- `updateKeyboard` 在 `window == NULL || self.view == nil` 时直接返回；同时先取
  `self.view.window` 并检查 `screen`，避免访问失效的 screen；
- `UIKit_DestroyWindow` 在 `rootViewController = nil` 之前调用
  `[data.viewcontroller detachFromSDLWindow]`，并在释放 root 后清
  `data.viewcontroller`；
- `tools/ios-ci/build.py::prepare_sdl_scenes` 按顺序应用两个 patch，并保留
  “反向 check 成功即跳过”的幂等逻辑，兼容已有旧 scenes patch 的 `vendor/`。

键盘没有被禁用：新 guest window 的 controller 仍走原 `initKeyboard` 注册 observer，
`UIKit_ShowScreenKeyboard` → `GetWindowViewController` → `showKeyboard` 路径未改。
只有被销毁 window 的旧 controller 在销毁前断开 observer。

## 验证

Windows 本地：

- scenes patch 对原始 SDL 2.26.4 `git apply --check` 干净；
- keyboard patch 对 **已打 scenes patch** 的 SDL 干净应用；
- 模拟 `build.py::prepare_sdl_scenes` 三种状态：
  1. 原始 vendor → 两个 patch 顺序应用；
  2. 旧 scenes-patched vendor → 只补 keyboard patch；
  3. 全打好 vendor → 第二次 prepare 为 no-op；
- 静态检查保留 `initKeyboard` 三个 addObserver、`showKeyboard` 输入入口、
  `UIKit_DestroyWindow` 的 detach 调用与 `updateKeyboard` guard；
- `python -m py_compile tools/ios-ci/build.py` 通过。

未验证：

- Windows 不能编译 Objective-C/UIKit；需 Mac/Xcode 编译该 patch；
- 真机/模拟器实际 Play、键盘显示/输入、Duo 四态仍未跑；
- 不把静态 lifecycle 检查或 Windows 结果当设备证据。

## 独立观察：screen/window axis mismatch

同一份 4fc2c4f 日志还显示：

```text
source-locked ... panel=1398x2034 drawable=2034x1398 points=678x466 orientation=3
...
output-change ... panel=1398x2034 drawable=1398x2034 points=466x678 orientation=3
```

这是 **drawable/window 轴与固定 panel 轴不一致**的真实证据，属于 Play-lock 的
输出合成路径；本崩溃修复**不改** `Window::viewport`、`ios_display`、相机或直渲
判断。若后续确认该轴变化造成的画面/触控问题，应单独按 coordinate-space 修复，
不要混入键盘 observer teardown。
