"""Check device-family preparation without an Apple SDK or app package."""

import json
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch

from package_host import ICON_FILES, BUILD, SETTINGS_PLIST, VERSION, bundle_metadata, output_directory, package
from simulator_smoke import IPHONE_SE3_SIMULATOR, select_simulator_device

IOS_CI = Path(__file__).resolve().parent


class PackageMetadataTest(unittest.TestCase):
    def test_version_consistent_across_device_and_simulator(self):
        for family in ('ipad', 'universal'):
            for sim in (False, True):
                with self.subTest(family=family, simulator=sim):
                    info, _ = bundle_metadata(simulator=sim, device_family=family)
                    self.assertEqual(info['CFBundleShortVersionString'], VERSION)
                    self.assertEqual(info['CFBundleVersion'], BUILD)
                    self.assertEqual(info['CFBundleDisplayName'], 'DeadSpaceMobile-Restored')

    def test_default_ipad_metadata(self):
        info, file_name = bundle_metadata()
        self.assertEqual(info['UIDeviceFamily'], [2])
        self.assertNotIn('UISupportedInterfaceOrientations', info)
        self.assertEqual(file_name, f'DS-NoJIT-iPad-Host-{VERSION}-unsigned.ipa')

    def test_iphone_allows_promotion_without_changing_ipad_only_metadata(self):
        key = 'CADisableMinimumFrameDurationOnPhone'
        for simulator in (False, True):
            with self.subTest(simulator=simulator):
                info, _ = bundle_metadata(simulator=simulator, device_family='universal')
                self.assertIs(plistlib.loads(plistlib.dumps(info))[key], True)
                ipad, _ = bundle_metadata(simulator=simulator, device_family='ipad')
                self.assertNotIn(key, ipad)

    def test_universal_device_metadata_allows_native_orientation_policy(self):
        info, file_name = bundle_metadata(device_family='universal')
        info = plistlib.loads(plistlib.dumps(info))
        self.assertEqual(info['UIDeviceFamily'], [1, 2])
        self.assertEqual(info['UISupportedInterfaceOrientations'], [
            'UIInterfaceOrientationPortrait',
            'UIInterfaceOrientationLandscapeLeft',
            'UIInterfaceOrientationLandscapeRight',
        ])
        self.assertEqual(
            info['UISupportedInterfaceOrientations~ipad'],
            bundle_metadata()[0]['UISupportedInterfaceOrientations~ipad'],
        )
        self.assertEqual(file_name, f'DS-NoJIT-Universal-Host-{VERSION}-unsigned.ipa')

    def test_simulator_platform_has_no_ipa_name(self):
        info, file_name = bundle_metadata(simulator=True, device_family='universal')
        self.assertEqual(info['CFBundleSupportedPlatforms'], ['iPhoneSimulator'])
        self.assertEqual(info['UIDeviceFamily'], [1, 2])
        self.assertEqual(info['UISupportedInterfaceOrientations'], [
            'UIInterfaceOrientationPortrait',
            'UIInterfaceOrientationLandscapeLeft',
            'UIInterfaceOrientationLandscapeRight',
        ])
        self.assertIsNone(file_name)

    def test_device_and_simulator_declare_the_linked_single_window_scene(self):
        for simulator in (False, True):
            with self.subTest(simulator=simulator):
                info, _ = bundle_metadata(simulator=simulator, device_family='universal')
                manifest = plistlib.loads(plistlib.dumps(info))['UIApplicationSceneManifest']
                self.assertFalse(manifest['UIApplicationSupportsMultipleScenes'])
                configuration, = manifest['UISceneConfigurations']['UIWindowSceneSessionRoleApplication']
                self.assertEqual(configuration['UISceneClassName'], 'UIWindowScene')
                self.assertEqual(configuration['UISceneDelegateClassName'], 'TouchHLEUIKitSceneDelegate')

    def test_universal_results_do_not_collide_with_ipad_packages(self):
        root = Path('checkout')
        self.assertEqual(output_directory(root, 'ipad'), root / 'apple-build-results')
        self.assertEqual(
            output_directory(root, 'universal'),
            root / 'apple-build-results/universal',
        )


class SimulatorSelectionTest(unittest.TestCase):
    def test_universal_selects_se3_and_ipad_retains_preference(self):
        se3 = {'name': 'iPhone SE (3rd generation)', 'identifier': IPHONE_SE3_SIMULATOR}
        ipad9 = {'name': 'iPad (9th generation)', 'identifier': 'ipad9'}
        ipad10 = {'name': 'iPad (10th generation)', 'identifier': 'ipad10'}
        types = [ipad9, se3, ipad10]
        self.assertEqual(select_simulator_device(types, 'universal'), se3)
        self.assertEqual(select_simulator_device(types, 'ipad'), ipad10)

    def test_missing_se3_reports_the_missing_simulator_type(self):
        other = {'name': 'iPhone 13', 'identifier': 'iphone13'}
        with self.assertRaisesRegex(RuntimeError, 'iPhone SE'):
            select_simulator_device([other], 'universal')


class HostSettingsTest(unittest.TestCase):
    def test_bundle_presents_the_supported_frame_rate_options(self):
        specifier, = plistlib.loads((IOS_CI / SETTINGS_PLIST).read_bytes())['PreferenceSpecifiers']
        self.assertEqual(specifier['Type'], 'PSMultiValueSpecifier')
        self.assertEqual(specifier['Key'], 'DSHostFrameRateLimit')
        self.assertEqual(specifier['DefaultValue'], 60)
        self.assertEqual(specifier['Values'], [-1, 0, 30, 60, 70, 90, 120])
        self.assertEqual(len(specifier['Titles']), len(specifier['Values']))

    def test_package_copies_settings_into_both_app_families(self):
        for family in ('ipad', 'universal'):
            with self.subTest(family=family), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                settings = root / 'tools/ios-ci' / SETTINGS_PLIST
                settings.parent.mkdir(parents=True)
                settings.write_bytes((IOS_CI / SETTINGS_PLIST).read_bytes())
                binary = root / 'test-host'
                binary.write_bytes(b'test fixture')
                (root / 'touchHLE_default_options.txt').write_bytes(b'')
                with patch('package_host.inspect_macho', return_value={'architectures': ['arm64']}), patch('package_host.compile_icons', fixture_icons):
                    app = package(root, binary, simulator=True, device_family=family)
                self.assertEqual((app / SETTINGS_PLIST).read_bytes(), settings.read_bytes())
                out = output_directory(root, family)
                manifest = json.loads((out / 'simulator-manifest.json').read_bytes())
                self.assertEqual(manifest['host_settings'], SETTINGS_PLIST)
                self.assertFalse(list(out.glob('*.ipa')))


    def test_strict_data_host_enables_trial_output_and_hud_support(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            settings = root / 'tools/ios-ci' / SETTINGS_PLIST
            settings.parent.mkdir(parents=True)
            settings.write_bytes((IOS_CI / SETTINGS_PLIST).read_bytes())
            binary = root / 'test-host'
            binary.write_bytes(b'test fixture')
            (root / 'touchHLE_default_options.txt').write_bytes(b'')
            with patch('package_host.inspect_macho', return_value={'architectures': ['arm64']}), patch('package_host.compile_icons', fixture_icons):
                app = package(root, binary, device_family='universal', performance=True,
                              performance_scale=3, strict_aot={})
            metadata = plistlib.loads((app / 'Info.plist').read_bytes())
            self.assertTrue(metadata['DSHostTrialHUD'])
            self.assertEqual(metadata['CFBundleDisplayName'], 'DeadSpaceMobile-Restored')
            self.assertIs(metadata['CADisableMinimumFrameDurationOnPhone'], True)


def fixture_icons(root, app, simulator):
    for name in ICON_FILES:
        (app / name).write_bytes(b'fixture')


class WorkflowDispatchTest(unittest.TestCase):
    def test_manual_apple_job_passes_the_device_family_and_keeps_its_outputs(self):
        workflow = json.loads((IOS_CI.parents[1] / '.github/workflows/ios-host.yml').read_bytes())
        inputs = workflow['on']['workflow_dispatch']['inputs']
        self.assertIn('device-host', inputs['stage']['options'])
        self.assertEqual(inputs['device_family']['default'], 'ipad')
        self.assertIn('universal', inputs['device_family']['options'])
        job = workflow['jobs']['apple']
        build = next(step for step in job['steps'] if step.get('name') == 'Core tests and complete iOS build')
        self.assertEqual(build['env']['DEVICE_FAMILY'], '${{ inputs.device_family }}')
        self.assertIn('--device-family "$DEVICE_FAMILY"', build['run'])
        self.assertIn('apple-build-results/universal', job['env']['IOS_EVIDENCE_DIRECTORY'])
        artifacts = next(step['with'] for step in job['steps'] if step.get('name') == 'Keep build evidence')
        self.assertIn('${{ env.IOS_EVIDENCE_DIRECTORY }}/*.ipa', artifacts['path'].splitlines())


if __name__ == '__main__':
    unittest.main()
