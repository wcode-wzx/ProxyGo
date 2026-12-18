"""Check release metadata and every displayed installer example (Python 3.11+)."""
import json
import re
import sys
import tomllib
from pathlib import Path


def check(root):
    def read(name):
        return (root / name).read_text(encoding='utf-8')

    package = tomllib.loads(read('Cargo.toml'))['package']
    version = package['version']
    lock = tomllib.loads(read('Cargo.lock'))['package']
    metadata = json.loads(read('tauri.conf.json'))
    readme = read('README.md')
    html = read('web/index.html')
    checks = {
        'Cargo.lock': [p['version'] for p in lock if p['name'] == package['name'] and 'source' not in p],
        'tauri.conf.json': [metadata.get('version')],
        'web/index.html · 侧栏': re.findall(r'class="version-dot"></span>\s*ProxyGo\s+([^<\s]+)', html),
        'README.md · 源码版本': re.findall(r'源码版本 v([\w.+-]+)', readme),
        'README.md · 校验示例': re.findall(r'示例使用 v([\w.+-]+)', readme),
        'README.md · 下载链接': re.findall(r'/releases/download/v([^/\s]+)/', readme),
        'README.md · macOS': re.findall(r'ProxyGo_([^_\s`]+)_universal\.dmg', readme),
        'README.md · Windows': re.findall(r'ProxyGo_([^_\s`]+)_x64-setup\.exe', readme),
    }
    errors = []
    for name, versions in checks.items():
        if not versions or any(value != version for value in versions):
            errors.append(f'{name} 期望 {version}，实际 {versions or "未找到版本号"}')
    if errors:
        raise ValueError('\n'.join(errors))
    return version


if __name__ == '__main__':
    try:
        print('ProxyGo 版本一致', check(Path(__file__).resolve().parents[1]))
    except (OSError, KeyError, ValueError) as error:
        sys.exit(str(error))
