# iPhone SE (3rd generation) preparation

The experimental 0.4.2 release targets iPad. The current source has an opt-in iPhone and iPad package target. The universal package enables portrait and both landscapes on iPhone and all four orientations on iPad. [Apple Info.plist orientation reference](https://developer.apple.com/documentation/bundleresources/information-property-list/uisupportedinterfaceorientations)

Run the metadata tests from the repository root with Python on Windows, Linux or macOS.

```sh
python -B tools/ios-ci/test_package_metadata.py
```

For an unsigned device host, use a fresh checkout on a Mac with Xcode, the Apple iOS SDK, CMake, Ninja, Python 3.9 or newer, and rustup. The device-host stage compiles and packages the ARM64 iOS executable. The Rust toolchain matches the existing CI workflow.

```sh
rustup toolchain install 1.99.0 --profile minimal
rustup target add --toolchain 1.99.0 aarch64-apple-ios
python3 tools/ios-ci/fetch-public.py
RUSTUP_TOOLCHAIN=1.99.0 python3 tools/ios-ci/build.py --stage device-host --device-family universal
```

The universal host IPA, manifests and diagnostic logs are written under `apple-build-results/universal`. The default `ipad` target writes under `apple-build-results`. Both targets use the no-JIT ARM interpreter.

The manual **Complete iOS no-JIT core** workflow also accepts `stage=device-host` and `device_family=universal`. Its evidence artifact contains the selected package family's files. The default device family is iPad.

On an Apple Silicon Mac with the iOS Simulator runtime and the SE 3 simulator type installed, the optional simulator stage checks the mobile setup screen.

```sh
rustup target add --toolchain 1.99.0 aarch64-apple-ios-sim
RUSTUP_TOOLCHAIN=1.99.0 python3 tools/ios-ci/build.py --stage simulator --device-family universal
```

The universal target still needs an Apple-toolchain build, local signing and installation, followed by physical-device checks of startup, rotation, touch, audio, save and resume, and performance. Copy the original IPA separately into the host's Documents directory for game testing.

## Frame rate setting

Open **Host Settings** on the setup screen to reach **DS NoJIT Host** in the iOS Settings app. **Frame Rate Limit** offers 30, 60 and 70 frames per second, plus **No Software Limit**. On return, the setup screen reads the current preference and updates the value shown for the next launch. Frame pacing uses the selected value on a full relaunch. **Use Game Options** follows the normal default and Documents options. [Apple settings interface documentation](https://developer.apple.com/documentation/foundation/adding-a-settings-interface-to-your-app)

### Simulator Settings round trip

Run the native UI test on a Mac with Xcode and a compatible installed iOS Simulator runtime. The default follows the active simulator SDK, such as iOS 18.5 with Xcode 16.4. Use `--runtime` to select another compatible installed version. Pass the simulator `DSNoJITHost.app` from the existing simulator artifact. The test creates a disposable iPhone SE (3rd generation) simulator by default. Add `--device-family ipad` for the iPad setup check. [Xcode SDK and runtime support](https://developer.apple.com/xcode/system-requirements/)

```sh
python3 tools/ios-ci/settings_ui.py /path/to/DSNoJITHost.app
```

XCUITest taps **Host Settings**, chooses **30 FPS**, and foregrounds the installed host. A fresh iOS 18.5 simulator can open Settings at **Apps**. On that screen the test taps the **DS NoJIT Host** row before opening **Frame Rate Limit**. It repeats the round trip to restore **Use Game Options**. The check requires XCUITest success, the same host PID throughout, and fresh log entries showing both values in order. Review the `settings-ui.xcresult` screenshots, `settings-ui-host-log.txt`, and `simulator-smoke.json` in the printed evidence directory. The test requires only the simulator app and uses local ad-hoc signing for its disposable copy.

The candidate branch also offers the manual `settings-ui` workflow stage with `device_family=universal` and `artifact_run=46799574441`. It locks the prior simulator archive to commit `3291e73eb7b37e954f4cdb7f34b81b5aff536ab6`. The macOS runner verifies the GitHub origin, archive digest and ARM64 simulator package, then runs the UI test with Xcode 16.4 and iOS 18.5. The workflow retains the test bundle and logs as `ios-settings-ui-evidence`. [Pinned host build](https://github.com/SomJsA/DeadSpaceLegacy-iOS-NoJIT/actions/runs/46799574441)

On iPhone and iPad, start on the setup screen and use the button to select 30 FPS in Settings. Return to the same app process and verify the button subtitle, the `[IOSHost] setup frame-rate preference: 30 FPS on next launch` log line, and visible instructions in portrait and landscape. Repeat with **Use Game Options** and check that the subtitle restores the default selection.

During gameplay acceptance, select 30 FPS, relaunch with the original game present and look for `[IOSHost] applying system settings preference --fps-limit=30` in `host-log.txt`. Measure the resulting frame rate. Repeat with **Use Game Options** and verify that the game's existing preferences take effect.
