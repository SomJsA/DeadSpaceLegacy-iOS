# Install DeadSpaceMobile-Restored on iPhone or iPad

[中文安装教程](INSTALL.zh-CN.md) · [Download the latest release](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/latest)

This guide walks you through a first install with a Windows PC or Mac. The example is an **iPhone 14 Pro running iOS 26.1**. You’ll need your own Apple Account and a USB cable that transfers data. For the iPhone 14 Pro, use a Lightning cable.

The **DATA** package includes the game. You can install it directly without a jailbreak, JIT or LiveContainer.

## On your computer

1. **Download the game.** Open the [latest iOS release](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/latest), scroll down to **Assets** and click the file with `DATA` in its name and `.ipa` at the end. Leave the file intact. Skip the source code archives and checksum files.

   For [R8.9.0Q build 116](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/tag/0.92.8R8.9.0Q-b116), download [`DeadSpaceMobile-Restored-iOS-AOT-DATA-b116-R8.9.0Q-Extras-unsigned.ipa`](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/download/0.92.8R8.9.0Q-b116/DeadSpaceMobile-Restored-iOS-AOT-DATA-b116-R8.9.0Q-Extras-unsigned.ipa) (about 691 MB). “Unsigned” is normal. Sideloadly signs the app for your device.

2. **Install [Sideloadly](https://sideloadly.io/).** On Windows, use the **Web iTunes** and **Web iCloud** Apple downloads linked on that page. The Microsoft Store versions won’t work with this setup. On a Mac, you only need Sideloadly.

3. **Connect and unlock your iPhone.** If it asks whether to trust your computer, tap **Trust** and enter your phone passcode. Open Sideloadly, check that your iPhone appears in the device list and drag the `.ipa` into the window.

4. **Install the app.** Enter your Apple Account email in Sideloadly. Keep the other settings at their defaults, click **Start** and follow the sign-in prompts on your computer. Never send anyone your password or verification code. Wait for **Done** and check that the game icon appears on your phone.

## On your iPhone

5. **Trust your own developer profile.** Go to **Settings → General → VPN & Device Management**. Under **Developer App**, tap your own Apple Account and follow the trust prompts. If you see **Allow & Restart**, follow the instructions after the restart.

6. **On iOS 15, go straight to step 7.** On iOS 16 or later, a development-signed app may require [Developer Mode](https://developer.apple.com/videos/play/wwdc2022/110344/). In **Settings → Privacy & Security → Developer Mode**, turn it on, restart, unlock your phone and confirm **Turn On**. Skip this step if it’s already enabled.

7. **Start the game.** Open **DeadSpaceMobile-Restored**, close the graphics guide if it appears and tap **Play**. You can leave the graphics settings at their defaults. The DATA build is ready to play without using **Import**.

Open **Extras** at an in-game store. Under **IAP modules**, toggle Damage, Armor and Credits independently. **Suit wardrobe** lets you wear any suit you already own. Keep your best protection by default, or turn off **Keep best armor stats** to use the protection of the suit you wear. Select **Apply** to save or go back to cancel. Both options work offline and are free.

## Keep your progress

With a [free Apple Account](https://sideloadly.io/faq), the signature lasts **7 days**. While the game still opens, back up your progress from the launcher under **Saves → Data Folder → Export Game and Saves**. Pick a folder outside the app, such as iCloud Drive.

To renew, repeat steps 3–4 with the same account and settings. To update, download the new DATA file first. **Install over the existing app. Deleting it can erase your saves.**

## If you get stuck

- **Only see “Source code” or an old version?** The experimental 0.4.2 package only included the host. Go to the [latest release](https://github.com/SomJsA/DeadSpaceLegacy-iOS/releases/latest) and expand **Assets**.
- **Can’t find Developer Mode?** iOS 15 does not have this setting. On iOS 16 or later, finish step 4 and try opening the app once, then check step 6 again.
- **The game stopped opening after a week?** Renew it using steps 3–4. Keep the original app installed.
- **Still stuck?** Check the [Sideloadly FAQ](https://sideloadly.io/faq) or [report a game issue](https://github.com/SomJsA/DeadSpaceMobile-Restored/issues/new/choose). Include your device, iOS version, game version, step number and the exact error. Hide your email and any codes in screenshots.
