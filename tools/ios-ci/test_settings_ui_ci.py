from copy import deepcopy
import json
from pathlib import Path
import unittest
from zipfile import ZipInfo

from settings_ui_ci import (
    APP_NAME, ARTIFACT_ID, ARTIFACT_NAME, ARTIFACT_SHA256, BUNDLE_ID, REPOSITORY,
    REPOSITORY_ID, SETTINGS_PLIST, SOURCE_RUN, SOURCE_SHA, WORKFLOW,
    require_app_members, validate_manifest, validate_source,
)


class HostArtifactTest(unittest.TestCase):
    def setUp(self):
        repository = {'id': REPOSITORY_ID, 'full_name': REPOSITORY}
        self.run = {
            'id': SOURCE_RUN, 'path': WORKFLOW, 'head_sha': SOURCE_SHA,
            'status': 'completed', 'conclusion': 'success', 'event': 'workflow_dispatch',
            'repository': repository, 'head_repository': repository,
        }
        self.artifact = {
            'id': ARTIFACT_ID, 'name': ARTIFACT_NAME, 'expired': False, 'digest': f'sha256:{ARTIFACT_SHA256}',
            'workflow_run': {'id': SOURCE_RUN, 'head_sha': SOURCE_SHA,
                             'repository_id': REPOSITORY_ID, 'head_repository_id': REPOSITORY_ID},
        }

    def test_accept_only_the_pinned_run_and_artifact(self):
        validate_source(self.run, self.artifact)
        for field, value in (('expired', True), ('digest', 'sha256:' + '0' * 64), ('id', ARTIFACT_ID + 1)):
            with self.subTest(field=field), self.assertRaisesRegex(RuntimeError, field):
                validate_source(self.run, dict(self.artifact, **{field: value}))

    def test_reject_other_source_heads_or_forks(self):
        with self.assertRaisesRegex(RuntimeError, 'head_sha'):
            validate_source(dict(self.run, head_sha='0' * 40), self.artifact)
        other_fork = deepcopy(self.artifact)
        other_fork['workflow_run']['head_repository_id'] += 1
        with self.assertRaisesRegex(RuntimeError, 'head_repository_id'):
            validate_source(self.run, other_fork)

    def test_require_arm64_universal_simulator_without_a_guest(self):
        manifest = {
            'bundle_id': BUNDLE_ID, 'package_target': 'universal', 'device_family': [1, 2],
            'game_ipa_bundled': False, 'host_settings': SETTINGS_PLIST,
            'mach_o_slices': [{'architecture': 'arm64', 'bits': 64, 'platform': 'iPhoneSimulator'}],
        }
        validate_manifest(manifest)
        with self.assertRaisesRegex(RuntimeError, 'game_ipa_bundled'):
            validate_manifest(dict(manifest, game_ipa_bundled=True))
        with self.assertRaisesRegex(RuntimeError, 'package_target'):
            validate_manifest(dict(manifest, package_target='ipad', device_family=[2]))

    def test_app_archive_member_boundary(self):
        require_app_members([ZipInfo(f'{APP_NAME}/{SETTINGS_PLIST}')])
        for member in (f'{APP_NAME}/Documents/DeadSpace.ipa',
                       f'{APP_NAME}/embedded.mobileprovision', f'{APP_NAME}/../outside', 'a/surprise'):
            with self.subTest(member=member), self.assertRaisesRegex(RuntimeError, 'Unexpected'):
                require_app_members([ZipInfo(member)])


class SettingsWorkflowTest(unittest.TestCase):
    def test_stage_uses_only_the_narrow_job_and_always_preserves_its_evidence(self):
        root = Path(__file__).resolve().parents[2]
        workflow = json.loads((root / WORKFLOW).read_bytes())
        self.assertEqual(set(workflow['on']), {'workflow_dispatch'})
        self.assertIn('settings-ui', workflow['on']['workflow_dispatch']['inputs']['stage']['options'])
        self.assertIn("inputs.stage != 'settings-ui'", workflow['jobs']['apple']['if'])
        job = workflow['jobs']['settings_ui']
        self.assertEqual(job['if'], "${{ inputs.stage == 'settings-ui' }}")
        self.assertIn('Xcode_16.4.app', job['env']['DEVELOPER_DIR'])
        download = next(step['with'] for step in job['steps'] if step.get('id') == 'host')
        self.assertEqual(download['repository'], "${{ github.repository }}")
        self.assertEqual(download['run-id'], "${{ inputs.artifact_run }}")
        self.assertEqual(download['digest-mismatch'], 'error')
        evidence = job['steps'][-1]
        self.assertEqual(evidence['if'], 'always()')
        self.assertIn('settings-ui.xcresult/**', evidence['with']['path'])
        self.assertNotIn('.ipa', evidence['with']['path'])
