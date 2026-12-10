"""Package the complete native host, validate its binary and expose limitations."""
from pathlib import Path
import hashlib
import json
import os
import plistlib
import re
import shutil
import stat
import struct
import zipfile

VERSION='0.89'
BUILD='89'
BUNDLE_ID='dev.somjs.deadspacelegacy.nojithost'
DEVICE_FAMILIES = {'ipad': (2,), 'universal': (1, 2)}
SETTINGS_PLIST = 'Settings.bundle/Root.plist'


def output_directory(root, device_family):
    out = Path(root) / 'apple-build-results'
    return out if device_family == 'ipad' else out / device_family


def audit_resources(root, *, device_family='ipad'):
    root=Path(root)
    font_names=sorted(set(re.findall(r'Self::from_resource_file\("([^"\n]+)"\)',(root/'src/font.rs').read_text(encoding='utf-8'))))
    for name in font_names:
        file=root/'touchHLE_fonts'/name
        assert file.is_file(), 'Required HLE font missing: '+name
        with file.open('rb') as stream:magic=stream.read(4)
        assert magic in (b'\x00\x01\x00\x00',b'OTTO',b'ttcf'), 'Invalid font header: '+name
    mobile=root/'touchHLE_ds_fonts/SweiShearSansCJKsc-Medium.ttf'
    expected=json.loads((root/'dev-docs/IOS-ANDROID-BASELINE.json').read_text(encoding='utf-8'))['mobile_font_sha256']
    assert mobile.is_file() and hashlib.sha256(mobile.read_bytes()).hexdigest()==expected, 'Android CJK font differs'
    dylibs=sorted((root/'touchHLE_dylibs').glob('*.dylib'))
    assert dylibs
    for file in dylibs:
        with file.open('rb') as stream:magic=stream.read(4)
        assert magic in (b'\xce\xfa\xed\xfe',b'\xca\xfe\xba\xbe',b'\xbe\xba\xfe\xca'), 'Invalid guest support library: '+file.name
    result={'required_fonts':font_names,'fonts_checked':len(font_names),'support_libraries_checked':len(dylibs),'status':'passed'}
    out = output_directory(root, device_family)
    out.mkdir(parents=True, exist_ok=True)
    (out/'resource-audit.json').write_text(json.dumps(result,indent=2)+'\n',encoding='utf-8')
    return result

def inspect_macho(path, simulator=False):
    b=Path(path).read_bytes()
    h=struct.unpack_from('<8I',b)
    assert h[0]==0xfeedfacf and h[1]==0x0100000c and h[3]==2, 'Expected ARM64 executable'
    assert not h[6]&0x20000, 'Executable stack flag is forbidden'
    offset=32;segments=[];libraries=[];build=None;signature=False
    for _ in range(h[4]):
        cmd,size=struct.unpack_from('<II',b,offset)
        assert size>=8 and offset+size<=32+h[5]
        if cmd==0x19:
            name=b[offset+8:offset+24].split(b'\0')[0].decode()
            vm,vmbytes,start,length,maxprot,initprot,sections,flags=struct.unpack_from('<4Q4I',b,offset+24)
            assert not (maxprot&2 and maxprot&4) and not (initprot&2 and initprot&4), 'W+X segment'
            assert start+length<=len(b)
            segments.append(dict(name=name,maximum_protection=maxprot,initial_protection=initprot))
        elif cmd==0x32:
            platform,minimum,sdk,tools=struct.unpack_from('<4I',b,offset+8)
            assert platform==(7 if simulator else 2), 'Wrong Apple platform'
            assert minimum==0xf0000, 'Minimum OS differs from 15.0'
            build=dict(platform=platform,minimum_os='15.0',sdk=f'{sdk>>16}.{(sdk>>8)&255}.{sdk&255}')
        elif cmd in (0xc,0x80000018,0x8000001f,0x80000023):
            start=struct.unpack_from('<I',b,offset+8)[0]
            name=b[offset+start:offset+size].split(b'\0')[0].decode()
            assert name.startswith(('/System/Library/','/usr/lib/')), 'Unbundled library: '+name
            libraries.append(name)
        elif cmd==0x1d:signature=True
        offset+=size
    assert build and offset==32+h[5]
    return dict(architectures=['arm64'],segments=segments,build=build,system_libraries=libraries,code_signature_load_command=signature,sha256=hashlib.sha256(b).hexdigest(),bytes=len(b))

def add_file(archive,source,name,executable=False):
    item=zipfile.ZipInfo(name,date_time=(2026,11,3,0,0,0));item.create_system=3
    item.external_attr=(stat.S_IFREG|(0o755 if executable else 0o644))<<16
    item.compress_type=zipfile.ZIP_DEFLATED
    archive.writestr(item,Path(source).read_bytes())

def bundle_metadata(simulator=False, device_family='ipad'):
    device_ids = list(DEVICE_FAMILIES[device_family])
    portrait = 'UIInterfaceOrientationPortrait'
    landscapes = [
        'UIInterfaceOrientationLandscapeLeft',
        'UIInterfaceOrientationLandscapeRight',
    ]
    info = {
        'CFBundleDevelopmentRegion': 'en',
        'CFBundleExecutable': 'DSNoJITHost',
        'CFBundleIdentifier': BUNDLE_ID,
        'CFBundleInfoDictionaryVersion': '6.0',
        'CFBundleName': 'DSNoJITHost',
        'CFBundleDisplayName': 'DS NoJIT Host',
        'CFBundlePackageType': 'APPL',
        'CFBundleShortVersionString': VERSION,
        'CFBundleVersion': BUILD,
        'CFBundleSupportedPlatforms': ['iPhoneSimulator' if simulator else 'iPhoneOS'],
        'LSRequiresIPhoneOS': True,
        'MinimumOSVersion': '15.0',
        'UIDeviceFamily': device_ids,
        'UIFileSharingEnabled': True,
        'LSSupportsOpeningDocumentsInPlace': True,
        'NSMotionUsageDescription': 'Use device tilt as accelerometer input for the legacy game.',
        'UIApplicationSupportsIndirectInputEvents': True,
        'UILaunchScreen': {},
        'UIApplicationSceneManifest': {
            'UIApplicationSupportsMultipleScenes': False,
            'UISceneConfigurations': {
                'UIWindowSceneSessionRoleApplication': [{
                    'UISceneConfigurationName': 'TouchHLE',
                    'UISceneClassName': 'UIWindowScene',
                    'UISceneDelegateClassName': 'TouchHLEUIKitSceneDelegate',
                }],
            },
        },
        'UIRequiresFullScreen': True,
        'UISupportedInterfaceOrientations~ipad': [
            portrait, 'UIInterfaceOrientationPortraitUpsideDown', *landscapes,
        ],
    }
    if 1 in device_ids:
        info['UISupportedInterfaceOrientations'] = [portrait, *landscapes] if simulator else landscapes
    model = 'Universal' if 1 in device_ids else 'iPad'
    ipa_name = None if simulator else f'DS-NoJIT-{model}-Host-{VERSION}-unsigned.ipa'
    return info, ipa_name


def package(root, binary, simulator=False, *, device_family='ipad', performance=False,
            performance_scale=1, strict_aot=None):
    info, ipa_name = bundle_metadata(simulator, device_family)
    if performance:
        info['CFBundleDisplayName'] = 'DSL Perf Lighting 3×' if performance_scale == 3 else 'DSL Perf Lighting'
        info['DSLPerformanceCapture'] = True
        info['DSLVisualParity'] = True
        info['DSLInternalScale'] = performance_scale
    root = Path(root)
    out = output_directory(root, device_family)
    if strict_aot is not None:
        if simulator or not performance or performance_scale != 3:
            raise ValueError('Strict AOT packaging requires the 3× device host')
        info['CFBundleDisplayName'] = 'DSL Strict AOT 3×'
        info['DSLStrictAOT'] = True
        info['DSHostTrialHUD'] = True
        out = out / 'strict-aot'
        ipa_name = ipa_name.replace('DS-NoJIT-', 'DS-AOT-', 1)
    kind = 'simulator' if simulator else 'device'
    app = out / kind / 'Payload/DSNoJITHost.app'
    app.mkdir(parents=True)
    executable = app / info['CFBundleExecutable']
    shutil.copy2(binary, executable)
    executable.chmod(0o755)
    macho = inspect_macho(executable, simulator)
    (app/'Info.plist').write_bytes(plistlib.dumps(info,sort_keys=True))
    settings = app / SETTINGS_PLIST
    settings.parent.mkdir()
    shutil.copyfile(root / 'tools/ios-ci' / SETTINGS_PLIST, settings)
    resources=[]
    for directory in ['touchHLE_fonts','touchHLE_dylibs','touchHLE_ds_fonts']:
        resources += [f for f in (root/directory).rglob('*') if f.is_file()]
    resources += [root/'touchHLE_default_options.txt']
    assert len(resources)<=128 and sum(f.stat().st_size for f in resources)<=64*1024*1024
    with zipfile.ZipFile(app/'host-resources.zip','x') as archive:
        for f in sorted(resources):add_file(archive,f,f.relative_to(root).as_posix())
    with zipfile.ZipFile(app/'host-resources.zip') as archive:assert archive.testzip() is None
    ipa=None
    if ipa_name:
        ipa = out / ipa_name
        payload_prefix = 'Payload/DSNoJITHost.app/'
        files = (executable.name, 'Info.plist', 'host-resources.zip', SETTINGS_PLIST)
        with zipfile.ZipFile(ipa,'x') as archive:
            for name in sorted(files):
                add_file(archive, app / name, payload_prefix + name, name == executable.name)
        with zipfile.ZipFile(ipa) as archive:
            assert archive.testzip() is None
            assert set(archive.namelist()) == {payload_prefix + name for name in files}
            assert plistlib.loads(archive.read(payload_prefix+'Info.plist'))==info
            assert archive.read(payload_prefix + SETTINGS_PLIST) == settings.read_bytes()
    manifest={'version':VERSION,'build':BUILD,'bundle_id':BUNDLE_ID,'device_family':info['UIDeviceFamily'],
              'package_target':device_family,'performance_capture':performance,
              'performance_internal_scale':performance_scale if performance else None,
              'host_settings':SETTINGS_PLIST,
              'minimum_os_version':'15.0','developer_signed':False,'requires_local_signing':not simulator,
              'provisioning_profile':False,'entitlements':{},'jit':False,'wx_segments':False,
              'embedded_native_frameworks':[],'embedded_native_dylibs':[],
              'hle_support_libraries':'ARM32 guest support data in host-resources.zip, never native executable code',
              'cpu_features':['cpu-interpreter'] if strict_aot is None else ['cpu-aot-strict'],
              'game_ipa_bundled':False,'bundled_game_schema':1,
              'macho':macho,'runtime_validation':'pending','known_limitations':[
              'Physical-device game execution remains pending',
              'Simulator mobile setup smoke is not full-game or real-device acceptance',
              'No claims for game graphics, audio, touch, lifecycle, saves or performance'],
              'implementation_commit':os.environ.get('GITHUB_SHA'),
              'acceptance_steps':['Sign this host IPA locally for the intended device',
              'In the launcher import an original 1.3.34 IPA or matching marker, then tap Play',
              'Check native game output, input, HD text and story-save editor',
              'Export the game folder from Saves into an external Files provider',
              'Verify a fresh signed test identity can restore that folder and reopen its progress']}
    manifest.update(architectures=macho['architectures'], mach_o_slices=[{'architecture':'arm64','bits':64,'platform':'iPhoneSimulator' if simulator else 'iPhoneOS'}], signed=False, provisioning_profile_included=False, embedded_frameworks=[], embedded_dynamic_libraries=[], additional_resource_packages=[], baseline_platform='android', android_baseline_commit='9cb5f50775a590c639aabf47907845f06b300e88', expected_first_screen='Native resource launcher with Play, Import, Options and Saves', source_origin=json.loads((root/'SOURCE-ORIGIN.json').read_text(encoding='utf-8')) if (root/'SOURCE-ORIGIN.json').exists() else None)
    if strict_aot is not None:
        manifest['aot'] = {key: value for key, value in strict_aot.items() if key != 'compiled_inputs'}
        manifest['aot']['runtime_interpreter_fallback'] = False
    if ipa:manifest.update(file_name=ipa.name,file_bytes=ipa.stat().st_size,sha256=hashlib.sha256(ipa.read_bytes()).hexdigest())
    (out/(kind+'-manifest.json')).write_text(json.dumps(manifest,indent=2)+'\n',encoding='utf-8')
    return app
