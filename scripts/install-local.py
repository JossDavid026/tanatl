#!/usr/bin/env python3
"""Install an already built Linux binary for the current user; no file associations changed."""
import argparse
import json
import os
from pathlib import Path
import shutil

repo=Path(__file__).resolve().parents[1]
parser=argparse.ArgumentParser()
parser.add_argument('--binary',type=Path,default=repo/'src-tauri/target/release/fluent-explorer-tauri')
args=parser.parse_args()
if not args.binary.is_file(): raise SystemExit('Build first with npm run build')
data=Path(os.environ.get('XDG_DATA_HOME',Path.home()/'.local/share'))
app=data/'fluent-explorer-tauri'
app.mkdir(parents=True,exist_ok=True)
binary=app/'fluent-explorer-tauri'
temp=app/'fluent-explorer-tauri.new'
shutil.copyfile(args.binary,temp);temp.chmod(0o755);temp.replace(binary)
shutil.copyfile(repo/'icon.svg',app/'icon.svg')
launchers=data/'applications';launchers.mkdir(parents=True,exist_ok=True)
quoted=str(binary).replace('\\','\\\\').replace('"','\\"').replace('`','\\`').replace('$','\\$')
(launchers/'com.dvguzman.fluent-explorer.desktop').write_text(f'''[Desktop Entry]
Type=Application
Name=Fluent Explorer Tauri
Comment=Gestor de archivos con temas Claro, Oscuro y DVG OS
Exec="{quoted}"
Icon={app/'icon.svg'}
Terminal=false
Categories=System;FileTools;FileManager;
StartupNotify=true
''')
config=Path(os.environ.get('XDG_CONFIG_HOME',Path.home()/'.config'))/'fluent-explorer-tauri'
config.mkdir(parents=True,exist_ok=True)
settings=config/'settings.json'
if not settings.exists(): settings.write_text(json.dumps({'theme':'dvg'},indent=2)+'\n')
print(f'Installed: {binary}')
print(f'Launcher: {launchers/"com.dvguzman.fluent-explorer.desktop"}')
