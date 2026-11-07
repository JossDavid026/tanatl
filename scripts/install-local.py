#!/usr/bin/env python3
"""Install an already built Linux binary for the current user; no file associations changed."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil

repo=Path(__file__).resolve().parents[1]
parser=argparse.ArgumentParser()
parser.add_argument('--binary',type=Path,default=repo/'src-tauri/target/release/tanatl')
args=parser.parse_args()
if not args.binary.is_file(): raise SystemExit('Build first with npm run build')
data=Path(os.environ.get('XDG_DATA_HOME',Path.home()/'.local/share'))
app=data/'tanatl'
app.mkdir(parents=True,exist_ok=True)
binary=app/'tanatl'
temp=app/'tanatl.new'
shutil.copyfile(args.binary,temp);temp.chmod(0o755);temp.replace(binary)
shutil.copyfile(repo/'icon.svg',app/'icon.svg')
launchers=data/'applications';launchers.mkdir(parents=True,exist_ok=True)
quoted=str(binary).replace('\\','\\\\').replace('"','\\"').replace('`','\\`').replace('$','\\$').replace('%','%%')
# Some xdg-utils versions cannot resolve a quoted Exec when querying defaults.
# Plain paths need no quotes; paths with spaces or reserved characters still do.
command=quoted if re.fullmatch(r'[/\w.+:@%=-]+',quoted) else f'"{quoted}"'
(launchers/'com.dvguzman.tanatl.desktop').write_text(f'''[Desktop Entry]
Type=Application
Name=Tanatl
GenericName=Explorador de archivos
Comment=Pestañas, dos paneles, vista previa y carpetas de red
Exec={command} %U
Icon={app/'icon.svg'}
Terminal=false
Categories=System;FileTools;FileManager;
MimeType=inode/directory;
Keywords=archivos;carpetas;explorador;files;folders;
StartupNotify=true
StartupWMClass=com.dvguzman.tanatl
''')
configs=Path(os.environ.get('XDG_CONFIG_HOME',Path.home()/'.config'))
config=configs/'tanatl'
# With a Fluent Explorer folder, the app migrates it on first start; do not pre-empt it.
if not (configs/'fluent-explorer-tauri').exists():
    config.mkdir(parents=True,exist_ok=True)
    settings=config/'settings.json'
    if not settings.exists(): settings.write_text(json.dumps({'theme':'dvg'},indent=2)+'\n')
print(f'Installed: {binary}')
print(f'Launcher: {launchers/"com.dvguzman.tanatl.desktop"}')
