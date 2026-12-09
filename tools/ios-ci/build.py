"""Central Apple-toolchain checks for the complete no-JIT HLE core."""
import argparse
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import time

from package_host import DEVICE_FAMILIES, audit_resources, output_directory, package

ROOT = Path(__file__).resolve().parents[2]
SDL_SOURCE = 'vendor/rust-sdl2/sdl2-sys/SDL'
DEVICE_TARGET = ('aarch64-apple-ios', 'iphoneos')
SIMULATOR_TARGET = ('aarch64-apple-ios-sim', 'iphonesimulator')
HOST_TARGETS = {
    'device-host': (DEVICE_TARGET,),
    'device-perf': (DEVICE_TARGET,),
    'device-perf-3x': (DEVICE_TARGET,),
    'device-aot': (DEVICE_TARGET,),
    'integrated': (DEVICE_TARGET, SIMULATOR_TARGET),
    'simulator': (SIMULATOR_TARGET,),
}

def run(args, label, env=None, cwd=ROOT):
    started = time.time()
    with (OUT / (label + '.log')).open('w', encoding='utf-8') as log:
        p = subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        for line in p.stdout:
            log.write(line)
            print(line, end='', flush=True)
        code = p.wait()
    result = dict(label=label, command=args, exit_code=code, seconds=round(time.time()-started, 2))
    (OUT / (label + '.json')).write_text(json.dumps(result, indent=2)+'\n', encoding='utf-8')
    if code:
        raise SystemExit(code)
    return result

def prepare_sdl_scenes():
    apply = ['git', '-c', 'core.autocrlf=false', 'apply', '--directory=' + SDL_SOURCE]
    patches = [Path(__file__).with_name(name) for name in (
        'sdl2-uikit-scenes.patch',
        'sdl2-uikit-keyboard-teardown.patch',
        'sdl2-uikit-detached-controller.patch',
        'sdl2-uikit-r7-active-scene.patch',
    )]
    # The newest patch depends on the earlier ones. If it is already applied,
    # an older patch's reverse-check may fail because the newer patch changed
    # its context; the whole chain is already complete in that case.
    if subprocess.run([*apply, '--reverse', '--check', str(patches[-1])], cwd=ROOT,
                      capture_output=True).returncode == 0:
        return
    for patch in patches:
        if subprocess.run([*apply, '--reverse', '--check', str(patch)], cwd=ROOT,
                          capture_output=True).returncode == 0:
            continue
        subprocess.run([*apply, '--check', str(patch)], cwd=ROOT, check=True)
        subprocess.run([*apply, str(patch)], cwd=ROOT, check=True)


parser = argparse.ArgumentParser()
parser.add_argument('--stage', choices=['check', 'device-library', *HOST_TARGETS], default='check')
parser.add_argument(
    '--device-family',
    choices=DEVICE_FAMILIES,
    default='ipad',
    help='host package target (default: ipad; universal adds iPhone and uses an SE 3 setup smoke test when building a simulator host)',
)
parser.add_argument('--aot-code', type=Path, help='local output directory from the fixed guest AOT translator')
parser.add_argument('--aot-objects', type=Path, help='locally cross-compiled and verified ARM64 objects')
args = parser.parse_args()
strict_aot = args.stage == 'device-aot'
if strict_aot != (args.aot_code is not None):
    parser.error('--aot-code is required for device-aot and must be omitted for other stages')
if args.aot_objects is not None and not strict_aot:
    parser.error('--aot-objects requires device-aot')
if sys.platform != 'darwin':
    raise SystemExit('This stage requires real macOS with Xcode and the Apple iOS SDK.')
prepare_sdl_scenes()
OUT = output_directory(ROOT, args.device_family)
if strict_aot:
    OUT = OUT / 'strict-aot'
OUT.mkdir(parents=True, exist_ok=True)
sdk = subprocess.check_output(['xcrun','--sdk','iphoneos','--show-sdk-path'], text=True).strip()
clang = subprocess.check_output(['xcrun','--sdk','iphoneos','--find','clang'], text=True).strip()
clangxx = subprocess.check_output(['xcrun','--sdk','iphoneos','--find','clang++'], text=True).strip()
assert (Path(sdk) / 'usr/include/stdio.h').is_file(), 'Real SDK headers unavailable'
env = os.environ.copy()
env.update(SDKROOT=sdk, IPHONEOS_DEPLOYMENT_TARGET='15.0', CMAKE_GENERATOR='Ninja',
           CMAKE_TOOLCHAIN_FILE=str(ROOT/'tools/ios-ci/Toolchain.cmake'),
           CARGO_TARGET_DIR=str(ROOT/'apple-target'),
           CC_aarch64_apple_ios=clang, CXX_aarch64_apple_ios=clangxx,
           CMAKE_POLICY_VERSION_MINIMUM='3.5')
frameworks = ['AudioToolbox','AVFoundation','CoreAudio','CoreBluetooth','CoreFoundation',
              'CoreGraphics','CoreHaptics','CoreMotion','Foundation','GameController',
              'Metal','OpenGLES','QuartzCore','UIKit']
flags = []
for framework in frameworks:
    flags += ['-C','link-arg=-framework','-C','link-arg='+framework]
env.pop('RUSTFLAGS', None)
env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join(flags)
aot_receipt = None
if strict_aot:
    from aot_build import accept_precompiled_objects, assert_link_inputs, assert_native_dispatch, write_link_inputs
    source_list, aot_receipt = write_link_inputs(args.aot_code, OUT)
    env['TOUCHHLE_AOT_LINK_INPUTS'] = str(source_list.resolve())
    if args.aot_objects is not None:
        objects = accept_precompiled_objects(args.aot_objects, aot_receipt, ROOT, OUT)
        env['TOUCHHLE_AOT_LINK_INPUTS'] = str(objects.resolve())

metadata = {'host':platform.platform(),'sdk':sdk,'deployment_target':'15.0',
            'cpu_backend':'static-aot' if strict_aot else 'interpreter',
            'jit':False,'game_data_uploaded':False,
            'stage':args.stage,'package_target':args.device_family,'device_runtime':'not tested'}
(OUT/'environment.json').write_text(json.dumps(metadata, indent=2)+'\n', encoding='utf-8')
run(['rustc','-vV'], 'rust-version')
run(['xcodebuild','-version'], 'xcode-version')
if args.stage != 'simulator':
    run(['cargo','test','--release','--manifest-path','src/cpu/arm_interpreter/Cargo.toml'], 'portable-core-tests')
if args.stage in HOST_TARGETS:
    from simulator_smoke import smoke
    audit_resources(ROOT, device_family=args.device_family)
    if args.stage != 'simulator':
        run(['cargo','test','--locked','--manifest-path','tools/ios-ci/resource-cache-tests/Cargo.toml'], 'resource-cache-tests')
    env['CARGO_BUILD_JOBS']='2'
    for target, sdk_name in HOST_TARGETS[args.stage]:
        active=env.copy()
        active['SDKROOT']=subprocess.check_output(['xcrun','--sdk',sdk_name,'--show-sdk-path'],text=True).strip()
        compiler=subprocess.check_output(['xcrun','--sdk',sdk_name,'--find','clang'],text=True).strip()
        compilerxx=subprocess.check_output(['xcrun','--sdk',sdk_name,'--find','clang++'],text=True).strip()
        key=target.replace('-','_')
        active['CC_'+key]=compiler;active['CXX_'+key]=compilerxx
        performance = args.stage in ('device-perf', 'device-perf-3x', 'device-aot')
        performance_scale = 3 if args.stage in ('device-perf-3x', 'device-aot') else 1
        profile = 'ios-performance' if performance else 'ios-integration'
        features = 'static,cpu-aot-strict' if strict_aot else 'static,cpu-interpreter'
        if performance:
            features += ',ios-perf-3x' if performance_scale == 3 else ',ios-perf-capture'
        run(['cargo','build','--locked','--bin','touchHLE','--profile',profile,'--target',target,
             '--no-default-features','--features',features],target+'-full-host',active)
        binary = ROOT / 'apple-target' / target / profile / 'touchHLE'
        scene_symbols = subprocess.check_output(['xcrun', 'nm', '-U', str(binary)], text=True)
        if '_OBJC_CLASS_$_TouchHLEUIKitSceneDelegate' not in scene_symbols:
            raise RuntimeError('iOS host is missing the UIKit scene delegate')
        if performance:
            import shutil
            dsym = OUT / 'iOS-Performance.dSYM'
            run(['xcrun', 'dsymutil', str(binary), '-o', str(dsym)], 'performance-symbols')
            shutil.make_archive(str(dsym), 'zip', root_dir=dsym.parent, base_dir=dsym.name)
            stripped = OUT / 'ios-perf-host'
            run(['xcrun', 'strip', '-S', '-o', str(stripped), str(binary)], 'performance-strip')
            run(['xcrun', 'dwarfdump', '--uuid', str(stripped), str(dsym)], 'performance-uuid')
            binary = stripped
        if strict_aot:
            assert_link_inputs(aot_receipt)
            run(['xcrun', 'nm', '-U', str(binary)], 'strict-aot-native-symbols')
            symbols = (OUT/'strict-aot-native-symbols.log').read_text(encoding='utf-8')
            assert_native_dispatch(symbols)
            (OUT/'AOT-LINKAGE-VERIFIED.json').write_text(
                json.dumps(aot_receipt, indent=2) + '\n', encoding='utf-8',
            )
        app = package(
            ROOT,
            binary,
            target.endswith('-sim'),
            device_family=args.device_family,
            performance=performance,
            performance_scale=performance_scale,
            strict_aot=aot_receipt,
        )
        if target.endswith('-sim'):
            try:
                smoke(ROOT, app, device_family=args.device_family)
            finally:
                import shutil
                shutil.make_archive(str(OUT/'simulator-app'),'zip',root_dir=app.parent,base_dir=app.name)
    print('Requested host stage complete. Physical-device game execution remains pending.')
    raise SystemExit(0)
cmd = ['cargo', 'check' if args.stage=='check' else 'build', '--locked', '--lib',
       '--target','aarch64-apple-ios','--no-default-features','--features','static,cpu-interpreter']
if args.stage != 'check':
    cmd += ['--release']
run(cmd, 'complete-ios-core-'+args.stage, env)
if args.stage == 'device-library':
    library = ROOT/'apple-target/aarch64-apple-ios/release/libtouchHLE.dylib'
    if library.exists():
        import shutil
        shutil.copy2(library, OUT/library.name)
        run(['xcrun','otool','-L',str(library)], 'device-library-dependencies')
print('Complete requested Apple-toolchain stage passed. This is not a device or game acceptance result.')
