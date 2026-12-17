"""Single-use Linux helper sent on SSH stdin. Only the entry point takes client data."""
import ast
import configparser
import fcntl
import hashlib
import json
import os
import re
import shutil
import socket
import ssl
import stat
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path


class Problem(Exception):
    pass


class TransientProbe(Problem):
    """A transport failure that may clear on a second tunnel request."""


def require(condition, message):
    if not condition:
        raise Problem(message)


def digest(data):
    return hashlib.sha256(data).hexdigest() if data is not None else "missing"


def fingerprint(value):
    return digest(json.dumps(value, sort_keys=True).encode())


def read(path, limit=1024 * 1024):
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    require(not path.is_symlink() and path.is_file() and path.stat().st_size <= limit,
            "文件不是普通文件、是符号链接或文件过大，已停止处理 " + str(path))
    return path.read_bytes()


def command(args, timeout=15, **kwargs):
    try:
        return subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, timeout=timeout, **kwargs)
    except (OSError, subprocess.TimeoutExpired):
        raise Problem("工具不可用或执行超时，请检查 " + str(args[0]))


def diagnostic(result, fallback):
    # Classify failures on the host. Never send package manager logs or credentials over IPC.
    detail = (result.stdout + result.stderr).lower()
    for needles, reason in [
        ((b'no_pubkey', b'invalid signature', b'not signed', b'bad signature', b'expkeysig'), '仓库签名无效或缺少公钥'),
        ((b'could not get lock', b'unable to lock'), '软件包管理器正被占用，请稍后再试'),
        ((b'not have a release file', b'404 not found'), '仓库缺少对应版本的索引'),
        ((b'certificate verification', b'certificate_verify_failed'), 'HTTPS 证书校验失败'),
        ((b'could not resolve', b'temporary failure resolving', b'name resolution'), 'DNS 解析失败'),
        ((b'timed out', b'timeout'), '连接超时'),
        ((b'no such option: --dry-run',), '当前 pip 不支持模拟安装，请先升级 pip'),
        ((b'no matching distribution',), '仓库没有适用于该 Python 版本的安装包'),
    ]:
        if any(key in detail for key in needles):
            return reason
    return fallback


def address(value):
    # Nothing copied to the clipboard or saved as a candidate may contain credentials.
    require(isinstance(value, str) and len(value) <= 512 and
            re.fullmatch(r'https://[A-Za-z0-9.-]+(?::[0-9]{1,5})?(?:/[A-Za-z0-9_~.+/-]*)?', value)
            and '..' not in value and not value.endswith(':'), "请输入不含凭据、查询参数的 HTTPS 镜像地址")
    parsed = urllib.parse.urlsplit(value)
    require(parsed.hostname and parsed.port != 0, "镜像主机或端口无效")
    return value.rstrip('/')


def display(url):
    if not url:
        return "未设置"
    try:
        address(re.sub('^http://', 'https://', url))
        return url
    except (ValueError, Problem):
        return "已隐藏私有或异常地址"


def platform_info():
    fields = {}
    for line in Path('/etc/os-release').read_text().splitlines():
        key, _, value = line.partition('=')
        fields[key] = value.strip('"\'')
    arch = os.uname().machine
    if shutil.which('dpkg'):
        arch = command(['dpkg', '--print-architecture']).stdout.decode().strip()
    return dict(system=fields.get('PRETTY_NAME', 'Linux'), distro=fields.get('ID', ''),
                suite=fields.get('VERSION_CODENAME', ''), arch=arch)


class SafeRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        require(newurl.startswith('https://'), '拒绝降级到不安全的 HTTP 地址')
        return super().redirect_request(req, fp, code, msg, headers, newurl)


# Match the standalone proxy check. Keep direct checks short on restricted networks.
PROXY_TIMEOUTS = (15, 20)
DIRECT_TIMEOUTS = (5, 12)
PROXY_WORKERS = 2


def curl_sample(url, proxy, index):
    connect, total = PROXY_TIMEOUTS if proxy else DIRECT_TIMEOUTS
    output = [] if index else ['-D', '-', '-o', os.devnull]
    stats = '\n%{http_code} %{time_starttransfer} %{time_total} %{http_connect} %{time_connect} %{time_appconnect}'
    args = ['curl', '-q', '-gsSL', '--proto', '=https', '--proto-redir', '=https',
            '--max-filesize', str((1 if index else 4) * 1024 * 1024),
            '--connect-timeout', str(connect), '--max-time', str(total),
            '--proxy', proxy, '--noproxy', '' if proxy else '*', *output, '-w', stats, '--', url]
    # The subprocess watchdog must not kill curl before its own timeout.
    proc = command(args, timeout=total + 3)
    data, _, metrics = proc.stdout.rpartition(b'\n')
    values = metrics.split()
    code, first, elapsed, tunnel, tcp, tls = values if len(values) == 6 else [b'0'] * 6
    if proc.returncode:
        if tunnel == b'407':
            raise Problem('代理需要认证')
        if tunnel.startswith((b'4', b'5')):
            error = TransientProbe if tunnel in (b'408', b'502', b'503', b'504') else Problem
            raise error('代理返回 HTTP ' + tunnel.decode())
        timeout = '请求超时'
        if proxy and len(values) == 6:
            timeout = ('代理连接超时' if not float(tcp) else '代理或 TLS 握手超时' if not float(tls)
                       else '等待响应超时' if not float(first) else '下载超时')
        errors = {5: '代理解析失败', 6: 'DNS 解析失败', 7: '代理端口连接失败' if proxy else '连接失败',
                  18: '响应不完整', 28: timeout, 35: 'TLS 握手失败', 52: '未收到响应',
                  55: '发送失败', 56: '连接中断', 92: 'HTTP/2 连接中断'}
        if proc.returncode in errors:
            raise TransientProbe(errors[proc.returncode])
        raise Problem({60: '证书校验失败', 63: '索引超过 1 MiB 的测试上限' if index else '响应超过测试上限',
                       97: '代理握手失败'}.get(proc.returncode, '网络请求失败'))
    require(len(values) == 6, '未收到有效测速结果')
    if code in (b'408', b'502', b'503', b'504'):
        raise TransientProbe('HTTP ' + code.decode())
    return data, int(code), float(first), float(elapsed)


def sample(url, proxy):
    limit = 1024 * 1024
    if shutil.which('curl'):
        body, status, first, total = curl_sample(url, proxy, index=True)
        require(status == 200, 'HTTP ' + str(status))
        return body, first, total
    require(not proxy, "代理测速需要远端 curl")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), SafeRedirect())
    start = time.monotonic()
    with opener.open(url, timeout=8) as response:
        first = time.monotonic() - start
        body = response.read(limit + 1)
        require(len(body) <= limit, "索引超过 1 MiB 的测试上限")
        return body, first, time.monotonic() - start


def network_error(error):
    reason = getattr(error, 'reason', error)
    if isinstance(reason, ssl.SSLError):
        return '证书校验失败'
    if isinstance(reason, socket.gaierror):
        return 'DNS 解析失败'
    if isinstance(reason, (socket.timeout, TimeoutError)):
        return '连接超时'
    if isinstance(reason, ConnectionRefusedError):
        return '连接被拒绝'
    if isinstance(reason, ConnectionResetError):
        return '连接被重置'
    return '地址无效或连接失败'


def probe(tool, url, proxy=''):
    result = dict(url=url)
    try:
        body, first, total = sample(tool.endpoint(address(url)), proxy)
        require(tool.valid(body), "内容不是预期的软件仓库索引")
        result.update(ms=round(first * 1000), kbps=round(len(body) / max(total, .001) / 1024))
    except TransientProbe as error:
        result.update(error=str(error), retryable=True)
    except Problem as error:
        result.update(error=str(error))
    except urllib.error.HTTPError as error:
        result.update(error='HTTP ' + str(error.code))
    except (OSError, ValueError) as error:
        result.update(error=network_error(error))
    return result


def catalog(repo, official):
    urls = [('官方源', official)]
    for name, host in [('清华大学', 'mirrors.tuna.tsinghua.edu.cn'),
                       ('中国科学技术大学', 'mirrors.ustc.edu.cn'), ('阿里云', 'mirrors.aliyun.com')]:
        if repo == 'pypi':
            urls.append((name, {'清华大学': 'https://mirrors.tuna.tsinghua.edu.cn/pypi/web/simple',
                                '中国科学技术大学': 'https://mirrors.ustc.edu.cn/pypi/simple',
                                '阿里云': 'https://mirrors.aliyun.com/pypi/simple'}[name]))
        else:
            urls.append((name, 'https://' + host + '/' + repo))
    return [dict(name=name, url=url) for name, url in urls]


class Apt:
    name = 'apt'

    def __init__(self, info, directory=Path('/etc/apt')):
        self.directory, self.info = directory, info
        self.available = bool(shutil.which('apt-get'))
        self.suite = info['suite']
        self.repo = info['distro']
        require(self.repo in ('ubuntu', 'debian') and re.fullmatch('[a-z0-9]+', self.suite),
                '仅支持能识别发行代号的 Debian 和 Ubuntu 系统')
        if self.repo == 'ubuntu' and info['arch'] not in ('i386', 'amd64'):
            self.repo = 'ubuntu-ports'
        official = {'debian': 'deb.debian.org/debian', 'ubuntu': 'archive.ubuntu.com/ubuntu',
                    'ubuntu-ports': 'ports.ubuntu.com/ubuntu-ports'}[self.repo]
        self.candidates = catalog(self.repo, 'https://' + official)
        self.store = Path('/var/lib/proxygo/mirrors/apt')
        self.known = {x['url'][8:] for x in self.candidates}
        self.files = {}
        parts = directory / 'sources.list.d'
        require(not parts.is_symlink(), "不支持链接到其他目录的 APT 源配置")
        for path in [directory / 'sources.list'] + sorted(parts.glob('*')):
            if re.fullmatch(r'[a-zA-Z0-9_.-]+\.(?:sources|list)', path.name):
                data = read(path)
                if data is not None:
                    self.files[path] = data

    def endpoint(self, url):
        return url + '/dists/' + self.suite + '/InRelease'

    def valid(self, data):
        return (data.startswith(b'-----BEGIN PGP SIGNED MESSAGE-----') and
                b'-----BEGIN PGP SIGNATURE-----' in data and
                ('Codename: ' + self.suite).encode() in data.splitlines() and
                self.info['arch'].encode() in next((l.split()[1:] for l in data.splitlines()
                                                    if l.startswith(b'Architectures:')), []))

    def recognized(self, url):
        endpoint = re.sub(r'^https?://', '', url).rstrip('/')
        return endpoint in self.known or (self.repo == 'ubuntu' and
                re.fullmatch(r'[a-z]{2}\.archive\.ubuntu\.com/ubuntu', endpoint))

    def inspect(self, mode='', destination=''):
        self.layers, self.issues, self.changes, self.seen = [], [], [], set()
        self.duplicates = 0
        self.sources = []
        proposed = {}
        for path, raw in self.files.items():
            source = raw.decode()
            if path.suffix == '.list':
                def rewrite(line):
                    match = re.match(r'^[ \t]*(deb(?:-src)?)\s+(?:\[[^\]\n]*\]\s+)?(\S+)\s+(\S+)', line)
                    if not match:
                        return line
                    return self.entry(path, line, match.span(2), [match[3]], mode, destination)
                updated = ''.join(rewrite(line) for line in source.splitlines(True))
            else:
                def stanza(match):
                    block = match[0]
                    fields = {}
                    for field in re.finditer(r'(?im)^([a-z-]+):[ \t]*([^\r\n]*)', block):
                        key = field[1].lower()
                        if key in fields:
                            self.issues.append('重复字段已跳过 ' + path.name)
                            return block
                        fields[key] = field
                    if ('uris' not in fields or 'suites' not in fields or 'types' not in fields or
                            ('enabled' in fields and fields['enabled'][2].strip().lower() == 'no')):
                        return block
                    uri = fields['uris']
                    if len(uri[2].split()) != 1 or re.search(r'(?im)^(?:uris|suites):.*\n[ \t]+\S', block):
                        self.issues.append('多地址或折行的仓库已保留 ' + path.name)
                        return block
                    start = uri.start(2)
                    return self.entry(path, block, (start, start+len(uri[2].rstrip())),
                                      fields['suites'][2].split(), mode, destination)
                updated = re.sub(r'(?m)^(?:[^\r\n]+(?:\r?\n|$))+', stanza, source)
            if updated != source:
                proposed[path] = updated.encode()
        self.current = '、'.join(dict.fromkeys(self.sources)) or '未发现可管理的系统源'
        if self.duplicates:
            self.issues.append('发现 %d 条完全重复的系统源，可清理' % self.duplicates)
        if not self.sources:
            self.issues.append('仅识别匹配当前发行版的官方源、内置镜像和本设备托管的地址')
        return proposed

    def entry(self, path, block, span, suites, mode, destination):
        start, end = span
        url = block[start:end]
        if not self.recognized(url):
            self.layers.append([str(path), display(url) + ' · ' + ' '.join(suites) + ' · 保留'])
            return block
        if not suites or any(s not in (self.suite, self.suite+'-updates', self.suite+'-backports')
                              for s in suites):
            self.issues.append('保留安全更新、混合或其他发行版条目 ' + path.name)
            return block
        self.layers.append([str(path), display(url) + ' · ' + ' '.join(suites)])
        self.sources.append(display(url))
        key = block.strip()
        duplicate = key in self.seen
        self.seen.add(key)
        if duplicate:
            self.duplicates += 1
            if mode == 'clean':
                self.changes.append(str(path) + ' · 注释重复项 ' + display(url) + ' ' + ' '.join(suites))
                return ''.join('# ' + line for line in block.splitlines(True))
        if mode == 'set' and url.rstrip('/') != destination:
            self.changes.append(str(path) + ' · ' + ' '.join(suites) + ' · ' + display(url) + ' → ' + destination)
            return block[:start] + destination + '/' + block[end:]
        return block

    def verify(self, mode, url):
        # APT checks signatures and rejects stale/failed downloads. Do not upgrade packages.
        result = command(['apt-get', '-o', 'APT::Update::Error-Mode=any', '-o', 'Acquire::Retries=0',
                          '-o', 'Acquire::http::Timeout=12', '-o', 'Acquire::https::Timeout=12',
                          'update'], timeout=120, env=dict(os.environ, LC_ALL='C'))
        if result.returncode or b'Failed to fetch' in result.stdout + result.stderr:
            raise Problem(diagnostic(result, 'APT 更新索引失败，请检查仓库和签名设置'))
        if mode == 'set':
            targets = command(['apt-get', 'indextargets', '--format', '$(URI)'])
            require(targets.returncode == 0 and any(line.startswith(url + '/')
                    for line in targets.stdout.decode().splitlines()), 'APT 未使用目标源，请检查 APT 配置目录和架构')


class Pip:
    name = 'pip'
    candidates = catalog('pypi', 'https://pypi.org/simple')

    def __init__(self, venv=''):
        home = Path.home()
        self.venv = venv
        self.python = 'python3'
        config = Path(os.environ.get('XDG_CONFIG_HOME') or home / '.config')
        require(config.is_absolute(), 'XDG_CONFIG_HOME 必须是绝对路径')
        self.target = config / 'pip/pip.conf'
        legacy = home / '.pip/pip.conf'
        if legacy.exists() and not self.target.exists():
            self.target = legacy
        if venv:
            root = Path(venv)
            require(root.is_absolute() and str(root.resolve()) == venv and
                    (root / 'pyvenv.cfg').is_file() and (root / 'bin/python').is_file(),
                    '请填写远程虚拟环境的真实绝对目录，需包含 pyvenv.cfg 和 bin/python')
            self.python = str(root / 'bin/python')
            self.target = root / 'pip.conf'
        self.store = (Path(venv) if venv else home) / '.proxygo/mirrors/pip'
        self.paths = [Path(p) / 'pip/pip.conf' for p in os.environ.get('XDG_CONFIG_DIRS', '/etc/xdg').split(':') if p]
        self.paths += [Path('/etc/pip.conf'), legacy, config / 'pip/pip.conf']
        if venv:
            self.paths.append(self.target)
        other = os.environ.get('PIP_CONFIG_FILE')
        if other and other != os.devnull:
            self.paths.append(Path(other))
        self.files = {self.target: read(self.target)}

    def endpoint(self, url):
        return url + '/pip/'

    def valid(self, data):
        return bool(re.search(br'(?i)<a\s[^>]*href=["\x27][^"\x27]*pip-[0-9][^"\x27]+(?:\.whl|\.tar\.gz)', data))

    def effective(self):
        result = command([self.python, '-m', 'pip', 'config', 'list'])
        require(result.returncode == 0, '无法读取 pip 配置，请确认已安装 pip 且配置文件格式正确')
        values = {}
        for line in result.stdout.decode().splitlines():
            key, _, raw = line.partition('=')
            if key.startswith(('global.', 'install.', ':env:.')):
                values[key] = ast.literal_eval(raw)
        def option(name, fallback=''):
            for prefix in (':env:.', 'install.', 'global.'):
                if values.get(prefix + name):
                    return values[prefix + name]
            return fallback
        self.no_index = option('no-index').lower() not in ('', '0', 'false', 'no', 'off')
        self.extra = option('extra-index-url')
        return option('index-url', self.candidates[0]['url']).rstrip('/')

    def inspect(self, mode='', destination=''):
        self.layers, self.issues, self.changes = [], [], []
        self.duplicates = 0
        for path in dict.fromkeys(self.paths):
            data = read(path)
            if data is None:
                continue
            parser = configparser.RawConfigParser()
            try:
                parser.read_string(data.decode())
            except configparser.Error:
                self.issues.append('格式错误或键重复，请检查 ' + str(path))
                continue
            for section in ('global', 'install'):
                for key in ('index-url', 'extra-index-url', 'no-index'):
                    val = parser.get(section, key, fallback='')
                    if val:
                        self.layers.append([str(path) + ' · ' + section + '.' + key, display(val)])
        for key in ('PIP_INDEX_URL', 'PIP_EXTRA_INDEX_URL', 'PIP_NO_INDEX', 'PIP_CONFIG_FILE'):
            if os.environ.get(key):
                self.layers.append([key, display(os.environ[key]) if key.endswith('URL') else '已设置'])
                self.issues.append(key + ' 可能覆盖文件设置，请检查远程环境变量')
        self.available = False
        self.current = '无法确定'
        try:
            effective = self.effective()
            self.available = True
            self.current = '已禁用索引' if self.no_index else display(effective)
            if self.extra:
                self.issues.append('检测到额外索引，pip 会同时搜索多个仓库')
            if self.no_index:
                self.issues.append('no-index 已禁用软件索引')
            if len({v.rstrip('/') for k, v in self.layers if k.endswith('.index-url') or k == 'PIP_INDEX_URL'}) > 1:
                self.issues.append('存在不同来源，已按 pip install 优先级显示')
        except Problem as e:
            self.issues.append(str(e))
            if mode == 'set':
                raise
        if mode not in ('set', 'clean'):
            return {}
        if mode == 'set':
            require(not self.no_index and not self.extra, '请先处理 no-index 或 extra-index-url，避免多源混用')
            require(not os.environ.get('PIP_INDEX_URL') and not os.environ.get('PIP_CONFIG_FILE'),
                    'PIP_INDEX_URL 或 PIP_CONFIG_FILE 覆盖了文件配置，请先处理环境变量')
        data = self.files[self.target] or b''
        updated = self.edit(data.decode(), mode, destination)
        return {self.target: updated.encode()} if updated != data.decode() else {}

    def edit(self, text, mode, url):
        # Edit only unambiguous single-line options. Preserve unrelated bytes and comments.
        parser = configparser.RawConfigParser()
        try:
            parser.read_string(text)
        except configparser.DuplicateOptionError as error:
            require(mode == 'clean' and error.section in ('global', 'install') and
                    error.option.replace('_', '-') in ('index-url', 'extra-index-url'),
                    '发现重复配置，请检查 ' + str(self.target))
            # Each candidate must be a complete, single-line value. Parse the cleaned
            # result strictly below to reject unresolved conflicts in unrelated keys.
            parser = configparser.RawConfigParser(strict=False)
            parser.read_string(text)
        except configparser.Error:
            raise Problem('pip 配置格式错误或键重复，请先手动检查 ' + str(self.target))
        lines = text.splitlines(True)
        section, global_at, found = '', None, False
        nl = '\r\n' if '\r\n' in text else '\n'
        for i, line in enumerate(lines):
            header = re.match(r'^\s*\[([^\]]+)\]', line)
            if header:
                section = header[1]
                if section == 'global':
                    global_at = i
                continue
            match = re.match(r'(?i)^([ \t]*)(index[-_]url|extra[-_]index[-_]url)\s*[:=]', line)
            if not match or section not in ('global', 'install'):
                continue
            key = match[2].lower()
            value = parser.get(section, key, fallback=None)
            require(value is not None and '\n' not in value and not match[1],
                    '已跳过缩进或折行的 pip 设置，请先手动检查')
            if mode == 'clean':
                require(i+1 == len(lines) or not re.match(r'^[ \t]+[^#;\s]', lines[i+1]),
                        '索引值可能是多行配置，请先手动检查')
                lines[i] = ''
                summary = '移除 ' + display(line[match.end():].strip())
            else:
                if key.replace('_', '-') != 'index-url':
                    continue
                found |= section == 'global'
                if value.rstrip('/') == url:
                    continue
                lines[i] = 'index-url = ' + url + nl
                summary = display(value) + ' → ' + url
            self.changes.append(str(self.target) + ' · ' + section + '.' + key + ' · ' + summary)
        if mode == 'set' and not found:
            new = 'index-url = ' + url + nl
            if global_at is None:
                lines.append((nl if text and not text.endswith('\n') else '') + '[global]' + nl + new)
            else:
                if not lines[global_at].endswith('\n'):
                    lines[global_at] += nl
                lines.insert(global_at + 1, new)
            self.changes.append(str(self.target) + ' · 新增 global.index-url → ' + url)
        edited = ''.join(lines)
        try:
            configparser.RawConfigParser().read_string(edited)
        except configparser.Error:
            raise Problem('仍有其他格式冲突，已停止清理')
        return edited

    def verify(self, mode, url):
        effective = self.effective()
        if mode == 'set':
            require(effective == url and not self.no_index and not self.extra, 'pip 实际索引被其他设置覆盖')
            result = command([self.python, '-m', 'pip', '--disable-pip-version-check', '--no-input',
                              '--no-cache-dir', 'install', '--dry-run', '--ignore-installed', '--no-deps',
                              '--only-binary=:all:', '--retries', '0', '--timeout', '12', 'pip'], timeout=40)
            if result.returncode:
                raise Problem(diagnostic(result, 'pip 模拟安装失败，请检查网络、证书及 pip 的 --dry-run 支持'))


def atomic(path, data, default_mode=0o600):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(path.parent.resolve() == path.parent and not path.is_symlink(), "不允许通过符号链接写入配置")
    if data is None:
        if path.exists():
            path.unlink()
        return
    old = path.stat() if path.exists() else None
    if old:
        require(stat.S_ISREG(old.st_mode) and old.st_nlink == 1, "无法安全替换特殊文件或硬链接")
    fd, tmp = tempfile.mkstemp(prefix='.proxygo-', dir=str(path.parent))
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(data)
            if old:
                os.fchown(fd, old.st_uid, old.st_gid)
            os.fchmod(fd, stat.S_IMODE(old.st_mode) if old else default_mode)
            stream.flush()
            os.fsync(fd)
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def replace_checked(path, expected, data):
    require(digest(read(path)) == expected, "文件已被外部修改，保留现场 " + str(path))
    atomic(path, data)


class Transaction:
    """The journal is readable for APT previews. Backup contents are always private."""
    def __init__(self, tool, owner):
        self.tool, self.owner = tool, owner
        self.directory = tool.store
        self.index = self.directory / 'state.json'
        self.state = json.loads(read(self.index) or b'{}')
        self.active = self.state.get('active', {})
        self.history = self.state.get('history', [])
        self.hashes = {str(k): digest(v) for k, v in tool.files.items()}
        self.block = ''
        if self.active:
            if self.active['owner'] != owner:
                self.block = '配置归属冲突，其他设备或主机条目已管理该配置，请在原设备恢复'
            for path, record in self.active['files'].items():
                if self.hashes.get(path) not in (record['after'], record.get('pending', record['after'])):
                    self.block = '托管文件被外部修改或删除，已停止覆盖，请先核对 ' + path
            if tool.name == 'apt':
                tool.known.update(self.active.get('urls', []))

    def scan(self):
        self.tool.inspect()
        overrides = [key for key, _ in self.tool.layers if key.startswith('PIP_')]
        return dict(overrides=overrides, origins=pip_origins(getattr(self.tool, 'venv', ''), overrides),
                    available=getattr(self.tool, 'available', True), current=self.tool.current, issues=list(dict.fromkeys(self.tool.issues))[:12],
                    layers=self.tool.layers[:40], candidates=self.tool.candidates,
                    managed=bool(self.active and self.active['owner'] == self.owner),
                    pending=bool(self.active.get('pending')), blocked=self.block, history=self.history,
                    duplicates=self.tool.duplicates, scope=str(getattr(self.tool, 'target', '/etc/apt')),
                    repo=getattr(self.tool, 'repo', 'pypi'))

    def plan(self, mode, url, allow_unchanged=False):
        require(not self.block, self.block)
        require(mode in ('restore', 'clean', 'set'), '不支持的操作')
        require(mode == 'restore' or not self.active.get('pending'), '上次操作中断，请先恢复原配置')
        if mode == 'restore':
            require(self.active, "没有可以恢复的备份")
            changes = [path + (' · 移除新建的文件' if rec['before'] == 'missing' else ' · 恢复首次备份')
                       for path, rec in self.active['files'].items()]
            self.proposed = {}
        else:
            if mode == 'set':
                url = address(url)
            self.proposed = self.tool.inspect(mode, url)
            if allow_unchanged and not self.proposed:
                return None
            require(self.proposed, '当前配置无需更改，或没有可安全处理的条目')
            changes = self.tool.changes
        require(len(changes) <= 80, '变更过多，请先手动核对配置')
        context = [self.owner, self.state, self.hashes, mode, url, changes, getattr(self.tool, 'info', {})]
        return dict(changes=changes, token=fingerprint(context))

    def save(self, active, event=''):
        history = self.history
        if event:
            history = ([dict(time=int(time.time()), event=event)] + history)[:15]
        value = json.dumps(dict(active=active, history=history), sort_keys=True).encode()
        atomic(self.index, value, 0o644 if self.tool.name == 'apt' else 0o600)

    def backup(self, data):
        key = digest(data)
        if data is not None:
            dest = self.directory / key
            if not dest.exists():
                atomic(dest, data)
            require(digest(read(dest)) == key, '备份校验失败')
        return key

    def original(self, key):
        if key == 'missing':
            return None
        require(re.fullmatch('[0-9a-f]{64}', key), '备份记录无效')
        data = read(self.directory / key)
        require(digest(data) == key, '原文件备份丢失或校验失败，未修改配置')
        return data

    def commit(self, mode, url, token):
        require(self.plan(mode, url)['token'] == token, '配置或操作已变化，请重新预览')
        if mode == 'set':
            url = address(url)
            test = probe(self.tool, url)
            require('error' not in test, '目标源直连预检未通过，未写入配置。' + test.get('error', ''))
        if mode == 'restore':
            self.proposed = {Path(k): self.original(v['before']) for k, v in self.active['files'].items()}
        pending = json.loads(json.dumps(self.active)) or dict(owner=self.owner, files={}, urls=[])
        pending['pending'] = True
        if self.tool.name == 'apt' and mode == 'set' and url[8:] not in pending['urls']:
            pending['urls'].append(url[8:])
        for path, data in self.proposed.items():
            old = self.tool.files[path]
            key = self.backup(old)
            rec = pending['files'].setdefault(str(path), dict(before=key))
            rec.update(after=key, pending=digest(data))
        self.save(pending)
        written = []
        try:
            for path, data in self.proposed.items():
                replace_checked(path, self.hashes[str(path)], data)
                written.append(path)
            if mode != 'restore':
                self.tool.verify(mode, url)
            for path in self.proposed:
                require(digest(read(path)) == digest(self.proposed[path]), '验证时文件已变化')
            completed = json.loads(json.dumps(pending))
            completed.pop('pending')
            for rec in completed['files'].values():
                rec['after'] = rec.pop('pending', rec['after'])
            event = {'set': '应用并验证 ' + url, 'clean': '清理源配置', 'restore': '恢复原配置'}[mode]
            self.save({} if mode == 'restore' else completed, event)
        except Exception as error:
            try:
                for path in reversed(written):
                    replace_checked(path, digest(self.proposed[path]), self.tool.files[path])
                self.save(self.active, '操作失败，已回滚')
            except Exception:
                raise Problem('回滚未完成，已保留备份与待确认记录，请重新扫描并核对文件')
            reason = str(error) if isinstance(error, Problem) else '写入或验证失败，请检查权限'
            raise Problem(reason + '。已回滚本次文件修改')
        return dict(managed=mode != 'restore', message=event)


def apply(tool, owner, request):
    store = tool.store
    require(store.resolve() == store, '备份目录不可使用符号链接')
    store.mkdir(parents=True, exist_ok=True, mode=0o755 if tool.name == 'apt' else 0o700)
    require(store.stat().st_uid == os.geteuid() and not store.stat().st_mode & 0o022,
            '备份目录的所有者或权限异常')
    fd = os.open(str(store), os.O_RDONLY | os.O_DIRECTORY)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Problem('其他设备正在处理镜像源，请稍后重试')
        return Transaction(tool, owner).commit(request['mode'], request['url'], request['token'])
    finally:
        os.close(fd)


# Both diagnostics and template preparation are read-only. Only a later, individually
# fingerprinted apply request may enter the privileged APT path.
PROVIDERS = ('official', 'tuna', 'ustc', 'aliyun')
DOCKER = 'https://registry-1.docker.io/v2/'


def web_probe(url, proxy):
    """Check the endpoint without sending cookies, registry credentials or package data."""
    try:
        address(url)
        if shutil.which('curl'):
            headers, status, first, _ = curl_sample(url, proxy, index=False)
            ms = round(first * 1000)
        else:
            require(not proxy, '代理测速需要远端 curl')
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), SafeRedirect())
            start = time.monotonic()
            try:
                with opener.open(url, timeout=8) as response:
                    status, headers = response.status, bytes(response.headers)
            except urllib.error.HTTPError as error:
                status, headers = error.code, bytes(error.headers)
                error.close()
            ms = round((time.monotonic() - start) * 1000)
        # An unauthenticated Docker registry normally responds with a Bearer challenge.
        if url == DOCKER and status == 401 and re.search(br'(?im)^www-authenticate:\s*bearer\s', headers):
            return dict(ms=ms, note='已到达注册表，拉取镜像需认证')
        require(200 <= status < 300, 'HTTP %s' % status)
        return dict(ms=ms)
    except TransientProbe as error:
        return dict(error=str(error), retryable=True)
    except Problem as error:
        return dict(error=str(error))
    except (ValueError, OSError) as error:
        return dict(error=network_error(error))


def fastest(rows):
    return min((r for r in rows if 'ms' in r and not r.get('error')),
               key=lambda r: (r['ms'], -r.get('kbps', 0)), default=None)


def check_network(tools, proxy, targets, focus=''):
    sites = [('GitHub', 'https://github.com/'), ('Docker Hub', DOCKER),
             ('Hugging Face', 'https://huggingface.co/')]
    for target in targets:
        url = target['url']
        if not any(u.rstrip('/') == url.rstrip('/') for _, u in sites):
            sites.append((target['name'], url))
    rows = []
    # Separate queues keep blocked direct routes from starving the tunnel. Give every
    # site a first attempt before retrying transient failures on the same proxy.
    with ThreadPoolExecutor(max_workers=6) as direct, ThreadPoolExecutor(max_workers=PROXY_WORKERS) as tunnel:
        pending = {}
        # Leave room for a final curl, configuration checks and SSH within the 180s watchdog.
        deadline = time.monotonic() + 110

        def through_proxy(fn, args):
            if time.monotonic() >= deadline:
                return None
            return fn(*args, proxy)

        def submit(key, title, fn, *args, **fields):
            row = dict(key=key, name=title, direct=direct.submit(fn, *args, ''), proxy=None, **fields)
            rows.append(row)
            if proxy:
                pending[tunnel.submit(through_proxy, fn, args)] = (row, fn, args)

        for name, tool in tools.items():
            if not focus or focus == name:
                submit(name, 'APT' if name == 'apt' else 'PyPI', probe, tool, tool.candidates[0]['url'],
                       tool=name, mirrors=[(c['name'], direct.submit(probe, tool, c['url']))
                                           for c in tool.candidates[1:]])
        for title, url in sites:
            # A retest can only select a built-in or saved target, never supply a new URL.
            key = fingerprint(['site', url])
            if not focus or focus == key:
                submit(key, title, web_probe, url, mirrors=[])
        require(not focus or len(rows) == 1, '测试目标已变化，请重新体检')
        retries = []
        for future in as_completed(pending):
            row, fn, args = pending[future]
            row['proxy'] = result = future.result() or dict(error='本轮未测完，请复测', skipped=True)
            if result.get('retryable') and time.monotonic() < deadline:
                retries.append((row, tunnel.submit(through_proxy, fn, args)))
        for row, future in retries:
            result = future.result()
            if result is not None:
                row['proxy'] = dict(result, firstError=row['proxy']['error'])
        for row in rows:
            row['direct'] = row['direct'].result()
            row['mirrors'] = [dict(f.result(), name=name) for name, f in row['mirrors']]
            row['best'] = fastest(row['mirrors'])
            options = [(key, row[key]) for key in ('direct', 'best', 'proxy') if row[key]]
            winner = fastest([result for _, result in options])
            row['choice'] = next((key for key, result in options if result is winner), None)
    return dict(rows=rows, tunnel=bool(proxy), proxy=proxy)


def prepare_tool(tool, owner, policy):
    tx = Transaction(tool, owner)
    report = tx.scan()
    require(not tx.block, tx.block)
    require(not report['pending'], '上次写入待恢复，请先核对配置')
    require(getattr(tool, 'available', True), '未找到可用的包管理器或配置异常')
    kind = policy['provider']
    if kind == 'auto':
        candidates = tool.candidates
    elif kind == 'custom':
        require(policy['repo'] == report['repo'], '自定义源与本机仓库类型不匹配')
        candidates = [dict(name='自定义源', url=address(policy['url']))]
    else:
        require(kind in PROVIDERS, '无法识别的镜像供应商')
        candidates = [tool.candidates[PROVIDERS.index(kind)]]
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(lambda c: probe(tool, c['url']), candidates))
    best = fastest(results)
    require(best, (results[0].get('error') if len(results) == 1 else '没有通过直连验证的可用源') or '预检失败')
    url = best['url']
    source = next(c['name'] for c in candidates if c['url'] == url)
    row = dict(source=source, url=url, ms=best['ms'], scope=report['scope'], current=report['current'])
    if tool.name == 'apt':
        require(tool.sources, '未发现可以安全管理的系统源')
    plan = tx.plan('set', url, allow_unchanged=True)
    if not plan:
        return dict(row, status='unchanged', message='已使用该地址')
    return dict(row, status='ready', **plan)


def preflight(make, owner, policies):
    plans = []
    for name in ('apt', 'pip'):
        policy = policies.get(name, {})
        if policy.get('provider', 'skip') == 'skip':
            continue
        try:
            row = prepare_tool(make(name), owner, policy)
        except Problem as error:
            row = dict(status='blocked', message=str(error))
        except (OSError, ValueError, KeyError, TypeError):
            row = dict(status='blocked', message='无法预览，请检查工具、文件权限和配置格式')
        plans.append(dict(row, tool=name))
    require(plans, '请至少选择一个工具')
    return plans


def pip_origins(venv, keys):
    """Report file names and line numbers only. Never execute or echo shell text."""
    if not keys:
        return []
    home = Path.home()
    paths = [home / name for name in ('.bashrc', '.bash_profile', '.profile', '.zshrc', '.zprofile')]
    paths.extend([Path('/etc/environment'), Path('/etc/profile')])
    if venv:
        paths.append(Path(venv) / 'bin/activate')
    matches = []
    for path in paths:
        try:
            raw = read(path, 256 * 1024)
        except (Problem, OSError):
            continue
        for number, line in enumerate((raw or b'').decode(errors='ignore').splitlines(), 1):
            m = re.match(r'^\s*(?:export\s+)?(PIP_[A-Z_]+)\s*=', line)
            if m and m[1] in keys:
                matches.append(dict(key=m[1], file=str(path), line=number))
    return matches[:12]


def execute(request):
    action = request['action']
    info = platform_info()
    owner = fingerprint([request['device'], request['host']])
    def make(name):
        if name == 'apt':
            return Apt(info)
        require(name == 'pip', '不支持的工具')
        return Pip(request['venv'])
    if action == 'preflight':
        return dict(info=info, plans=preflight(make, owner, request['policies']))
    if action == 'health' and request.get('focus'):
        focus = request['focus']
        tools = {focus: make(focus)} if focus in ('apt', 'pip') else {}
        return dict(health=check_network(tools, request['proxy'], request['targets'], focus))
    if action in ('scan', 'health'):
        result = dict(info=info)
        tools = {}
        for name in ('apt', 'pip'):
            try:
                tool = make(name)
                result[name] = Transaction(tool, owner).scan()
                tools[name] = tool
            except Problem as error:
                result[name] = dict(error=str(error))
            except (OSError, ValueError, KeyError, TypeError):
                result[name] = dict(error='读取配置或恢复记录失败，请检查文件格式和权限')
        if action == 'health':
            result['health'] = check_network(tools, request['proxy'], request.get('targets', []))
        return result
    tool = make(request['tool'])
    if action == 'test':
        urls = request['urls']
        require(1 <= len(urls) <= 12, "每次可测试 1 至 12 个源")
        with ThreadPoolExecutor(max_workers=4) as pool:
            return dict(results=list(pool.map(lambda u: probe(tool, u, request['proxy']), urls)))
    if action == 'preview':
        return Transaction(tool, owner).plan(request['mode'], request['url'])
    require(action == 'apply', '未知操作')
    return apply(tool, owner, request)


def main(request):
    try:
        reply = execute(request)
    except Problem as error:
        reply = dict(error=str(error))
    except Exception:
        reply = dict(error='操作未完成，请重新扫描并检查远端文件、权限及 Python 环境')
    print(json.dumps(reply, ensure_ascii=False))
