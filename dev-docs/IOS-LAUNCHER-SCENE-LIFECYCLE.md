# Duo 内屏 Play / launcher scene 生命周期（2026-12-09）

工单 `MACIOS-DSH-20261209-005`。基线 `b909a8a`；只改 iOS 源树，不操作设备。
本文件记录协调回执的原始证据、源码审计、诊断与最小生命周期修正。

## 原始证据

- 回执：`D:/DeadSpaceR6/report/r7-display-20261208/ios-r7/duo-play-lock-4fc2c4f-detached/mac-sdk-20261209/COORDINATION-004-B909A8A-VERIFIED.md`
- 内屏冷启：`simulator/inner-play/`，PID `54969`，`app-2/8/20-d3.png` 为黑底系统状态栏；
  `host-log-40937.txt` 含 `mobile-landing-ready`，随后 `[SDL] controller detached
  from destroyed window`，没有 `[IOSHost] attempting original guest`。
  `Startup-40937.json` 的 PID 是旧的 `40937`，不能当作本轮 guest 启动证据。
- 外屏 launcher 后翻内屏：`simulator/inner-from-cover-launcher/`，PID `66007`；
  `inner-20-d3.png` 显示完整启动器，Play 按钮在 `151,549 pt`；
  `after-inner-play.png` 黑底；`host-log.txt` 只有 `mobile-landing-ready`，没有
  `[IOSHost] attempting original guest`、play-intent 或新的 guest 启动。
  `launch.txt` 只证明 PID66007；`Startup.json` 仍是旧 PID40937。
- 回执转述的 PID68542 **不作为原证**；本轮无法确认它是 guest-start 进程。

结论：内屏冷启没有可见 launcher；外屏翻内屏后 launcher 可见，但 `151,549 pt`
的 Play 按钮回调没有被本轮日志证明，随后也没有第一条 guest start。不是黑边触控
或游戏画面验收问题，而是 launcher UIWindow/UIButton 的宿主生命周期。

## 源码审计

- `ios_landing::show` 创建 SDL launcher window 后，overlay 是挂在该
  `UIWindow.rootViewController.view` 上的 UIKit 视图；Play 按钮是实际
  `UIButton`，callback `startGame` 只置 `playRequested`，Rust 每 16 ms 调
  `touchhle_ios_landing_take_play`。
- SDL 2.26.4 的 window 创建仍使用 `UIKit_GetWindowScene()`（补丁里的
  `primaryWindowScene`）和 `data.uiscreen`。`primaryWindowScene` 只记录最近连接
  的 scene，不保证是当前 foreground active scene；`data.uiscreen` 也可能仍是
  cover screen。
- 因此内屏冷启时 SDL `UIWindow` 可能创建在 cover screen/scene，inner 上只看到
  黑底；外屏 launcher 翻到内屏时，window/overlay 的 screen/scene/frame 也可能
  未随 active scene 更新。视觉上 launcher 即使可见，触摸的 window 坐标与
  Play 按钮的 hit testing 可能不是同一 active window。
- `ios_display::configure` 在 Play 后、guest window 创建前用
  `touchhle_ios_display_snapshot(null)`；旧实现先找 key window / 第一个
  `UIApplication.windows`，没有 active scene fallback，也没有 UIWindow 时
  直接用 `UIScreen.mainScreen`，可能在 inner Play 锁定错误源。
- 没有任何日志区分 active scene、SDL window、overlay、Play 按钮 frame、tap
  和 Play intent；这就是本轮先补可读诊断的原因。

## 最小修正

新增 host 侧 active scene/window 生命周期，不改 SDL 3-stage patch，不改 AOT：

1. `ios_landing_bridge.m`
   - 新增 `touchhle_ios_landing_sync_window(SDL_Window*, phase)`：
     - 枚举 `UIApplication.connectedScenes`，优先 foreground-active 且
       `scene.screen == UIScreen.mainScreen` 的 `UIWindowScene`；
     - 如 SDL window 的 windowScene/frame 不同，设置为 active scene 和
       `scene.coordinateSpace.bounds`，`makeKeyAndVisible`、layout；
     - 重新 attach overlay 并 layout Play 按钮。
   - `ios_landing::show` 创建 launcher window 后、创建 GL context 前同步一次；
     launcher loop 每轮同步；scene 变化时 refresh overlay。
   - guest `Window::new` 创建 SDL window 后、EAGL view/context 前同步一次
     (`guest-initial`)；**guest 启动后不再周期同步**，所以 b909 的外屏 Play
     source/destination composition 和翻盖路径不被改变。
   - 诊断：
     - `[IOSHost] launcher-scenes phase=...`：所有 connected scene、screen、
       activation state、interface、points/native；
     - `[IOSHost] launcher-window phase=...`：SDL UIWindow、windowScene、screen、
       activeScene、root、overlay、Play frame、Play center、hit class、hidden/key；
     - `[IOSHost] launcher-sync phase=...`：实际迁移；
     - `[IOSHost] launcher-play-callback`：Play UIButton callback 实际触发；
     - `[IOSHost] launcher-play-intent`：`take_play` 消费到请求；
     - `[IOSHost] play-intent accepted/ignored`：Rust 是否进入 guest start；
     - `TOUCHHLE_IOS_LANDING_DIAGNOSE=1` 时 `[IOSHost] launcher-hit`：观察到
       tap 的 window/overlay 坐标和 hit view。
2. `ios_display_bridge.m`
   - 新增 active `UIWindowScene` 选择；`touchhle_ios_display_snapshot` 在
     SDL window 为空时优先取 active scene 的 window；若 active scene 仍没有
     window，使用 scene coordinate bounds + screen nativeScale + scene
     orientation，避免 inner Play 把 cover screen 当 source。
   - 保留有 SDL window 的 refresh 路径；外层 Play/fold 的 source-lock 不变。
3. `ios_landing.rs` / `window.rs`
   - 仅上述 sync/diagnose 调用；无 SDL patch 变更、无 AOT 变更、无 PC 菜单变更。

## 预期设备日志

```text
[IOSHost] launcher-scenes phase=ready count=... ...
[IOSHost] launcher-window phase=ready window=... scene=... screen=... activeScene=...
  overlay=... playFrame=... hit=UIButton ...
[IOSHost] launcher-sync phase=launcher window=... scene=... bounds=951x669 ...
[IOSHost] launcher-hit point=151.0,549.0 ... hit=UIButton      # 诊断 env
[IOSHost] launcher-play-callback ...
[IOSHost] launcher-play-intent ...
[IOSHost] play-intent accepted resource=...
[IOSHost] attempting original guest ...
```

如果 Play callback 仍不出现，`launcher-hit` 会区分 tap 是否到达 overlay；
如果 callback 出现而 `attempting` 不出现，检查 `play-intent ignored` 或资源
inspect 失败；如果 sync 后 `activeScene`/`window.screen` 仍为 cover，回执应原样
带回，不要继续猜。

## 验证

Windows 本地：

- `rustfmt --edition 2021 --check src/ios_landing.rs` 可解析（只报告既有格式差异）；
- `python -m py_compile tools/ios-ci/build.py` 通过；
- 源 diff 仅 iOS host bridge/display bridge/landing/window；没有 SDL patch、AOT、
  translation history 或 PC 菜单变化。

未验证：

- Objective-C/UIKit 编译只能 Mac/Xcode；
- Duo 内屏冷启、外屏 launcher→内屏 Play、tap/hit/Play intent、第一条 guest start
  必须协调会话实测；
- 外屏 b909 的 Play/fit 和翻盖需回归；
- active scene 选择在 Duo 两个 connected scene 的 activation 状态需由
  `launcher-scenes` 原日志确认。

## 风险

- 若 `UIScreen.mainScreen` 在 inner active 时仍返回 cover，且 cover scene 也保持
  foregroundActive，当前优先规则可能不迁移；`launcher-scenes` 会给出两个状态，
  以原日志为准再调整顺序，不再盲改。
- 若把 guest initial window 移到 active scene 后 SDL 的 `data.uiscreen` 仍旧，
  drawable/display 尺寸依赖 window screen 的部分应正确，但需 Mac 首帧/翻盖验证。
- 不在本工单修独立 screen/window axis mismatch；不改相机/直渲。
