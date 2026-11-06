#!/usr/bin/env python3
"""Native KDE/Hyprland captures and Linux process-tree measurements; use a release --features qa build.

Only temporary sample files are browsed. Screenshots are individual, never montages.
PSS apportions shared pages; summed RSS is also reported and counts shared pages repeatedly.
100% CPU means one fully occupied logical core. No system-load substitution.
"""
import argparse
import json
import os
import re
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time
from smoke import png

REPO = Path(__file__).resolve().parents[1]

def process_sample(root_pid):
    processes = {}
    for path in Path('/proc').glob('[0-9]*/stat'):
        try:
            data = path.read_text().rsplit(')', 1)[1].split()
            processes[int(path.parent.name)] = (int(data[1]), int(data[11])+int(data[12]))
        except (OSError, ValueError, IndexError):
            pass
    family = {root_pid}
    for _ in range(20):
        grown = family | {pid for pid, (parent, _) in processes.items() if parent in family}
        if grown == family: break
        family = grown
    rss = pss = ticks = 0
    names = []
    for pid in family:
        if pid not in processes: continue
        ticks += processes[pid][1]
        try:
            for line in Path(f'/proc/{pid}/smaps_rollup').read_text().splitlines():
                if line.startswith('Rss:'): rss += int(line.split()[1])
                if line.startswith('Pss:'): pss += int(line.split()[1])
            names.append(Path(f'/proc/{pid}/comm').read_text().strip())
        except (OSError, ValueError):
            pass
    return {'timestamp':time.monotonic(), 'rssMiB':rss/1024, 'pssMiB':pss/1024, 'ticks':ticks, 'processes':names}

def fixture(root, source):
    files = root/'files'
    for name in ['Proyectos','Imágenes','Documentos','Descargas','Música','Vídeos']:
        (files/name).mkdir(parents=True,exist_ok=True)
    for name in ['DVG OS','Fluent Explorer','Diseños','Recursos','Capturas','Documentación']:
        (files/'Proyectos'/name).mkdir()
    for name in ['LEEME.md','Ideas para el explorador.txt','Paleta carmín y oro.json','Plan de migración.md']:
        (files/'Proyectos'/name).write_text('Archivo de muestra para las pruebas de Fluent Explorer.\n')
    candidates = sorted(source.glob('*.png'))[:4] if source else []
    for i in range(72):
        dest = files/'Imágenes'/f'DVG - paisaje {i+1:02}.png'
        if candidates: shutil.copyfile(candidates[i % len(candidates)],dest)
        else: dest.write_bytes(png(1600,1000))
    (root/'config').mkdir(exist_ok=True)
    return files

def scene(binary, root, artifacts, name, cfg, seconds):
    config=root/'config'
    for p in config.glob('*.json'): p.unlink()
    (config/'preview.json').write_text(json.dumps(cfg))
    (config/'settings.json').write_text(json.dumps({'theme':cfg['theme']}))
    report=root/'preview-report.json'
    report.unlink(missing_ok=True)
    env=os.environ.copy()
    env.update(FLUENT_SMOKE_ROOT=str(root),FLUENT_SMOKE_REPORT=str(report),FLUENT_PREVIEW='1',
               XDG_CONFIG_HOME=str(root/'xdg-config'),XDG_CACHE_HOME=str(root/'xdg-cache'),XDG_DATA_HOME=str(root/'xdg-data'))
    samples=[]; ticks_per_sec=os.sysconf('SC_CLK_TCK')
    screenshot=artifacts/(name+'.png')
    with (artifacts/(name+'.log')).open('w') as log:
        process=subprocess.Popen([str(binary)],env=env,stdout=log,stderr=subprocess.STDOUT)
        try:
            start=time.monotonic(); deadline=start+90
            while not report.exists() and process.poll() is None and time.monotonic()<deadline:
                time.sleep(.25)
            if not report.exists(): raise RuntimeError(f'{name}: no ready report; inspect runtime log')
            state=json.loads(report.read_text())
            if not state.get('ok'): raise RuntimeError(str(state))
            ready=time.monotonic()-start
            # Capture only our fixture window on KDE or Hyprland.
            if os.environ.get('HYPRLAND_INSTANCE_SIGNATURE') and shutil.which('grim'):
                clients=json.loads(subprocess.check_output(['hyprctl','clients','-j'],text=True,timeout=5))
                own=[c for c in clients if c.get('pid')==process.pid and c.get('mapped')]
                if not own: raise RuntimeError('Fixture window missing from Hyprland')
                wanted=next((c for c in own if cfg['scene']=='photos' and 'Photos' in c.get('title','')),own[0])
                version=subprocess.check_output(['hyprctl','version'],text=True,timeout=5)
                match=re.search(r'Hyprland 0\.(\d+)',version)
                selector='address:'+wanted['address']
                focus=['hyprctl','dispatch',f'hl.dsp.focus({{window={json.dumps(selector)}}})'] if match and int(match[1])>=55 else ['hyprctl','dispatch','focuswindow',selector]
                subprocess.run(focus,check=True,capture_output=True,timeout=5)
                time.sleep(.3)
                x,y=wanted['at'];width,height=wanted['size']
                subprocess.run(['grim','-g',f'{x},{y} {width}x{height}',str(screenshot)],check=True,timeout=20)
            else:
                subprocess.run(['spectacle','-b','-n','-a','-o',str(screenshot)],check=True,timeout=20)
            end=time.monotonic()+seconds; previous=process_sample(process.pid)
            while time.monotonic()<end and process.poll() is None:
                time.sleep(1)
                now=process_sample(process.pid)
                now['cpuPercent']=max(0,now['ticks']-previous['ticks'])/ticks_per_sec/(now['timestamp']-previous['timestamp'])*100
                try: now['phase']=json.loads(report.read_text()).get('phase','ready')
                except (OSError,json.JSONDecodeError): now['phase']='ready'
                samples.append(now);previous=now
        finally:
            process.terminate()
            try: process.wait(timeout=8)
            except subprocess.TimeoutExpired: process.kill();process.wait()
    result={'name':name,'config':cfg,'readySeconds':round(ready,2),'screenshot':str(screenshot.relative_to(REPO)),'samples':samples}
    for phase in sorted({s['phase'] for s in samples}):
        data=[s for s in samples if s['phase']==phase]
        result.setdefault('summary',{})[phase]={
            'durationSeconds':len(data),
            'pssMiBMean':round(statistics.mean(s['pssMiB'] for s in data),1),
            'pssMiBPeak':round(max(s['pssMiB'] for s in data),1),
            'rssMiBMean':round(statistics.mean(s['rssMiB'] for s in data),1),
            'cpuPercentMean':round(statistics.mean(s['cpuPercent'] for s in data),2),
            'cpuPercentPeak':round(max(s['cpuPercent'] for s in data),2),
        }
    return result

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--source',type=Path)
    parser.add_argument('--scene',choices=['all','dvg','light','images','photos'],default='all')
    args=parser.parse_args()
    artifacts=REPO/'.artifacts';artifacts.mkdir(exist_ok=True)
    # Persistent evidence contains only screenshots/metrics; fixtures are disposable.
    report={'host':os.uname().nodename,'cpu':next((l.split(':',1)[1].strip() for l in Path('/proc/cpuinfo').read_text().splitlines() if l.startswith('model name')),''),
            'logicalCpus':os.cpu_count(),'memoryMethod':'sum process-tree PSS; RSS also reported','cpuMethod':'process-tree CPU ticks / wall time; 100% = one core',
            'imageCount':72,'binary':str(args.binary),'scenes':[]}
    settings=[('dvg','01-dvg',{'theme':'dvg','scene':'projects','split':True},25),
              ('light','02-claro',{'theme':'light','scene':'projects'},8),
              ('images','03-imagenes',{'theme':'dark','scene':'images','exercise':True},48),
              ('photos','04-fotos-dvg',{'theme':'dvg','scene':'photos'},25)]
    with tempfile.TemporaryDirectory(prefix='fluent-preview-') as temp:
        root=Path(temp);fixture(root,args.source)
        for key,name,cfg,seconds in settings:
            if args.scene!='all' and args.scene!=key: continue
            result=scene(args.binary.resolve(),root,artifacts,name,cfg,seconds)
            report['scenes'].append(result)
            print(json.dumps({'name':name,'summary':result['summary']},ensure_ascii=False),flush=True)
            (artifacts/'performance.json').write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')

if __name__=='__main__': main()
