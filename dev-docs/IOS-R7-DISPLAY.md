# iOS R7 真画幅候选（2026-12-08）

本工作树只在 `codex/r7-ios-display-20261208` 上实现 iOS 私有候选。基线
`aa9465a`，沿用 `050R4/4db0885` 的严格 ABI 与 JIT-less 主线；不改其它工作树，
不派生、不打包、不发布游戏 IPA，也不把原档或游戏字节写入 Git。

## 目标与边界

- 点 Play 时从有效 `UIWindowScene` / 实际当前输出取一次**源屏幕**，锁定
  来宾 `UIScreen.bounds`、EAGL drawable 内部分辨率与相机 aspect。
- 局内翻盖只改变输出屏：把锁定的源画面按源比例居中缩放到当前 drawable，
  黑边填充；不重排来宾 UIKit、不改来宾分辨率/比例、不拉伸不裁切。
- 冷启、退出再 Play 会重新取源屏幕；普通 iPhone、同屏方向变化仍走原有
  UIKit/旋转路径，普通设备在源比例等于输出比例时保持全屏。
- 宽于 3:2 时保持原垂直视野并增加左右；窄于 3:2 时保持原水平视野并增加上下。
  实现依据是原版相机把“显示横屏宽高比”交给 `m3g::Camera::SetPerspective`
  并在缓存变换里用 `m00=cot(fov/2)/aspect`、`m11=cot(fov/2)` 生成矩阵。
- 安全区不缩 3D 背景；宿主文字/操作控件放在安全区内。来宾 UIKit 菜单仍按
  同一帧的 viewport/旋转矩阵做命中映射，不另造一套坐标。
- 正常游戏呈现不启用 CPU 读回。直渲/GPU 复制只在源与当前输出像素一致时
  使用；不同则走宿主 aspect-fit 呈现，避免旧 framebuffer 被拉伸。
- 不改来宾指令、不放开解释器/JIT。本候选没有新增实际转译，因此不写新的
  translation history；严格 AOT 只增加一个宿主侧 equivalent entry。

## 源屏幕锁与输出屏

`src/ios_display.rs` 明确分开两个状态：

- **source**：Play 时 `configure` 采样并锁定的 `DisplayGeometry`。`ui_screen`、
  `--screen-size`、`--scale-hack`、全屏 EAGL storage 和 `camera_aspect` 都只
  读 source；`refresh` 永远不写它。
- **destination**：每 200 ms 采样的当前输出。只用于 `Window::viewport` 的
  aspect-fit 矩形、直渲资格和触控命中；输出变化不会改来宾画布。

`src/ios_display_policy.rs` 是纯 Rust 策略，可在 Windows 单测：源可用性
（只认 scene/display/drawable，不看角度/机型）、源点/物理像素、相机横屏比、
`fit_rect` 等比矩形、黑边判定、源/目标像素与 aspect 比较、锁定 storage。
`src/ds_aspect_policy.rs` 仍是跨端连续 FOV 策略。

启动时 `ios_host` 在来宾创建 EAGL 视图前调用 `configure_ios_display`：

1. 等有效 scene/drawable（最多 1.5 s），锁定源肖像点尺寸（`--screen-size`）；
2. 用源的物理 panel 整数 `nativeScale` 作为渲染倍率（`--scale-hack`）；
3. 保留原版 `UIScreen.scale`（设备档 contents scale），避免原版 atlas UV
   与 UI 布局因 2x→3x 变化而错位；
4. 全屏 EAGL layer 的 `renderbufferStorage:fromDrawable:` 始终使用锁定源
   drawable 像素，即使 pen 已翻到另一块屏，也不改来宾分辨率。

`Window::viewport` 在 iOS R7 路径使用 `source.camera_aspect()` 对**当前
SDL drawable** 做等比居中；`present_frame` 先清黑再画该矩形，因此矩形外
就是黑边。触摸使用同一个 `viewport()`，落在矩形外时不再 clamp 成边缘，
而是拒绝 Down/Move；Up 仍会释放已按下的手指。


## 相机 equivalent entry

`src/ds_camera_projection.rs` 只对原版 `com.ea.deadspace.bv`/`1.3.34` 生效，
且要求完整的 `SetPerspective` 十字指纹和四个 controller call site 全匹配。
具体地址与历史台账写在文件头：

- `0x004da734` `m3g::Camera::SetPerspective`
- `0x004da744` `stm sb,{r1,r2,r3}`（解释器断点站）
- `0x004da868` `Camera::UpdateCachedProjectionTransform`
- `0x0001e838` / `0x0007a464` / `0x0007a0d8` / `0x001a13e4`
- `0x0007a41c`、`0x0007a458`、`0x0007a494`、`0x0007a4d0` 四个调用点

两条宿主路径：

- 解释器构建：在 `0x004da744` 安装 BKPT，命中后按原 `stm` 重放并按需放大
  fov；不改变原函数其余可见寄存器/内存副作用。
- 严格 AOT 构建：在 AOT dispatch 表为 `0x004da734` 注册
  `HostThunk::CameraSetPerspective`，宿主等价执行原十条指令的存储并返回 LR。
  guest 字节、AOT 产物、translation record 都不改。实现见
  `src/cpu/aot.rs::run_host_thunk` 与 `Dyld::note_aot_camera_replacement`。

如果以后必须改来宾而不是用 equivalent entry，文件头列出的地址就是必须
追加到 translation history 的台账；本候选没有这种改动。

## 直渲资格、代际与回退

- `DirectAttachmentKey` 包含 context、drawable、framebuffer、color、
  topology generation、尺寸、RGBA8 格式、采样数（单采样 resolve）以及
  **宿主 destination generation**。尺寸/格式/采样/context/附件/翻盖任一变化
  都不复用旧 surface。
- 删除了 `ds_drawable_topology` 中 `dimensions == (960,1440) && scale_hack==3`
  的诊断写死；stock-draw 计时只认当前 destination。
- 全屏 EAGL storage 始终按锁定源 drawable 分配。`ios_surface_present` 在
  probe/begin 两处检查 `presentation_matches`；源与目标像素/aspect 不同时
  打印 `[IOSDisplay] direct-refused reason=destination-mismatch ...`，并且
  EAGL present 走宿主 aspect-fit 路径，不把旧源 texture 直接拉伸到新屏。
- 正常 CPU 读回仍由 `TOUCHHLE_IOS_ALLOW_CPU_READBACK` 控制且默认关闭；
  `[IOSPerf] presentation stats` 的 `cpu_readback` 应为 0。

## Duo / 折叠生命周期

1. Play 锁定源；翻盖只更新 destination，记录
   `[IOSDisplay] output-change ...` 与 `destination-generation`；
2. `Window::viewport` 立即按源 aspect 在新 drawable 上居中，黑边由
   `present_frame` 的黑色清屏产生；触摸矩形同步更新，黑边上的 Down/Move
   被拒绝；
3. 直渲/GPU 复制在源与目标不一致时退让，宿主呈现继续；源画布与相机
   aspect 永不因翻盖变化，所以不会裁切/拉伸/改分辨率；
4. 折回时 destination 变回原尺寸；若与源一致，直渲可重新进入；
5. 安全区只改变宿主文字/控件矩形，不改变 3D 相机比；
6. 冷启/退出再 Play 才重新采样并锁定新源；同屏方向变化仍走原 UIKit 路径，
   普通 iPhone 在源/目标 aspect 一致时全屏无黑边。

Duo 外屏/内屏、半开/展开/折回需要真实 Device Hub 或真机证据。现有
`COORDINATION-022` 已确认同一 PID 四态几何；`DUO-LIVE-FOLD-VERIFIED.json`
记录 `3535eb4` 上游戏翻到内屏后原 ViewGLES 不会重建 storage（首 viewport
仍 1398×2034，内屏出现裁切），因此本候选改为“源锁定 + 输出等比合成”，
不再等待 guest 重建。

## 启动器 active scene

Duo 的内屏冷启和外屏 launcher→内屏 Play 由独立宿主生命周期处理：
`ios_landing_bridge.m` 把 launcher/guest-initial 的 SDL `UIWindow` 同步到当前
foreground-active `UIWindowScene`，并在 Play 后、guest EAGL 创建前对齐一次；
guest 启动后不再周期迁移，b909 的 Play source/destination 合成保持原路径。
诊断/根因见 `dev-docs/IOS-LAUNCHER-SCENE-LIFECYCLE.md`。

Play 前的 SDL 独占 fullscreen 显示模式轴和 active UIWindowScene 对齐见
`dev-docs/IOS-PLAY-FULLSCREEN-MODE.md`；第四段 SDL overlay 只由 R7 宿主调用
setter，非 R7 不改变旧行为。Play 已锁 guest 后的运行期 UIDevice/UIApplication
方向请求不得 churn 宿主 exclusive mode 的窄修见
`dev-docs/IOS-RUNTIME-ROTATION-LOCK.md`。

## 构建

Mac 协调会话使用独立 checkout，先取公共源码：

```sh
python3 tools/ios-ci/fetch-public.py
```

`tools/ios-ci/build.py` 会按顺序应用三个 SDL UIKit patch：
`sdl2-uikit-scenes.patch`（scene/drawable 适配）、
`sdl2-uikit-keyboard-teardown.patch`（Play 切换时旧 view controller 的键盘
observer teardown）和 `sdl2-uikit-detached-controller.patch`（detached
controller 的方向/状态栏/布局/键盘/touch fallback 与 callback 注销）。
第三个 patch 兼容已经被前两个 patch 打过的 vendor；根因、栈和验证见
`dev-docs/IOS-SDL-KEYBOARD-TEARDOWN.md`。

严格 AOT（真机，需已有同一 guest/AOT 输入）：

```sh
RUSTUP_TOOLCHAIN=1.99.0 python3 tools/ios-ci/build.py \
  --stage device-aot --device-family universal \
  --aot-code <既有 AOT 生成目录> [--aot-objects <已核 ARM64 对象目录>]
```

模拟器（独立；不要求 AOT）：

```sh
rustup target add --toolchain 1.99.0 aarch64-apple-ios-sim
RUSTUP_TOOLCHAIN=1.99.0 python3 tools/ios-ci/build.py \
  --stage simulator --device-family universal
```

真机解释器对照（只用于对照，不是本候选默认路径）：

```sh
RUSTUP_TOOLCHAIN=1.99.0 python3 tools/ios-ci/build.py \
  --stage device-host --device-family universal
```

R7 候选不改变 AOT 输入，因此可复用旧的 `apple-target/` 增量缓存和已有
AOT 生成/对象/translation-history；只有 Rust 源变化会触发宿主重编。
建议保留：`apple-target/`、`apple-build-results/`、AOT 生成目录、
`translation-history/`、`vendor/` 公共源码。不要删除 AOT 历史。

空间预估（不含 Xcode/SDK）：checkout 约 65 MiB；公共依赖源码约 150 MiB；
`apple-target/` 约 4–8 GiB；AOT 生成 C/对象与链接中间物约 1–3 GiB；
dSYM/结果约 1–2 GiB。建议至少 12–16 GiB 可用空间，并把旧 `apple-target`
放在同一卷以复用。若只做模拟器，可删除真机 AOT 中间物，空间约减半。

## Windows 本地适用检查

已做：

- `rustc --test` 独立编译并运行 `ds_aspect_policy`、`ios_display_policy`、
  `ds_camera_projection` 的纯策略测试（全部通过）；新增覆盖：
  内屏起→外屏/折回、外屏起→内屏/折回、普通 iPhone、同屏旋转、无效/滞后
  活动屏、源锁定 storage 不跟随输出、direct 仅在源/目标像素+aspect 一致时
  成立、黑边拒绝。
- 在临时 host 检查开关下，对完整宿主 crate 做 `cargo check`
  （解释器 feature，通过；临时 libxml/空文件/模块 shim 已全部撤销）。
  严格 AOT/Objective-C 分支仍需 Mac。
- 全套 iOS `cargo build` 仍需 Mac/Xcode；Windows 没有 iOS SDK，且本工作树
  的二进制构建需要 `fetch-public.py` 的 vendored C 依赖。

未在 Windows 验证：Objective-C bridge 编译、SDL scene 运行、真实
UIWindowScene 通知、AOT 主机链接、真机/模拟器画面、输入、性能、Duo 姿态。

## 验收待办（Mac/协调会话）

1. SE 3 真机：中文启动器→新档→左右横屏→暂停继续→冷启；记录
   `[IOSDisplay] source-locked`、`compose`、`output-change`、实际 drawable、
   内部画布、方向、安全区、呈现路径、CPU 读回=0。
2. 严格 AOT 与 GPU 路径单列；确认 `[DScamera] armed mode=strict-aot-host-thunk`
   出现；翻盖后相机 `SetPerspective` 仍使用 Play aspect（不因内/外屏改变），
   无持续 `direct-refused` 刷屏。
3. 普通 iPhone/宽幅对照：源=输出 aspect 时全屏、无黑边；黑边区域触摸
   Down/Move 不产生游戏输入，可见区域边缘触摸仍命中。
4. Duo：外屏 Play→内屏→折回；内屏 Play→外屏→折回；每段记录源锁定值、
   destination 尺寸、compose 矩形/黑边、直渲是否退让、恢复帧；取三张
   不同取景原帧，确认原画面完整、无拉伸裁切。若没有内屏冷启/同 PID
   证据，明确标为未验证。
