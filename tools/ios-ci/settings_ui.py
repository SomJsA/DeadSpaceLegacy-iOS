"""Verify the Settings round trip on a fresh simulator with a prebuilt host."""
import argparse
import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile

from package_host import BUNDLE_ID, DEVICE_FAMILIES, output_directory

ROOT = Path(__file__).resolve().parents[2]
PROJECT = Path(__file__).with_name('HostSettingsUITests.xcodeproj')
DEFAULT = '[IOSHost] setup frame-rate preference: Use Game Options on next launch'
LIMITED = '[IOSHost] setup frame-rate preference: 30 FPS on next launch'
EMPTY_HOST = '[IOSHost] original guest absent; showing mobile setup screen'
HOST_BOOTSTRAP = '[IOSHost] resource directory restored after SDL UIKit bootstrap'


def parse_host_pid(processes):
    pids = []
    for line in processes.splitlines():
        fields = line.split(maxsplit=2)
        if len(fields) == 3 and fields[0].isdigit():
            label = fields[2].partition('[')[0]
            if label in (BUNDLE_ID, 'UIKitApplication:' + BUNDLE_ID):
                pids.append(int(fields[0]))
    if len(pids) != 1 or pids[0] <= 0:
        raise RuntimeError('Expected exactly one running host process in the simulator')
    return pids[0]


def host_pid(udid):
    processes = subprocess.check_output(
        ['xcrun', 'simctl', 'spawn', udid, 'launchctl', 'list'],
        timeout=20, text=True,
    )
    return parse_host_pid(processes)


def verify_round_trip(before, after, before_pid, after_pid):
    if before_pid != after_pid:
        raise RuntimeError('Host process changed during the Settings round trip')
    if not after.startswith(before):
        raise RuntimeError('The host log was replaced during the Settings round trip')
    added = after[len(before):].splitlines()
    if HOST_BOOTSTRAP in added or EMPTY_HOST in added:
        raise RuntimeError('The host restarted during the Settings round trip')
    try:
        changed = added.index(LIMITED)
        added.index(DEFAULT, changed + 1)
    except ValueError:
        raise RuntimeError('Expected fresh 30 FPS and restored default log entries in that order') from None
    return {'pid_before': before_pid, 'pid_after': after_pid, 'preferences_observed': [30, 0]}


def run_settings_ui(udid, log, out):
    before = log.read_text(encoding='utf-8')
    if not {EMPTY_HOST, DEFAULT}.issubset(before.splitlines()):
        raise RuntimeError('The empty host did not start with the default frame rate')
    before_pid = host_pid(udid)
    test_output = out / 'settings-ui-xcodebuild.log'
    try:
        with tempfile.TemporaryDirectory(prefix='xcode-', dir=out) as derived, test_output.open('w', encoding='utf-8') as stream:
            subprocess.run([
                'xcodebuild', '-project', str(PROJECT), '-scheme', 'HostSettingsUITests',
                '-destination', f'platform=iOS Simulator,id={udid}',
                '-parallel-testing-enabled', 'NO', '-derivedDataPath', derived,
                '-resultBundlePath', str(out / 'settings-ui.xcresult'),
                '-only-testing:HostSettingsUITests/HostSettingsUITests/testFrameRateRoundTrip',
                'test',
            ], stdout=stream, stderr=subprocess.STDOUT, timeout=360, check=True)
    finally:
        after = log.read_text(encoding='utf-8')
        (out / 'settings-ui-host-log.txt').write_text(after, encoding='utf-8')
    return verify_round_trip(before, after, before_pid, host_pid(udid))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('app', type=Path, help='a simulator DSNoJITHost.app with Host Settings')
    parser.add_argument('--device-family', choices=DEVICE_FAMILIES, default='universal')
    parser.add_argument('--runtime', help='installed iOS runtime version (default: active simulator SDK version)')
    args = parser.parse_args()
    if sys.platform != 'darwin':
        parser.error('the UI round trip requires macOS with Xcode and an installed iOS simulator runtime')
    app = args.app.resolve()
    if app.suffix != '.app' or not (app / 'Info.plist').is_file():
        parser.error('expected the DSNoJITHost.app directory from the simulator artifact')
    with (app / 'Info.plist').open('rb') as stream:
        info = plistlib.load(stream)
    required_devices = DEVICE_FAMILIES[args.device_family]
    if (info.get('CFBundleIdentifier') != BUNDLE_ID
            or info.get('CFBundleSupportedPlatforms') != ['iPhoneSimulator']
            or not set(required_devices).issubset(info.get('UIDeviceFamily', []))):
        parser.error('expected the simulator host app for the requested package target')

    from simulator_smoke import smoke

    version = args.runtime or subprocess.check_output(
        ['xcrun', '--sdk', 'iphonesimulator', '--show-sdk-version'], text=True, timeout=20,
    ).strip()
    parent = output_directory(ROOT, args.device_family)
    parent.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix='settings-ui-', dir=parent))
    print(f'Settings UI evidence directory\n{out}', flush=True)
    with tempfile.TemporaryDirectory(prefix='host-', dir=out) as temporary:
        working_app = shutil.copytree(app, Path(temporary) / app.name, symlinks=True)
        smoke(ROOT, working_app, device_family=args.device_family, settings_ui_output=out, runtime_version=version)
    print(f'Settings round trip verified in {out / "simulator-smoke.json"}')


if __name__ == '__main__':
    main()
