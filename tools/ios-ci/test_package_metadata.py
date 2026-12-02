"""Check device-family preparation without an Apple SDK or app package."""

from pathlib import Path
import plistlib
import unittest

from package_host import VERSION, bundle_metadata, output_directory
from simulator_smoke import IPHONE_SE3_SIMULATOR, select_simulator_device


class PackageMetadataTest(unittest.TestCase):
    def test_default_ipad_metadata(self):
        info, file_name = bundle_metadata()
        self.assertEqual(info['UIDeviceFamily'], [2])
        self.assertNotIn('UISupportedInterfaceOrientations', info)
        self.assertEqual(file_name, f'DS-NoJIT-iPad-Host-{VERSION}-unsigned.ipa')

    def test_universal_metadata_preserves_ipad_orientations(self):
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
        self.assertIsNone(file_name)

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


if __name__ == '__main__':
    unittest.main()
