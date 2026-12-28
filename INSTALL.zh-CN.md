# 在 iPhone 或 iPad 上安装 DeadSpaceMobile-Restored

[English installation guide](INSTALL.md) · [下载最新正式版](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/latest)

本教程以 **iPhone 14 Pro 和 iOS 26.1** 为例，介绍如何通过电脑直装。请准备一台 Windows 电脑或 Mac、你自己的 Apple 账户和一根能传输数据的 USB 线。iPhone 14 Pro 使用 Lightning 线。

**DATA 安装包已内置游戏数据**，无需越狱、开启 JIT、安装 LiveContainer 或另找游戏资源。

## 先在电脑上操作

1. **下载游戏。** 打开 [iOS 最新正式版](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/latest)，在页面下方展开 **Assets**，点击文件名里有 `DATA`、末尾是 `.ipa` 的文件。保留原文件，无需解压。跳过源码压缩包和校验文件。

   [R8.9.0Q 第 116 版](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/tag/0.92.8R8.9.0Q-b116) 的安装包是 [`DeadSpaceMobile-Restored-iOS-AOT-DATA-b116-R8.9.0Q-Extras-unsigned.ipa`](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/download/0.92.8R8.9.0Q-b116/DeadSpaceMobile-Restored-iOS-AOT-DATA-b116-R8.9.0Q-Extras-unsigned.ipa)（约 691 MB）。文件名中的 `unsigned` 表示还没签名，稍后由 Sideloadly 为你的设备签名。

2. **安装 [Sideloadly](https://sideloadly.io/)。** Windows 用户还需要用该页面的 **Web iTunes** 和 **Web iCloud** 链接安装苹果提供的桌面版。微软商店版不适用于这个方法。Mac 用户只需安装 Sideloadly。

3. **连接并解锁 iPhone。** 如果手机询问是否信任这台电脑，点「信任」并输入手机解锁密码。打开 Sideloadly，确认设备栏里显示自己的 iPhone，再把下载好的 `.ipa` 拖进窗口。

4. **安装游戏。** 在 Sideloadly 里填入你的 Apple 账户邮箱，其他选项保持默认，点 **Start**，按提示在自己的电脑上登录。不要把密码或验证码发给任何人。等到显示 **Done**，确认手机上出现了游戏图标。

## 接着在手机上操作

5. **信任自己的开发者账户。** 打开「设置 → 通用 → VPN 与设备管理」，在「开发者 App」下点自己的 Apple 账户，按提示信任。如果出现「允许并重新启动」，重启后按屏幕提示继续。

6. **iOS 15 请直接跳到第 7 步。** iOS 16 及以上使用开发签名直装时，在「设置 → 隐私与安全性 → 开发者模式」中打开开关。按提示重启、解锁并确认开启。已经开启的可以跳过。[Apple 说明](https://developer.apple.com/videos/play/wwdc2022/110344/)

7. **进入游戏。** 打开 **DeadSpaceMobile-Restored**，如果弹出画质说明，关闭即可。先保持默认画质，点「启动游戏」。DATA 版无需点「导入」。

在局内交易站打开 **额外内容**。进入 **内购模块** 可分别开关伤害、护甲和信用点模块。进入 **护甲换装** 可穿回已经购买的防护服。默认继承最高已购防护，关闭继承则按穿着的等级减伤。选择「应用」生效，应用前返回可取消。两个页面均可离线使用，无需付费。

## 续签、升级和保留存档

[免费 Apple 账户的签名](https://sideloadly.io/faq)有效期为 **7 天**。趁游戏还能打开，在启动器里点「存档 → 游戏资料夹 → 导出游戏与存档」，选择应用之外的文件夹，例如 iCloud 云盘。

续签时，用相同账户和设置重复第 3、4 步。升级时，先下载新版 DATA 安装包，再按同样方式安装。**请直接覆盖安装。删除旧应用可能会丢失存档。**

## 遇到问题

- **只看见 Source code 或旧版？** 最早的 0.4.2 实验版只有宿主，未内置游戏数据。请打开[最新正式版](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/latest)，展开 **Assets**。
- **找不到开发者模式？** iOS 15 没有这项设置。iOS 16 及以上请先确认第 4 步安装成功，尝试打开一次游戏，再按第 6 步检查。
- **一周后突然打不开？** 保留原应用，按第 3、4 步重新签名安装。
- **还是不行？** 可以查阅 [Sideloadly 常见问题](https://sideloadly.io/faq)或[反馈游戏问题](https://github.com/SomJsA/DeadSpaceMobile-Restored/issues/new/choose)。请提供设备型号、iOS 版本、游戏版本、卡在第几步和报错原文。发截图前请遮住邮箱和验证码。
