# iOS R7 真画幅候选（2026-12-08）

本工作树只在 `codex/r7-ios-display-20261208` 上实现 iOS 私有候选。基线
`aa9465a`，沿用 `050R4/4db0885` 的严格 ABI 与 JIT-less 主线；不改其它工作树，
不派生、不打包、不发布游戏 IPA，也不把原档或游戏字节写入 Git。

## 目标与边界

- 默认自动跟随当前 `UIWindowScene` 的真实 drawable 像素；正常可玩状态下
  3D 背景铺满物理可绘区，不引入应用黑边、拉伸或裁切。
- 宽于 3:2 时保持原垂直视野并增加左右；窄于 3:2 时保持原水平视野并增加上下。
  实现依据是原版相机把“显示横屏宽高比”交给 `m3g::Camera::SetPerspective`
  并在缓存变换里用 `m00=cot(fov/2)/aspect`、`m11=cot(fov/2)` 生成矩阵。
- 安全区不缩 3D 背景；宿主文字/操作控件放在安全区内。来宾 UIKit 菜单仍按
  同一帧的 viewport/旋转矩阵做 1:1 命中映射，不另造一套坐标。
- 正常游戏呈现不启用 CPU 读回。drawable/画布暂时不一致时，直渲按明确原因
  退让到 GPU 复制/合成路径，等尺寸重新匹配后自动重入。
- 不改来宾指令、不放开解释器/JIT。本候选没有新增实际转译，因此不写新的
  translation history；严格 AOT 只增加一个宿主侧 equivalent entry。

## 真实几何来源

新增 `src/ios_display_bridge.m` 与 `src/ios_display.rs`：

- `UIWindowScene`（含 iOS 26+ `effectiveGeometry.interfaceOrientation`）、
  `window.bounds`、`window.safeAreaInsets`、`UIScreen.nativeBounds`、
  `nativeScale`、`window.screen` 以及 `SDL_GL_GetDrawableSize` 的实际 drawable。
- 方向/场景/窗口/安全区通知只递增 generation；每 200 ms 重新读取快照，
  因此漏通知不会留下旧几何。启动时最多等 1.5 s 让 scene 首次布局完成。
- `src/ios_display_policy.rs` 是纯 Rust 几何策略，可在 Windows 单测：
  归一化肖像点、真实物理像素、相机横屏比、安全区比例、表面代际与
  `presentation_matches`。
- `src/ds_aspect_policy.rs` 是跨端连续 FOV 策略；3:2 为基准，宽只扩左右，
  窄扩上下，无设备名/比例档位/折叠分类输入。

启动时 `ios_host` 在来宾创建 EAGL 视图前调用 `configure_ios_display`：

1. 通过真实窗口报告肖像点尺寸（`--screen-size`）；
2. 用物理 panel 的整数 `nativeScale` 作为渲染倍率（`--scale-hack`）；
3. 保留原版 `UIScreen.scale`（设备档 contents scale），避免原版 atlas UV
   与 UI 布局因 2x→3x 变化而错位；
4. 全屏 EAGL layer 的 `renderbufferStorage:fromDrawable:` 直接使用真实
   drawable 像素，而不是 `320x480 * scale_hack`。

`Window::screen_scale` 在 R7 路径保持设备档 scale；`Window::viewport` 在
来宾逻辑比与真实 drawable 比相差小于 0.6% 时取整个 drawable，避免亚像素
舍入产生单边黑条。触摸仍走同一 `viewport()`/`rotation_matrix()` 逆变换。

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

- `DirectAttachmentKey` 现在包含 context、drawable、framebuffer、color、
  topology generation、尺寸、RGBA8 格式、采样数（单采样 resolve）以及
  **宿主 surface generation**。尺寸/格式/采样/context/附件/折叠换屏任一变化
  都不会复用旧 surface。
- 删除了 `ds_drawable_topology` 中 `dimensions == (960,1440) && scale_hack==3`
  的诊断写死；stock-draw 计时只认真实 drawable。
- 全屏 EAGL storage 直接按真实 drawable 分配；`ios_surface_present` 在
  probe/begin 两处检查 `presentation_matches`。不匹配时打印
  `[IOSDisplay] direct-refused reason=... expected=... actual=...`，保留
  GPU 复制/合成路径，不打开 CPU 读回；`ios_display` 在 scene/drawable 代际
  变化时清空 direct attachment/warm burst 并立即重臂。
- 正常 CPU 读回仍由 `TOUCHHLE_IOS_ALLOW_CPU_READBACK` 控制且默认关闭；
  `[IOSPerf] presentation stats` 的 `cpu_readback` 应为 0。

## Duo / 折叠生命周期

几何变化按以下方式保守处理：

1. 检测 scene / screen / drawable / window points 变化，递增 surface
   generation，记录 `[IOSDisplay] geometry event=...` 与
   `[IOSDisplay] surface-rebuild generation=...`；
2. 清空直渲 attach/surface 缓存，允许下一帧在尺寸匹配时立即重入；
3. 来宾尚未重建 EAGL storage 时，直渲以 `stale-guest-canvas` 退让，
   GPU 复制路径继续显示；不强行重排来宾 UIKit，也不把系统不可绘区
   伪装成程序黑边；
4. 安全区只改变宿主文字/控件矩形，不改变 3D 相机比。

外屏/内屏、半开/展开/折回需要真实 Device Hub 或真机证据。当前预检
（`D:/DeadSpaceR6/report/r7-display-20261208/ios-duo-preflight/`）显示：
Mac 为 Xcode 27.2 (27B52)，但已装 iOS 27.2 运行时没有 iPhone Duo 设备类型，
Device Hub/Simulator GUI 缺失，剩余约 10.25 GiB，未下载专用运行时。因此
本轮**不能**声称 Duo 姿态通过；代码只提供上述保守检测/回退/重入路径。

## 构建

Mac 协调会话使用独立 checkout，先取公共源码：

```sh
python3 tools/ios-ci/fetch-public.py
```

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
  `ds_camera_projection` 的 17 个纯策略测试（全部通过）。
- 在临时 host 检查开关下，对 `ios_display`、`ds_camera_projection` 平台层、
  EAGL 全屏 storage 分支和 `Window::viewport` 分支做 `cargo check`
  （解释器与 AOT 两种 feature 组合，均通过；临时开关已移除）。
- 全套 iOS `cargo build` 仍需 Mac/Xcode；Windows 没有 iOS SDK，且本工作树
  的二进制构建需要 `fetch-public.py` 的 vendored C 依赖。

未在 Windows 验证：Objective-C bridge 编译、SDL scene 运行、真实
UIWindowScene 通知、AOT 主机链接、真机/模拟器画面、输入、性能、Duo 姿态。

## 验收待办（Mac/协调会话）

1. SE 3 真机：中文启动器→新档→左右横屏→暂停继续→冷启；记录实际
   drawable、内部画布、方向、安全区、呈现路径、CPU 读回=0。
2. 严格 AOT 与 GPU 路径单列；确认 `[DScamera] armed mode=strict-aot-host-thunk`
   和 `[IOSDisplay] installed` 出现，且无 `direct-refused` 持续刷屏。
3. 宽幅（16:9/21:9）与 4:3/方形对照：人物/准星/Logo 比例、边缘剔除、
   菜单命中、教程/章节/任务/字幕换行与安全区。
4. 若 Device Hub 补齐 Duo：外屏冷启、闭合→半开→展开→折回、内外屏各一次
   触控与暂停恢复；每条姿态至少三张不同取景原帧，记录 drawable/安全区
   变化、重建代数、回稳帧数与 `verify-frame-edges.py` 结果。
