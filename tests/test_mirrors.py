"""Offline mirror-agent tests. All file mutations use temp directories."""
import json
import os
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

    def test_foreign_owner_modified_files_and_stale_preview(self):
        args = self.plan(self.apt())
        self.sources.write_bytes(LINE + b'# other\n')
        with self.assertRaisesRegex(m.Problem, '重新预览'):
            m.apply(self.apt(), 'device', args)
        self.perform(self.apt())
        with self.assertRaisesRegex(m.Problem, '归属冲突'):
            self.plan(self.apt(), 'restore', '', 'foreign')
        self.sources.write_bytes(b'# changed\n')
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
        with self.assertRaisesRegex(m.Problem, '备份丢失'):
            self.perform(self.apt(), 'restore', '')
        self.assertIn(URL, self.sources.read_text())

    def test_interrupt_recovery_and_symlink_refusal(self):
        m.Apt.verify.side_effect = KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            self.perform(self.apt())
        self.assertTrue(m.Transaction(self.apt(), 'device').scan()['pending'])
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


if __name__ == '__main__':
    unittest.main()
