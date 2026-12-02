"""Exercise Host Settings with one pinned, previously built simulator artifact."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import stat
import subprocess
import sys
import tempfile
import zipfile

from package_host import BUNDLE_ID, SETTINGS_PLIST, inspect_macho

REPOSITORY = 'SomJsA/DeadSpaceLegacy-iOS-NoJIT'
REPOSITORY_ID = 1443886295
WORKFLOW = '.github/workflows/ios-host.yml'
SOURCE_RUN = 46799574441
SOURCE_SHA = '3291e73eb7b37e954f4cdb7f34b81b5aff536ab6'
ARTIFACT_ID = 15566208444
ARTIFACT_NAME = 'apple-nojit-build-evidence'
ARTIFACT_SHA256 = '01b83afd962acdce6be6969877851e4da658821c7ca81a0dfdc7a1e88f3225b6'
APP_NAME = 'DSNoJITHost.app'
SCRIPT = Path(__file__).with_name('settings_ui.py')


def require_fields(value, expected, origin):
    for field, wanted in expected.items():
        if value.get(field) != wanted:
            raise RuntimeError(f'{origin} has unexpected {field}')


def validate_source(run, artifact):
    require_fields(run, {
        'id': SOURCE_RUN, 'path': WORKFLOW, 'head_sha': SOURCE_SHA,
        'status': 'completed', 'conclusion': 'success', 'event': 'workflow_dispatch',
    }, 'Native host workflow run')
    for key in ('repository', 'head_repository'):
        require_fields(run[key], {'id': REPOSITORY_ID, 'full_name': REPOSITORY}, key)
    require_fields(artifact, {
        'id': ARTIFACT_ID, 'name': ARTIFACT_NAME, 'expired': False, 'digest': f'sha256:{ARTIFACT_SHA256}',
    }, 'Native host artifact')
    require_fields(artifact['workflow_run'], {
        'id': SOURCE_RUN, 'head_sha': SOURCE_SHA,
        'repository_id': REPOSITORY_ID, 'head_repository_id': REPOSITORY_ID,
    }, 'Artifact workflow origin')


def github_json(path):
    return json.loads(subprocess.check_output(
        ['gh', 'api', f'repos/{REPOSITORY}/actions/{path}'], text=True, timeout=30,
    ))


def verify(evidence):
    if (os.environ['GITHUB_REPOSITORY'] != REPOSITORY
            or os.environ['NATIVE_ARTIFACT_RUN'] != str(SOURCE_RUN)
            or os.environ['PACKAGE_TARGET'] != 'universal'):
        raise RuntimeError('The UI job requires the pinned same-repository universal simulator run')
    run = github_json(f'runs/{SOURCE_RUN}')
    artifact = github_json(f'artifacts/{ARTIFACT_ID}')
    validate_source(run, artifact)
    record = {
        'repository': REPOSITORY, 'native_run_id': SOURCE_RUN, 'native_head_sha': SOURCE_SHA,
        'native_run_attempt': run['run_attempt'], 'artifact_id': ARTIFACT_ID,
        'artifact_digest': artifact['digest'], 'settings_test_head_sha': os.environ['GITHUB_SHA'],
    }
    (evidence / 'settings-ui-source.json').write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8')
    with Path(os.environ['GITHUB_OUTPUT']).open('a', encoding='utf-8') as output:
        output.write(f'artifact-id={ARTIFACT_ID}\n')
    print(json.dumps(record))


def validate_manifest(manifest):
    require_fields(manifest, {
        'bundle_id': BUNDLE_ID, 'package_target': 'universal', 'device_family': [1, 2],
        'game_ipa_bundled': False, 'host_settings': SETTINGS_PLIST,
        'mach_o_slices': [{'architecture': 'arm64', 'bits': 64, 'platform': 'iPhoneSimulator'}],
    }, 'Simulator host manifest')


def require_app_members(entries):
    for entry in entries:
        member = PurePosixPath(entry.filename)
        if (not member.parts or member.parts[0] != APP_NAME or '..' in member.parts or '\\' in entry.filename
                or member.suffix.lower() in ('.ipa', '.mobileprovision')
                or stat.S_ISLNK(entry.external_attr >> 16)):
            raise RuntimeError(f'Unexpected simulator app member {entry.filename}')


def extract_app(download, temporary):
    files = list(download.iterdir())
    if len(files) != 1 or not files[0].is_file():
        raise RuntimeError('Expected a single downloaded archive')
    source = files[0]
    if hashlib.sha256(source.read_bytes()).hexdigest() != ARTIFACT_SHA256:
        raise RuntimeError('Downloaded artifact differs from the pinned archive digest')
    app_archive = temporary / 'simulator-app.zip'
    with zipfile.ZipFile(source) as artifact:
        validate_manifest(json.loads(artifact.read('simulator-manifest.json')))
        with artifact.open(app_archive.name) as inner, app_archive.open('wb') as archive:
            shutil.copyfileobj(inner, archive)
    with zipfile.ZipFile(app_archive) as archive:
        require_app_members(archive.infolist())
        if f'{APP_NAME}/{SETTINGS_PLIST}' not in archive.namelist():
            raise RuntimeError('The prebuilt simulator app is missing Host Settings')
    subprocess.run(['ditto', '-x', '-k', str(app_archive), str(temporary)], timeout=30, check=True)
    app = temporary / APP_NAME
    inspect_macho(app / 'DSNoJITHost', simulator=True)
    return app


def exercise(evidence):
    download = Path(os.environ['HOST_ARCHIVE_DIRECTORY'])
    with tempfile.TemporaryDirectory(prefix='settings-app-', dir=os.environ['RUNNER_TEMP']) as temporary:
        app = extract_app(download, Path(temporary))
        test = subprocess.run([sys.executable, str(SCRIPT), str(app), '--runtime', '18.5'])
    for result in evidence.glob('settings-ui-*/settings-ui.xcresult'):
        summary = subprocess.run(
            ['xcrun', 'xcresulttool', 'get', 'test-results', 'summary', '--path', str(result)],
            text=True, stdout=subprocess.PIPE, timeout=30,
        )
        if summary.returncode == 0:
            result.with_name('settings-ui-summary.json').write_text(summary.stdout, encoding='utf-8')
    return test.returncode


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stage', choices=['verify', 'exercise'])
    arguments = parser.parse_args()
    evidence_dir = Path(os.environ['SETTINGS_EVIDENCE'])
    if arguments.stage == 'verify':
        verify(evidence_dir)
    else:
        raise SystemExit(exercise(evidence_dir))
