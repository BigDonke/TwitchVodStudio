"""Writes the license texts of every Rust crate built into the app to the given file.

Usage: python tools/licenses.py dist/THIRD-PARTY-LICENSES.txt
"""
import json
import os
import subprocess
import sys

ROOT_PACKAGE = 'twitch-vod-studio'
TARGET = 'x86_64-pc-windows-msvc'
NAMES = ('license', 'licence', 'copying', 'notice', 'copyright', 'unlicense')


def main(out_path):
    meta = json.loads(subprocess.check_output(
        ['cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', TARGET]))
    packages = {p['id']: p for p in meta['packages']}
    nodes = {n['id']: n for n in meta['resolve']['nodes']}
    root = next(p['id'] for p in meta['packages'] if p['name'] == ROOT_PACKAGE)

    # Normal dependencies only, dev and build dependencies do not end up in the exe
    seen, todo = set(), [root]
    while todo:
        pid = todo.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]['deps']:
            if any(k['kind'] is None for k in dep['dep_kinds']):
                todo.append(dep['pkg'])

    crates = sorted((packages[i] for i in seen if packages[i]['source']), key=lambda p: (p['name'], p['version']))
    parts = []
    first = {}  # license text -> crate that printed it first
    for p in crates:
        folder = os.path.dirname(p['manifest_path'])
        files = sorted(f for f in os.listdir(folder) if f.lower().startswith(NAMES) and os.path.isfile(os.path.join(folder, f)))
        if p.get('license_file') and os.path.basename(p['license_file']) not in files:
            files.append(p['license_file'])
        # egui's default fonts keep their licenses next to the font files
        fonts = os.path.join(folder, 'fonts')
        if os.path.isdir(fonts):
            files += sorted('fonts/' + f for f in os.listdir(fonts) if f.endswith('.txt'))
        head = f"{p['name']} {p['version']}\nLicense: {p['license'] or 'see below'}\n"
        if p.get('repository'):
            head += f"Source: {p['repository']}\n"
        body = []
        for f in files:
            with open(os.path.join(folder, f), encoding='utf-8', errors='replace') as fh:
                text = fh.read().strip()
            if text in first:
                body.append(f'--- {f} ---\nSame text as {f} of {first[text]} above.\n')
            else:
                first[text] = f"{p['name']} {p['version']}"
                body.append(f'--- {f} ---\n{text}\n')
        if not body:
            body.append('(The crate package has no license file, its license is the SPDX expression above.)\n')
        parts.append(head + '\n' + '\n'.join(body))

    with open(out_path, 'w', encoding='utf-8', newline='\n') as fh:
        fh.write(f'Rust crates built into TwitchVodStudio ({len(crates)})\n\n')
        fh.write(('\n' + '=' * 78 + '\n\n').join(parts))
    print(f'{len(crates)} crates written to {out_path}')


if __name__ == '__main__':
    main(sys.argv[1])
