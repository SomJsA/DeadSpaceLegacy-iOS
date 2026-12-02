"""Launch the complete HLE host in an isolated, ephemeral iOS simulator."""
import json
from pathlib import Path
import subprocess
import time
import shutil

from package_host import output_directory

IPHONE_SE3_SIMULATOR = 'com.apple.CoreSimulator.SimDeviceType.iPhone-SE-3rd-generation'


def select_simulator_device(types, device_family):
    if device_family == 'universal':
        for device in types:
            if device['identifier'] == IPHONE_SE3_SIMULATOR:
                return device
        raise RuntimeError('The installed Xcode does not list the iPhone SE (3rd generation) simulator type')

    ipads = [device for device in types if 'iPad' in device['name']]
    if not ipads:
        raise RuntimeError('The installed Xcode does not list an iPad simulator type')
    preferred = [device for device in ipads if '10th generation' in device['name']]
    return (preferred or ipads)[0]


def version_components(version):
    components = tuple(map(int, version.split('.')))
    return components + (0,) * (3 - len(components))


def select_simulator_runtime(runtimes, version=None):
    requested = version_components(version) if version is not None else None
    available = [runtime for runtime in runtimes
                 if runtime.get('isAvailable') and 'iOS' in runtime['identifier']
                 and (requested is None or version_components(runtime['version']) == requested)]
    if not available:
        kind = f'iOS {version}' if version is not None else 'iOS'
        raise RuntimeError(f'No installed {kind} simulator runtime; no paid/download fallback was started')
    return max(available, key=lambda runtime: version_components(runtime['version']))


def smoke(root, app, *, device_family='ipad', settings_ui_output=None, runtime_version=None):
    root = Path(root)
    out = settings_ui_output if settings_ui_output is not None else output_directory(root, device_family)
    def cmd(args):
        result=subprocess.run(args,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
        if result.returncode:raise RuntimeError(' '.join(args)+'\n'+result.stdout[-3000:])
        return result.stdout.strip()
    runtimes=json.loads(cmd(['xcrun','simctl','list','runtimes','-j']))['runtimes']
    runtime = select_simulator_runtime(runtimes, runtime_version)
    types=json.loads(cmd(['xcrun','simctl','list','devicetypes','-j']))['devicetypes']
    device = select_simulator_device(types, device_family)
    udid=cmd(['xcrun','simctl','create','DS-NoJIT-CI',device['identifier'],runtime['identifier']])
    result={'simulator_runtime':runtime['name'],'simulator_type':device['name'],'game_present':False,'full_game_test':False}
    started=time.time()
    try:
        cmd(['xcrun','simctl','boot',udid]);cmd(['xcrun','simctl','bootstatus',udid,'-b'])
        cmd(['codesign','--force','--sign','-','--timestamp=none',str(app)])
        cmd(['xcrun','simctl','install',udid,str(app)])
        result['launch']=cmd(['xcrun','simctl','launch',udid,'dev.somjs.deadspacelegacy.nojithost'])
        time.sleep(12)
        processes=cmd(['xcrun','simctl','spawn',udid,'launchctl','list'])
        result['process_alive']=any('dev.somjs.deadspacelegacy.nojithost' in line and line.split()[0].isdigit() for line in processes.splitlines() if line.split())
        container=Path(cmd(['xcrun','simctl','get_app_container',udid,'dev.somjs.deadspacelegacy.nojithost','data']))
        log=container/'Documents/host-log.txt'
        text=log.read_text(encoding='utf-8',errors='replace') if log.is_file() else ''
        (out/'simulator-host-log.txt').write_text(text,encoding='utf-8')
        print('=== SIMULATOR HOST LOG (bounded tail) ===',flush=True)
        print(text[-16000:],flush=True)
        print('=== END SIMULATOR HOST LOG ===',flush=True)
        cmd(['xcrun','simctl','io',udid,'screenshot',str(out/'simulator-mobile-setup.png')])
        try:
            from PIL import Image
        except ImportError:
            import sys
            target=root/'.ci-image-qa'
            cmd([sys.executable,'-m','pip','install','--quiet','--target',str(target),'Pillow==12.0.0'])
            sys.path.insert(0,str(target))
            from PIL import Image
        with Image.open(out/'simulator-mobile-setup.png') as screenshot:
            pixels=screenshot.convert('RGB');pixels.thumbnail((96,144))
            samples=list(pixels.getdata());count=len(samples)
            result['image_nonblack_fraction']=sum(max(p)>8 for p in samples)/count
            result['image_bright_fraction']=sum(max(p)>96 for p in samples)/count
            result['image_distinct_colors']=len(set(samples))
            result['image_chromatic_fraction']=sum(max(p)-min(p)>24 and max(p)>64 for p in samples)/count
            from setup_image_qa import assess
            result['image_contract']=assess(out/'simulator-mobile-setup.png')
            result['visible_ui']=result['image_contract']['accepted']
        result['mobile_setup_ready']='mobile-landing-ready; Android baseline; desktop mappings disabled' in text
        result['host_log_written']=bool(text)
        result['interpreter_selected']='CPU backend: interpreter' in text
        result['error_in_log']=any(word in text for word in ['[IOSHost] core failed:','[IOSHost] panic caught','[IOSHost] setup failed:','panicked at'])
        if not result['mobile_setup_ready'] or not result['host_log_written'] or result['error_in_log'] or not result['process_alive'] or not result['visible_ui']:
            raise RuntimeError('Simulator host reported a startup failure; see simulator-host-log.txt')
        if settings_ui_output is not None:
            from settings_ui import run_settings_ui
            result['xcode_version'] = cmd(['xcodebuild', '-version'])
            result['settings_ui'] = run_settings_ui(udid, log, out)
    finally:
        crash_dir=Path.home()/'Library/Logs/DiagnosticReports'
        for crash in crash_dir.glob('DSNoJITHost*.ips'):
            if crash.stat().st_mtime>=started-1:
                shutil.copy2(crash,out/crash.name)
        (out/'simulator-smoke.json').write_text(json.dumps(result,indent=2)+'\n',encoding='utf-8')
        subprocess.run(['xcrun','simctl','shutdown',udid],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        subprocess.run(['xcrun','simctl','delete',udid],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
