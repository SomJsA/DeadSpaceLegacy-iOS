# R7 iOS guest fullscreen display-mode / active scene（2026-12-09）

工单 `MACIOS-DSH-20261209-005`，父提交 `3924e9b28d25920a446128ec4093b3f79886a303`。
只改 iOS 源树；设备/Mac 由固定协调会话独占。

## 原始证据

- 协调目录：`D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/duo-inner-play-coordination-005/`
- Mac 实测：`c30df3a-mac-verify/`，模拟器 App、`inner-launcher.png`、
  `after-inner-play.png`、`simulator-manifest.json`。**同名 c30 是 3924 的同父
  sibling，3924 尚缺设备实测，不能把本次结果记到 3924 上。**
- 本轮证据：fully-open Display3 `951x669 pt` 冷启 launcher 可见；Play
  `128,548 pt` 后触摸报错：
  `called Result::unwrap() on an Err value: "Screen orientation does not match display mode size"`。
  当前目录没有同 PID 的完整栈；本回执不把它冒充为 3924 或已修复证据。

## 实际 vendor 审计

已按 `vendor/rust-sdl2/sdl2-sys/SDL` 固定
`07d0f51fa292895443f563f0cbde4cb3802d87fa`（2.26.4），从 **Mac 当前 b909 三段
补丁的 LF Git blob** 重建实际供应商树后审计，不是只读 upstream：

- b909 的 `sdl2-uikit-scenes.patch` 已经把
  `UIKit_IsDisplayLandscape()` 改为：
  `UIInterfaceOrientationIsLandscape(UIKit_GetInterfaceOrientation())`，
  而 `UIKit_GetInterfaceOrientation()` 只读 `primaryWindowScene`。
- `primaryWindowScene` 只在 `scene:willConnect...` 设置；`sceneDidActivate` 没有
  更新。3924 的 host sync 只移动 SDL `UIWindow` 到 active scene，没有更新 SDL
  的 `primaryWindowScene`。当 Play 前/翻盖后 active scene 与最后连接 scene
  不一致时，SDL 仍以旧 scene 的 orientation 判断显示模式轴。
- `src/window.rs::new` 在 iOS rotatable fullscreen 分支先
  `display_bounds(0)`，再用 guest orientation 旋转，然后
  `.fullscreen().opengl().build().unwrap()`。
- 实际 SDL `SDL_UpdateFullscreenMode`（2.26.4）对
  `SDL_WINDOW_FULLSCREEN` 走 `SDL_GetWindowDisplayMode` →
  `SDL_SetDisplayModeForDisplay`；只有 `SDL_WINDOW_FULLSCREEN_DESKTOP` 才用
  desktop mode 路径。**不能未经源码证明假设 `fullscreen_desktop` 会跳过模式
  选择**，本修复不改 `fullscreen()` 为 desktop。
- 错误在 `UIKit_SetDisplayMode` 的 mainScreen 轴检查：
  `mode->w > mode->h` 但 `UIKit_IsDisplayLandscape()` 为 false，返回
  `"Screen orientation does not match display mode size"`。不禁止该校验。

## 修复

1. **SDL overlay**：新增 `tools/ios-ci/sdl2-uikit-r7-active-scene.patch`，
   在 Mac 当前三段补丁之后加载，仅暴露/使用一个 host 入口：
   - `UIKit_SetPrimaryWindowScene(UIWindowScene *)`：由 R7 host 把当前
     foreground-active scene 设为 SDL 的 primary，并立即调用
     `SDL_OnApplicationDidChangeStatusBarOrientation()` 重算 display0 的
     desktop/current mode 轴；然后 guest `.fullscreen()` 的
     `display_bounds(0)`、mode 选择和轴检查都基于同一 scene。
   - `UIKit_SetDisplayMode` 增加可定位日志：display index、screen、main、
     interface orientation、landscape、request/current mode、applied 或
     orientation-mismatch。错误仍原样返回，不绕过校验。
   - 不改变 SDL 的 mode 选择算法；不把 `fullscreen()` 改成 desktop。
2. **Host**：
   - `ios_display::configure` 在 Play 后、读 source 前调用
     `touchhle_ios_display_activate_scene()`：打
     `[IOSHost] play-source-scene`（scene/screen/main/state/orientation/
     points/native/statusBar），并更新 SDL primary。
   - `Window::new` 的 iOS rotatable 分支在 `display_bounds(0)` 和
     `.fullscreen().build()` **之前**再次调用同一入口（覆盖自动启动时 SDL
     video 尚未初始化的路径），随后打印
     `[IOSHost] guest-fullscreen-request display=0 bounds=... orientation=...
     window=... type=exclusive`；成功 build 后再打印
     `guest-fullscreen-created size/drawable`。
   - 3924 的 launcher/guest UIWindow active-scene sync、Play 锁取样、翻盖只更
     新目的输出/黑边/输入均保留；guest 启动后不再调用 setter。
   - 只调用 host 入口的 R7 路径；非 R7 不调用，不改变旧行为。

## 幂等迁移（Mac 当前已应用 b909 三段）

`tools/ios-ci/build.py::prepare_sdl_scenes` 的列表现在是：

```text
sdl2-uikit-scenes.patch
sdl2-uikit-keyboard-teardown.patch
sdl2-uikit-detached-controller.patch
sdl2-uikit-r7-active-scene.patch   # 新增
```

- **Mac 当前 b909 三段**：`prepare_sdl_scenes` 对第四段 forward-check/apply；
  无需反向旧三段。
- **已含第四段**：先 reverse-check 最新第四段成功，直接返回；旧三段不会因
  第四段改 context 而失败。
- **fresh vendor**：按上述顺序四段。
- **只有 scenes**：第四段只依赖 scenes 的 appdelegate 上下文；Windows 已实测
  scenes-only + fourth 可应用。
- 所有 patch 由 **Git blob LF** 生成/应用；不要用 Windows CRLF working copy 文件
  直接 `git apply`。Mac 保持 `core.autocrlf=false`。

Windows 已实测：
- fresh 3+4 apply、reverse-check、diff check；
- b909 三段 + fourth apply、reverse-check；
- scenes-only + fourth apply、reverse-check。
结果见交付包 `WINDOWS-PATCH-MIGRATION.txt`。

## 预期日志（首错定位）

```text
[IOSHost] play-source-scene scene=... screen=... main=... orientation=3 points=951x669 ...
[SDL] uikit-active-scene scene=... screen=... orientation=3
[IOSHost] guest-fullscreen-request display=0 bounds=951x669 orientation=Landscape... window=951x669
[SDL] uikit-display-mode phase=request index=0 screen=... main=1 orientation=3 landscape=1 mode=951x669 current=951x669
[SDL] uikit-display-mode phase=ok ...            # 或 phase=error ... result=orientation-mismatch
[IOSHost] guest-fullscreen-created ...
```

- 若不再出现 `uikit-display-mode`：说明 current mode 已一致，SDL 跳过了不必要的
  独占 mode 设置；这是可证结果。
- 若出现 `phase=error`：保留原日志和 display index/axis；不要关闭校验。
- 若 `play-source-scene` 的 `screen/main/orientation` 与 `display index=0`
  不一致，下一轮要先处理 SDL display index/旧主屏，不应再猜 orientation。

## 保留/未验证

保留：3924/b909 完整 UIWindow 生命周期；Play 锁 source drawable/FBO/aspect/
camera；翻盖只更换目的输出、等比黑边、输入；非 R7 旧行为；无 AOT、PC 菜单、
相机或 composition 改动。

未验证：SDL/ObjC 编译必须 Mac/Xcode；本提交没有设备、没有同 PID 栈；必须由
协调会话实测内屏冷启 Play、saved cover→inner Play、翻盖回归和外屏 b909。
