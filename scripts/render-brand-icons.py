#!/usr/bin/env python3
"""Regenerate Tauri and launcher icons from the editable DVG SVG source."""
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / 'frontend/assets/brand/app-icon.svg'
SIZES = {'icon.png': 512, '128x128@2x.png': 256, '128x128.png': 128, '32x32.png': 32}


def main():
    renderer = shutil.which('magick')
    if not renderer:
        raise SystemExit('Install ImageMagick (magick) to regenerate the PNG icons.')
    for filename, size in SIZES.items():
        target = ROOT / 'src-tauri/icons' / filename
        subprocess.run([renderer, '-background', 'none', str(SOURCE), '-resize', f'{size}x{size}',
                        '-depth', '8', f'PNG32:{target}'], check=True)
    shutil.copyfile(SOURCE, ROOT / 'icon.svg')
    print('Regenerated launcher SVG and four Tauri RGBA icons.')


if __name__ == '__main__':
    main()
