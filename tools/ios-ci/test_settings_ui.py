import unittest

from settings_ui import BUNDLE_ID, DEFAULT, EMPTY_HOST, HOST_BOOTSTRAP, LIMITED
from settings_ui import parse_host_pid, verify_round_trip
from simulator_smoke import select_simulator_runtime


class SettingsUIEvidenceTest(unittest.TestCase):
    before = f'{HOST_BOOTSTRAP}\n{EMPTY_HOST}\n{DEFAULT}\n'
    tail = f'{LIMITED}\n{DEFAULT}\n'
    process = f'38\t0\tUIKitApplication:{BUNDLE_ID}[0x1][1]'

    def test_parse_unique_host_pid(self):
        listing = f'PID\tStatus\tLabel\n{self.process}\n10\t0\t{BUNDLE_ID}.other\n'
        self.assertEqual(parse_host_pid(listing), 38)

    def test_do_not_accept_missing_or_ambiguous_pid(self):
        for listing in (f'-\t0\t{BUNDLE_ID}', f'{self.process}\n39\t0\t{BUNDLE_ID}'):
            with self.subTest(listing=listing), self.assertRaisesRegex(RuntimeError, 'exactly one'):
                parse_host_pid(listing)

    def test_accept_new_changed_and_restored_preferences_in_same_process(self):
        result = verify_round_trip(self.before, self.before + self.tail, 38, 38)
        self.assertEqual(result, {'pid_before': 38, 'pid_after': 38, 'preferences_observed': [30, 0]})

    def test_do_not_accept_stale_or_out_of_order_messages(self):
        for tail in ('', f'{DEFAULT}\n{LIMITED}\n'):
            with self.subTest(tail=tail), self.assertRaisesRegex(RuntimeError, 'Expected fresh'):
                verify_round_trip(self.before, self.before + tail, 38, 38)

    def test_do_not_accept_replaced_log_or_relaunched_app(self):
        with self.assertRaisesRegex(RuntimeError, 'replaced'):
            verify_round_trip(self.before, self.tail, 38, 38)
        with self.assertRaisesRegex(RuntimeError, 'restarted'):
            verify_round_trip(self.before, self.before + self.before + self.tail, 38, 38)
        with self.assertRaisesRegex(RuntimeError, 'process changed'):
            verify_round_trip(self.before, self.before + self.tail, 38, 39)

    def test_prefer_the_requested_runtime_and_preserve_the_startup_smoke_default(self):
        runtimes = [
            {'identifier': 'com.apple.CoreSimulator.SimRuntime.iOS-18-5', 'version': '18.5', 'isAvailable': True},
            {'identifier': 'com.apple.CoreSimulator.SimRuntime.iOS-26-2', 'version': '26.2', 'isAvailable': True},
        ]
        self.assertEqual(select_simulator_runtime(runtimes, '18.5')['version'], '18.5')
        self.assertEqual(select_simulator_runtime(runtimes, '18.5.0')['version'], '18.5')
        self.assertEqual(select_simulator_runtime(runtimes)['version'], '26.2')
        with self.assertRaisesRegex(RuntimeError, 'iOS 26.3'):
            select_simulator_runtime(runtimes, '26.3')
