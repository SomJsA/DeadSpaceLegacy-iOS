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

On iPhone and iPad, start on the setup screen and use the button to select 30 FPS in Settings. Return to the same app process and verify the button subtitle, the `[IOSHost] setup frame-rate preference: 30 FPS on next launch` log line, and visible instructions in portrait and landscape. Repeat with **Use Game Options** and check that the subtitle restores the default selection.

During gameplay acceptance, select 30 FPS, relaunch with the original game present and look for `[IOSHost] applying system settings preference --fps-limit=30` in `host-log.txt`. Measure the resulting frame rate. Repeat with **Use Game Options** and verify that the game's existing preferences take effect.
