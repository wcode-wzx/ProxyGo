"""Offline mirror-agent tests. All file mutations use temp directories."""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
import mirror_agent as m

INFO = dict(distro='debian', suite='bookworm', arch='amd64')
URL = 'https://example.org/debian'
PYPI = 'https://pypi.org/simple'
LINE = b'deb [signed-by=/usr/share/keyrings/key.gpg] http://deb.debian.org/debian bookworm main\n'


class MirrorTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.sources = self.root / 'sources.list'
        self.parts = self.root / 'sources.list.d'
        self.parts.mkdir()
        self.sources.write_bytes(LINE)
        env = patch.dict(os.environ, {'HOME': str(self.root), 'PATH': os.environ['PATH']}, clear=True)
        env.start()
        self.addCleanup(env.stop)
        for mock in [patch.object(m, 'probe', return_value={'ms': 1}),
                     patch.object(m.Apt, 'verify'), patch.object(m.Pip, 'verify')]:
            mock.start()
            self.addCleanup(mock.stop)

    def apt(self):
        tool = m.Apt(INFO, self.root)
        tool.available = True
        tool.store = self.root / 'apt-backups'
        return tool

    def plan(self, tool, mode='set', url=URL, owner='device'):
        plan = m.Transaction(tool, owner).plan(mode, url)
        return dict(mode=mode, url=url, token=plan['token'])

    def perform(self, tool, mode='set', url=URL):
        return m.apply(tool, 'device', self.plan(tool, mode, url))

    def test_apt_deb822_security_third_party_and_byte_restore(self):
        path = self.parts / 'debian.sources'
        original = (b'Types: deb\nURIs: http://deb.debian.org/debian\nSuites: bookworm bookworm-updates\n'
                    b'Components: main\nSigned-By: /key.pgp\n\n'
                    b'Types: deb\nURIs: https://security.debian.org/debian-security\nSuites: bookworm-security\n\n'
                    b'Types: deb\nURIs: https://repo.example.org/debian\nSuites: bookworm\n')
        path.write_bytes(original)
        path.chmod(0o640)
        self.perform(self.apt())
        self.assertEqual(path.read_bytes(), original.replace(b'http://deb.debian.org/debian', URL.encode()+b'/'))
        self.assertEqual(path.stat().st_mode & 0o777, 0o640)
        self.assertEqual(self.sources.read_bytes(), LINE.replace(b'http://deb.debian.org/debian', URL.encode()+b'/'))
        self.perform(self.apt(), 'set', 'https://mirror.example.com/debian')
        self.perform(self.apt(), 'restore', '')
        self.assertEqual(self.sources.read_bytes(), LINE)
        self.assertEqual(path.read_bytes(), original)
        self.assertEqual(len(m.Transaction(self.apt(), 'device').history), 3)

    def test_architecture_disabled_mixed_and_duplicate(self):
        ports = m.Apt(dict(distro='ubuntu', suite='noble', arch='arm64'), self.root)
        self.assertTrue(all(c['url'].endswith('/ubuntu-ports') for c in ports.candidates))
        path = self.parts / 'keep.sources'
        block = b'Types: deb\nURIs: https://deb.debian.org/debian\nSuites: bookworm bookworm-security\n'
        path.write_bytes(block + b'\n' + block.replace(b' bookworm-security', b'') + b'Enabled: no\n')
        self.sources.write_bytes(LINE * 2)
        self.perform(self.apt(), 'clean', '')
        self.assertEqual(self.sources.read_bytes(), LINE + b'# ' + LINE)
        self.perform(self.apt())
        self.assertEqual(path.read_bytes(), block + b'\n' + block.replace(b' bookworm-security', b'') + b'Enabled: no\n')

    def test_reset_returns_apt_to_official_and_keeps_third_party(self):
        mirror = b'deb https://mirrors.tuna.tsinghua.edu.cn/debian bookworm main\n'
        third_party = b'deb https://repo.example.org/debian bookworm main\n'
        self.sources.write_bytes(mirror + third_party)
        self.perform(self.apt(), 'reset', '')
        self.assertEqual(self.sources.read_bytes(),
                         b'deb https://deb.debian.org/debian/ bookworm main\n' + third_party)

    def test_reset_removes_pip_indexes_but_preserves_unrelated_options(self):
        target = m.Pip().target
        target.parent.mkdir(parents=True)
        target.write_bytes(b'[global]\nindex-url=https://mirrors.tuna.example/simple\n'
                           b'extra-index-url=https://extra.example/simple\nno-index=true\ntimeout=8\n')
        self.perform(m.Pip(), 'reset', '')
        self.assertEqual(target.read_bytes(), b'[global]\ntimeout=8\n')

    def test_reset_apt_deb822_normalized_duplicates_and_manual_items(self):
        path = self.parts / 'sources.sources'
        mirror = b'Types: deb\nURIs: https://mirrors.ustc.edu.cn/debian\nSuites: bookworm\nComponents: main\nSigned-By: /key.gpg\n'
        other = mirror.replace(b'mirrors.ustc.edu.cn', b'mirrors.aliyun.com')
        disabled = mirror + b'Enabled: no\n'
        third = mirror.replace(b'mirrors.ustc.edu.cn', b'unknown.example')
        original = b'\n'.join([mirror, other, disabled, third])
        path.write_bytes(original)
        preview = m.Transaction(self.apt(), 'device').reset_preview()
        self.assertIn('unknown.example', str(preview['warnings']))
        self.assertIn('注释重复项', str(preview['changes']))
        self.assertFalse(self.apt().store.exists())
        self.assertEqual(path.read_bytes(), original)
        self.perform(self.apt(), 'reset', '')
        self.assertTrue(path.read_bytes().startswith(mirror.replace(b'mirrors.ustc.edu.cn/debian', b'deb.debian.org/debian/')))
        self.assertIn(b'# URIs: https://mirrors.aliyun.com/debian', path.read_bytes())
        self.assertTrue(path.read_bytes().endswith(disabled + b'\n' + third))
        self.assertNotIn('token', m.Transaction(self.apt(), 'device').reset_preview())
        self.perform(self.apt(), 'restore', '')
        self.assertEqual(path.read_bytes(), original)

    def test_reset_checks_owner_stale_preview_and_preserves_first_backup(self):
        self.perform(self.apt())
        with self.assertRaisesRegex(m.Problem, '归属冲突'):
            self.plan(self.apt(), 'reset', '', owner='other')
        with self.assertRaisesRegex(m.Problem, '不接受'):
            self.plan(self.apt(), 'reset', 'https://other.example')
        args = self.plan(self.apt(), 'reset', '')
        changed = self.sources.read_bytes()
        self.sources.write_bytes(changed + b'# external\n')
        with self.assertRaisesRegex(m.Problem, '外部修改'):
            m.apply(self.apt(), 'device', args)
        self.sources.write_bytes(changed)
        m.probe.return_value = dict(error='DNS 解析失败')
        with self.assertRaisesRegex(m.Problem, '预检'):
            m.apply(self.apt(), 'device', args)
        self.assertEqual(self.sources.read_bytes(), changed)
        m.probe.return_value = dict(ms=1)
        self.perform(self.apt(), 'reset', '')
        m.Apt.verify.assert_called_with('reset', 'https://deb.debian.org/debian')
        self.perform(self.apt(), 'restore', '')
        self.assertEqual(self.sources.read_bytes(), LINE)

    def test_reset_no_replacement_for_unknown_apt(self):
        original = b'deb https://unknown.example/debian bookworm main\n'
        self.sources.write_bytes(original)
        with self.assertRaisesRegex(m.Problem, '未发现可安全恢复'):
            m.Transaction(self.apt(), 'device').reset_preview()
        self.assertFalse(self.apt().store.exists())
        self.assertEqual(self.sources.read_bytes(), original)

    def test_reset_without_apt_get_cannot_offer_a_write(self):
        apt = self.apt()
        apt.available = False
        with self.assertRaisesRegex(m.Problem, 'apt-get'):
            m.Transaction(apt, 'device').reset_preview()
        self.assertFalse(apt.store.exists())
        self.assertEqual(self.sources.read_bytes(), LINE)

    def test_reset_pip_legacy_and_xdg_together_rollback_and_redaction(self):
        target = m.Pip().target
        legacy = self.root / '.pip/pip.conf'
        before = {target: b'[global]\r\nindex_url=https://user:secret@host/simple\r\nno_index=1\r\ntimeout=3\r\n',
                  legacy: b'[install]\nindex-url=https://a.org/simple\nindex-url=https://b.org/simple\nretries=3\n'}
        for path, raw in before.items():
            path.parent.mkdir(parents=True)
            path.write_bytes(raw)
        plan = m.Transaction(m.Pip(), 'device').reset_preview()
        self.assertEqual(len(plan['changes']), 4)
        self.assertNotIn('secret', json.dumps(plan))
        self.assertEqual(plan['url'], PYPI)
        self.assertFalse(m.Pip().store.exists())
        m.Pip.verify.side_effect = m.Problem('索引被覆盖')
        with self.assertRaisesRegex(m.Problem, '已回滚'):
            self.perform(m.Pip(), 'reset', '')
        self.assertEqual(m.Pip().files, before)
        m.Pip.verify.side_effect = None
        self.perform(m.Pip(), 'reset', '')
        m.Pip.verify.assert_called_with('reset', PYPI)
        self.assertEqual(target.read_bytes(), b'[global]\r\ntimeout=3\r\n')
        self.assertEqual(legacy.read_bytes(), b'[install]\nretries=3\n')
        self.assertNotIn('token', m.Transaction(m.Pip(), 'device').reset_preview())
        self.perform(m.Pip(), 'restore', '')
        self.assertEqual(m.Pip().files, before)

    def test_reset_pip_blocks_external_overrides_and_ambiguous_values(self):
        target = m.Pip().target
        target.parent.mkdir(parents=True)
        target.write_text('[global]\nindex-url=https://custom.org/simple\n')
        with patch.dict(os.environ, {'PIP_EXTRA_INDEX_URL': 'https://user:private@host/simple'}):
            with self.assertRaisesRegex(m.Problem, 'PIP_EXTRA_INDEX_URL') as err:
                self.plan(m.Pip(), 'reset', '')
            self.assertNotIn('private', str(err.exception))
        target.write_text('[global]\nextra-index-url=\n  https://a.org/simple\n')
        with self.assertRaisesRegex(m.Problem, '折行|多行'):
            self.plan(m.Pip(), 'reset', '')
        self.assertFalse(m.Pip().store.exists())

    def test_reset_without_pip_skips_even_when_a_configuration_exists(self):
        target = m.Pip().target
        target.parent.mkdir(parents=True)
        original = b'[global]\nindex-url=https://other.example/simple\n'
        target.write_bytes(original)
        with patch.object(m, 'command', return_value=subprocess.CompletedProcess([], 1)) as cmd:
            with self.assertRaisesRegex(m.Problem, '无法运行 pip'):
                m.Transaction(m.Pip(), 'device').reset_preview()
            self.assertEqual(cmd.call_args[0][0][-1], '--version')
            self.assertEqual(cmd.call_args[1]['env']['PIP_CONFIG_FILE'], os.devnull)
        self.assertEqual(target.read_bytes(), original)
        self.assertFalse(m.Pip().store.exists())

    def test_reset_venv_does_not_edit_user_configuration(self):
        venv = self.root / 'env'
        (venv / 'bin').mkdir(parents=True)
        (venv / 'pyvenv.cfg').touch()
        (venv / 'bin/python').symlink_to(sys.executable)
        target = venv / 'pip.conf'
        target.write_text('[global]\nno-index=yes\n')
        user = m.Pip().target
        user.parent.mkdir(parents=True)
        user.write_text('[global]\nindex-url=https://private.org/simple\n')
        with self.assertRaisesRegex(m.Problem, '其他作用域'):
            self.plan(m.Pip(str(venv)), 'reset', '')
        user.write_text('[global]\ntimeout=4\n')
        self.perform(m.Pip(str(venv)), 'reset', '')
        self.assertEqual(user.read_text(), '[global]\ntimeout=4\n')
        self.assertEqual(target.read_text(), '[global]\n')

    def test_foreign_owner_modified_files_and_stale_preview(self):
        args = self.plan(self.apt())
        self.sources.write_bytes(LINE + b'# other\n')
        with self.assertRaisesRegex(m.Problem, '重新预览'):
            m.apply(self.apt(), 'device', args)
        self.perform(self.apt())
        with self.assertRaisesRegex(m.Problem, '归属冲突'):
            self.plan(self.apt(), 'restore', '', 'foreign')
        self.assertEqual(m.Transaction(self.apt(), 'foreign').scan()['recovery'], {'kind': 'owner'})
        self.sources.write_bytes(b'# changed\n')
        changed = m.Transaction(self.apt(), 'device').scan()['recovery']
        self.assertEqual(changed['kind'], 'modified')
        self.assertEqual(changed['path'], str(self.sources))
        self.assertEqual(len(changed['expected']), 64)
        with self.assertRaisesRegex(m.Problem, '外部修改'):
            self.perform(self.apt(), 'restore', '')
        self.assertEqual(self.sources.read_bytes(), b'# changed\n')

    def test_preflight_and_verification_failures(self):
        other = self.parts / 'other.list'
        other.write_bytes(LINE.replace(b'bookworm', b'bookworm-updates'))
        m.probe.return_value = dict(error='HTTP 404')
        with self.assertRaisesRegex(m.Problem, '预检'):
            self.perform(self.apt())
        self.assertFalse((self.apt().store / 'state.json').exists())
        m.probe.return_value = {}
        m.Apt.verify.side_effect = m.Problem('bad signature')
        with self.assertRaisesRegex(m.Problem, '已回滚'):
            self.perform(self.apt())
        self.assertEqual(self.sources.read_bytes(), LINE)
        self.assertEqual(other.read_bytes(), LINE.replace(b'bookworm', b'bookworm-updates'))
        self.assertFalse(m.Transaction(self.apt(), 'device').active)

    def test_corrupt_backup_and_lock(self):
        self.perform(self.apt())
        tool = self.apt()
        fd = os.open(tool.store, os.O_RDONLY)
        try:
            m.fcntl.flock(fd, m.fcntl.LOCK_EX)
            with self.assertRaisesRegex(m.Problem, '其他设备正在'):
                self.perform(self.apt(), 'restore', '')
        finally:
            os.close(fd)
        (tool.store / m.digest(LINE)).write_text('bad')
        status = m.Transaction(self.apt(), 'device').scan()
        self.assertEqual(status['recovery']['kind'], 'backup')
        self.assertEqual(status['recovery']['backup'], str(tool.store / m.digest(LINE)))
        self.assertIn('备份丢失', status['blocked'])
        with self.assertRaisesRegex(m.Problem, '备份丢失'):
            self.plan(self.apt(), 'reset', '')
        with self.assertRaisesRegex(m.Problem, '备份丢失'):
            self.perform(self.apt(), 'restore', '')
        self.assertIn(URL, self.sources.read_text())
        (tool.store / m.digest(LINE)).write_bytes(LINE)
        self.assertIsNone(m.Transaction(self.apt(), 'device').scan()['recovery'])

    def test_unprivileged_apt_scan_defers_private_backup_check_to_admin(self):
        self.perform(self.apt())
        with patch.object(m.Transaction, 'original', side_effect=PermissionError), patch.object(m.os, 'geteuid', return_value=1000):
            status = m.Transaction(self.apt(), 'device').scan()
            self.assertFalse(status['blocked'])
            self.assertTrue(status['managed'])
        (self.apt().store / m.digest(LINE)).unlink()
        self.assertEqual(m.Transaction(self.apt(), 'device').scan()['recovery']['kind'], 'backup')

    def test_interrupt_recovery_and_symlink_refusal(self):
        m.Apt.verify.side_effect = KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            self.perform(self.apt())
        status = m.Transaction(self.apt(), 'device').scan()
        self.assertTrue(status['pending'])
        self.assertEqual(status['recovery']['kind'], 'pending')
        self.perform(self.apt(), 'restore', '')
        self.assertEqual(self.sources.read_bytes(), LINE)
        (self.parts / 'bad.list').symlink_to(self.sources)
        with self.assertRaisesRegex(m.Problem, '符号链接'):
            self.apt()

    def test_pip_layers_secrets_and_conflicts(self):
        target = m.Pip().target
        target.parent.mkdir(parents=True)
        secret = 'https://user:secret@private.example/simple'
        target.write_text('[global]\nindex-url = ' + PYPI + '\n')
        os.environ['PIP_INDEX_URL'] = secret
        result = m.Transaction(m.Pip(), 'device').scan()
        self.assertNotIn('secret', json.dumps(result))
        self.assertTrue(any('PIP_INDEX_URL' in msg for msg in result['issues']))
        with self.assertRaisesRegex(m.Problem, 'PIP_INDEX_URL'):
            self.perform(m.Pip(), 'set', PYPI)
        self.assertEqual(target.read_text(), '[global]\nindex-url = ' + PYPI + '\n')

    def test_pip_clean_preserves_unrelated_options_and_first_backup(self):
        target = m.Pip().target
        target.parent.mkdir(parents=True)
        original = b'# untouched\n[global]\ntimeout = 8\nindex-url=https://a.example/simple\n[install]\nindex-url=https://b.example/simple\n'
        target.write_bytes(original)
        self.perform(m.Pip(), 'set', PYPI)
        self.assertEqual(target.read_text().count(PYPI), 2)
        self.perform(m.Pip(), 'clean', '')
        self.assertEqual(target.read_text(), '# untouched\n[global]\ntimeout = 8\n[install]\n')
        self.perform(m.Pip(), 'restore', '')
        self.assertEqual(target.read_bytes(), original)

    def test_new_pip_file_removed_on_restore(self):
        target = m.Pip().target
        self.perform(m.Pip(), 'set', PYPI)
        self.assertIn(PYPI, target.read_text())
        self.perform(m.Pip(), 'restore', '')
        self.assertFalse(target.exists())

    def test_duplicate_pip_keys_are_removed_only_after_preview(self):
        target = m.Pip().target
        target.parent.mkdir(parents=True)
        original = '[global]\nindex-url = https://a.test/simple\nindex-url = https://b.test/simple\nretries = 3\n'
        target.write_text(original)
        preview = m.Transaction(m.Pip(), 'device').plan('clean', '')
        self.assertEqual(len(preview['changes']), 2)
        self.assertEqual(target.read_text(), original)
        self.perform(m.Pip(), 'clean', '')
        self.assertEqual(target.read_text(), '[global]\nretries = 3\n')
        self.perform(m.Pip(), 'restore', '')
        self.assertEqual(target.read_text(), original)

    def test_health_comparison_disconnected_and_connected(self):
        tool = self.apt()
        def probe(_, url, proxy=''):
            if proxy:
                return dict(url=url, ms=20)
            if 'tuna' in url:
                return dict(url=url, error='bad index')
            return dict(url=url, ms=30 if 'ustc' in url else 75)
        m.probe.side_effect = probe
        with patch.object(m, 'web_probe', side_effect=lambda u,p: dict(ms=33) if p else dict(error='timeout')):
            result = m.check_network({'apt':tool}, '', [{'name':'GitHub 2','url':'https://github.com/'}])
            self.assertFalse(result['tunnel'])
            self.assertEqual(len(result['rows']),4)
            self.assertTrue(all(not row['proxy'] for row in result['rows']))
            self.assertIn('ustc', result['rows'][0]['best']['url'])
            self.assertEqual(result['rows'][0]['choice'],'best')
            self.assertIsNone(result['rows'][1]['choice'])
            result = m.check_network({'apt':tool}, 'http://127.0.0.1:18080', [])
            self.assertTrue(all(r['choice']=='proxy' for r in result['rows']))

    def test_docker_challenge_and_curl_routing(self):
        with patch.object(m.shutil,'which',return_value='/bin/curl'), patch.object(m,'command') as cmd:
            cmd.return_value.returncode=0
            cmd.return_value.stdout=b'WWW-Authenticate: Bearer realm="https://auth.docker.io/token"\r\n\n401 0.2 0.3 000 0.01 0.10'
            self.assertEqual(m.web_probe(m.DOCKER,'')['ms'],200)
            self.assertIn('*',cmd.call_args[0][0])
            proxy='socks5h://127.0.0.1:18080'
            self.assertIn('error',m.web_probe('https://example.org/',proxy))
            args=cmd.call_args[0][0]
            self.assertEqual(args[args.index('--proxy')+1],proxy)
            self.assertEqual(args[args.index('--noproxy')+1],'')
            cmd.return_value.stdout=b'\n401 0.2 0.3 000 0.01 0.10'
            self.assertEqual(m.web_probe(m.DOCKER,'')['error'],'HTTP 401')

    def test_tunnel_timeout_retries_once_without_falling_back_to_direct(self):
        proxy = 'http://127.0.0.1:18080'
        google = 'https://www.google.com/generate_204'
        attempts = []
        def curl(args, timeout):
            route = args[args.index('--proxy') + 1]
            self.assertEqual(args[-1], google)
            self.assertEqual(args[args.index('--noproxy') + 1], '' if route else '*')
            if not route:
                return m.subprocess.CompletedProcess(args, 35, b'')
            self.assertEqual(route, proxy)
            self.assertEqual(args[args.index('--connect-timeout') + 1], '15')
            self.assertEqual(args[args.index('--max-time') + 1], '20')
            self.assertGreater(timeout, 20)
            attempts.append(route)
            if len(attempts) == 1:
                return m.subprocess.CompletedProcess(args, 28, b'\n000 0 15 200 0.001 0')
            return m.subprocess.CompletedProcess(args, 0, b'\n204 6.7 6.71 200 0.001 6')
        with patch.object(m.shutil, 'which', return_value='/bin/curl'), patch.object(m, 'command', side_effect=curl):
            result = m.check_network({}, proxy, [dict(name='Google', url=google)], m.fingerprint(['site',google]))
        self.assertEqual(attempts, [proxy, proxy])
        self.assertEqual(result['proxy'], proxy)
        self.assertEqual(len(result['rows']), 1)
        row = result['rows'][0]
        self.assertEqual(row['choice'], 'proxy')
        self.assertEqual(row['direct']['error'], 'TLS 握手失败')
        self.assertEqual(row['proxy'], dict(ms=6700, firstError='代理或 TLS 握手超时'))

    def test_persistent_errors_retries_and_certificate_failures(self):
        proxy = 'http://127.0.0.1:18080'
        key = m.fingerprint(['site',m.DOCKER])
        for code, metrics, message, count in [
                (28, b'000 0 15 000 0 0', '代理连接超时', 2),
                (28, b'000 0 20 200 0.1 3', '等待响应超时', 2),
                (56, b'000 0 1 407 0.01 0', '代理需要认证', 1),
                (60, b'', '证书校验失败', 1),
                (0, b'403 0.2 0.3 200 0.01 0.1', 'HTTP 403', 1)]:
            with self.subTest(code=code, error=message), patch.object(m.shutil, 'which', return_value='/bin/curl'), \
                    patch.object(m, 'command', return_value=m.subprocess.CompletedProcess([],code,b'\n'+metrics)) as cmd:
                row = m.check_network({}, proxy, [], key)['rows'][0]
                self.assertEqual(cmd.call_count, 1 + count)
                self.assertIsNone(row['choice'])
                self.assertEqual(row['proxy']['error'], message)
                self.assertEqual('firstError' in row['proxy'], count == 2)

    def test_proxy_concurrency_and_target_scope(self):
        active = peak = 0
        lock = threading.Lock()
        def check(url, route):
            nonlocal active, peak
            if not route:
                return dict(ms=100)
            with lock:
                active += 1
                peak = max(peak, active)
            time.sleep(.02)
            with lock:
                active -= 1
            return dict(ms=22)
        targets = [dict(name='test', url='https://example.org/%s' % i) for i in range(8)]
        with patch.object(m, 'web_probe', side_effect=check) as web:
            rows = m.check_network({}, 'http://127.0.0.1:18080', targets)['rows']
            self.assertEqual(len(rows), 11)
            self.assertEqual(len({r['key'] for r in rows}), 11)
            self.assertLessEqual(peak, 2)
            self.assertTrue(all(r['choice'] == 'proxy' for r in rows))
            web.reset_mock()
            with self.assertRaisesRegex(m.Problem, '目标已变化'):
                m.check_network({}, '', [], rows[-1]['key'])
            web.assert_not_called()
            with patch.object(m, 'platform_info', return_value=INFO), patch.object(m, 'Transaction') as tx:
                result = m.execute(dict(action='health', focus=rows[-1]['key'], targets=targets, proxy='',
                                        device='test', host='test', venv=''))
                tx.assert_not_called()
                web.assert_called_once_with(targets[-1]['url'], '')
                self.assertFalse(result['health']['tunnel'])

    def test_index_retest_keeps_mirrors_direct_and_retries_only_the_official_proxy(self):
        proxy = 'socks5h://127.0.0.1:18080'
        attempts = []
        def check(tool, url, route=''):
            if route:
                self.assertEqual(url, PYPI)
                self.assertEqual(route, proxy)
                attempts.append(1)
                if len(attempts) == 1:
                    return dict(error='连接中断', retryable=True)
            return dict(url=url, ms=1 if route else 100)
        m.probe.side_effect = check
        with patch.object(m, 'web_probe') as web:
            rows = m.check_network({'apt':self.apt(), 'pip':m.Pip()}, proxy, [], 'pip')['rows']
            web.assert_not_called()
        self.assertEqual(len(rows), 1)
        self.assertEqual(len(rows[0]['mirrors']), 3)
        self.assertEqual(rows[0]['proxy']['firstError'], '连接中断')
        self.assertEqual(rows[0]['choice'], 'proxy')
        self.assertEqual(m.probe.call_count, 6)

    def test_template_is_read_only_and_uses_only_valid_direct_candidates(self):
        def make(name):
            t = self.apt()
            t.available=True
            return t
        def probe(tool,url):
            if 'ustc' in url:
                return dict(url=url,ms=2)
            return dict(url=url,error='HTTP 404')
        m.probe.side_effect=probe
        rows=m.preflight(make,'device',{'apt':{'provider':'auto'},'pip':{'provider':'skip'}})
        self.assertEqual(len(rows),1)
        self.assertEqual(rows[0]['status'],'ready')
        self.assertIn('ustc',rows[0]['url'])
        self.assertFalse(make('apt').store.exists())
        self.assertEqual(self.sources.read_bytes(),LINE)
        self.sources.write_bytes(LINE+b'# changed externally\n')
        with self.assertRaisesRegex(m.Problem,'重新预览'):
            m.apply(make('apt'),'device',dict(mode='set',url=rows[0]['url'],token=rows[0]['token']))

    def test_incompatible_template_foreign_device_and_blocked_probe(self):
        def make(name):
            t=self.apt()
            t.available=True
            return t
        custom={'provider':'custom','repo':'ubuntu','url':'https://example.org/ubuntu'}
        self.assertEqual(m.preflight(make,'device',{'apt':custom})[0]['status'],'blocked')
        m.probe.assert_not_called()
        self.perform(self.apt())
        self.assertIn('归属冲突',m.preflight(make,'another',{'apt':{'provider':'tuna'}})[0]['message'])
        m.probe.return_value=dict(error='DNS 解析失败')
        row=m.preflight(make,'device',{'apt':{'provider':'official'}})[0]
        self.assertEqual(row['status'],'blocked')
        self.assertNotIn('token',row)

    def test_pip_origin_reports_line_numbers_without_running_shell(self):
        (self.root/'.bashrc').write_text('# comment\nexport PIP_INDEX_URL=https://user:secret@host\ntouch '+str(self.root/'marker')+'\n')
        os.environ['PIP_INDEX_URL']='https://user:secret@host'
        report=m.Transaction(m.Pip(),'device').scan()
        self.assertEqual(report['origins'][0]['line'],2)
        self.assertNotIn('secret',json.dumps(report))
        self.assertFalse((self.root/'marker').exists())

    def test_urls_and_index_content(self):
        for url in ['http://a.org', 'https://user:secret@x.org', 'https://x/?q=1',
                    "https://x/'\n", 'https://x/../abc', 'file:///etc/passwd']:
            with self.assertRaises(m.Problem):
                m.address(url)
        self.assertFalse(self.apt().valid(b'<html>200</html>'))
        self.assertFalse(m.Pip().valid(b'<html>200</html>'))
        self.assertTrue(m.Pip().valid(b'<a href="../../pip-24.0.tar.gz#something">pip</a>'))


class TransportTests(unittest.TestCase):
    def test_quick_check_only_uses_health_proxy_route(self):
        proxy = 'http://127.0.0.1:18080'
        request = dict(action='quick', url='https://example.org/', proxy=proxy)
        with patch.object(m, 'platform_info') as info, patch.object(m, 'web_probe') as probe:
            probe.side_effect = [dict(error='连接中断', retryable=True), dict(ms=35)]
            self.assertEqual(m.execute(request), dict(ms=35, firstError='连接中断'))
            self.assertEqual([call.args for call in probe.call_args_list], [(request['url'], proxy)] * 2)
            with self.assertRaisesRegex(m.Problem, '请先开启'):
                m.execute(dict(request, proxy=''))
            info.assert_not_called()

    def standalone(self, fake_curl=''):
        script = Path(m.__file__).with_name('proxy_check.sh').read_text()
        # No external programs are available. The fake reports each call on stderr.
        if fake_curl:
            fake_curl = 'curl() { echo "call $*" >&2; ' + fake_curl + '; }\n'
        return subprocess.run(['/bin/sh', '-s', '--', 'http://127.0.0.1:18080', PYPI],
                              env={'PATH': '/nonexistent'}, input=fake_curl + script,
                              capture_output=True, text=True, encoding='utf-8', timeout=5)

    def test_standalone_uses_explicit_proxy_and_times_first_byte(self):
        first = self.standalone()
        self.assertNotEqual(first.returncode, 0)
        self.assertIn('未尝试直连', first.stderr)
        success = 'echo "204 0.2 200 0.01 0.1"'
        for prefix, count in [('', 1), ('if [ "$attempt" = 1 ]; then echo "000 0 200 0.01 0"; return 28; fi; ', 2)]:
            result = self.standalone(prefix + success)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, '0.2\n')
            self.assertEqual(result.stderr.count('call '), count)
            self.assertEqual(result.stderr.count('--proxy http://127.0.0.1:18080 --noproxy  --connect-timeout 15 --max-time 20'), count)

    def test_standalone_retries_only_transient_failures(self):
        for metrics, code, reason, count in [
                ('000 0 407 0.01 0', 56, '代理需要认证', 1),
                ('407 0.2 000 0.01 0', 0, '代理需要认证', 1),
                ('000 0 200 0.01 0', 60, '证书校验失败', 1),
                ('404 0.1 200 0.01 0.08', 0, 'HTTP 404', 1),
                ('000 0 000 0 0', 28, '代理连接超时', 2),
                ('000 0 200 0.01 0', 28, '代理或 TLS 握手超时', 2),
                ('000 0 200 0.01 0.05', 28, '等待响应超时', 2),
                ('200 0.1 200 0.01 0.05', 28, '下载超时', 2),
                ('503 0.1 200 0.01 0.05', 0, 'HTTP 503', 2),
                ('000 0 200 0.01 0.05', 92, 'HTTP/2 连接中断', 2)]:
            with self.subTest(reason=reason, metrics=metrics):
                result = self.standalone('echo "' + metrics + '"; return ' + str(code))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stderr.count('call '), count)
                self.assertIn(reason, result.stderr)
                self.assertEqual('已重试' in result.stderr, count == 2)

    def test_no_curl_does_not_leak_proxy_tests_to_direct(self):
        with patch.object(m.shutil, 'which', return_value=None), patch.object(m, 'direct_sample') as direct:
            for proxy in ('socks5h://127.0.0.1:18080', 'http://127.0.0.1:18080'):
                for result in (m.web_probe(PYPI, proxy), m.probe(m.Pip(), PYPI, proxy)):
                    self.assertIn('需要远端 curl', result['error'])
                    self.assertFalse(result.get('retryable'))
            direct.assert_not_called()
            direct.return_value = (b'', 503, .15, .3, 0)
            self.assertEqual(m.web_probe(PYPI, ''), dict(error='HTTP 503', retryable=True))
            self.assertIn('HTTP 503', m.probe(m.Pip(), PYPI)['error'])
            direct.return_value = (b'', 204, .15, .3, 0)
            self.assertEqual(m.web_probe(PYPI, ''), dict(ms=150))

    def test_direct_curl_timeout_stages_and_limits(self):
        for metrics, reason in [(b'0 0 5 0 0 0', '连接超时'), (b'0 0 5 0 .1 0', 'TLS 握手超时'),
                                (b'0 0 12 0 .1 .2', '等待响应超时'), (b'200 1 12 0 .1 .2', '下载超时')]:
            result = m.subprocess.CompletedProcess([], 28, b'\n' + metrics)
            with patch.object(m.shutil, 'which', return_value='/bin/curl'), patch.object(m, 'command', return_value=result) as cmd:
                self.assertEqual(m.web_probe(PYPI, '')['error'], reason)
                self.assertEqual(m.probe(m.Pip(), PYPI)['error'], reason)
                args = cmd.call_args[0][0]
                self.assertEqual(args[args.index('--connect-timeout') + 1], '5')
                self.assertEqual(args[args.index('--max-time') + 1], '12')

    def test_direct_urllib_failures_and_proxy_mirror_retries(self):
        with patch.object(m.shutil, 'which', return_value=None), patch.object(m.urllib.request, 'build_opener') as opener:
            for failure, reason in [(m.socket.timeout(), '连接超时'), (m.socket.gaierror(), 'DNS 解析失败'),
                                    (m.ssl.SSLCertVerificationError(), '证书校验失败'), (m.ssl.SSLError(), 'TLS 握手失败')]:
                opener.return_value.open.side_effect = m.urllib.error.URLError(failure)
                result = m.web_probe(PYPI, '')
                self.assertEqual(result['error'], reason)
                self.assertEqual(bool(result.get('retryable')), reason != '证书校验失败')
                opener.return_value.open.assert_called_with(PYPI, timeout=5)
        route = 'http://127.0.0.1:18080'
        with patch.object(m, 'platform_info', return_value=INFO), patch.object(m, 'probe') as check:
            check.side_effect = [dict(error='连接中断', retryable=True), dict(ms=55)]
            result = m.execute(dict(device='dev', host='test', venv='', action='test', tool='pip', urls=[PYPI], proxy=route))
            self.assertEqual(result['results'], [dict(url=PYPI, ms=55, firstError='连接中断')])
            self.assertEqual([call.args[-1] for call in check.call_args_list], [route, route])


if __name__ == '__main__':
    unittest.main()
