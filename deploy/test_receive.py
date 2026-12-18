import gzip
import hashlib
import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch, call

import receive


class Deployment(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.live = root / 'backend'
        self.live.write_bytes(b'old')
        self.data = root / 'data'
        self.data.mkdir()
        (self.data / 'note').write_bytes(b'original')
        paths = patch.multiple(receive, STATE=root, BACKUPS=root / 'backups',
                               LIVE=self.live, DATA=self.data)
        paths.start()
        self.addCleanup(paths.stop)
        self.revision = 'a' * 40

    @patch('receive.install')
    def test_rejects_untrusted_input(self, install):
        payload = gzip.compress(b'not an executable')
        digest = hashlib.sha256(payload).hexdigest()
        for command in ['bash', f'deploy {self.revision} {digest}; id',
                        f'deploy {self.revision} {"0"*64}', f'deploy {self.revision} {digest}']:
            with patch.dict(os.environ, SSH_ORIGINAL_COMMAND=command), \
                    patch('sys.stdin', io.TextIOWrapper(io.BytesIO(payload))), \
                    patch('os.umask'), self.assertRaises(SystemExit):
                receive.main()
        install.assert_not_called()

    @patch('receive.service')
    @patch('receive.health', side_effect=[None, RuntimeError('unhealthy'), None])
    def test_rollback(self, health, service):
        with self.assertRaisesRegex(RuntimeError, 'unhealthy'):
            receive.install(b'new', self.revision)
        self.assertEqual(self.live.read_bytes(), b'old')
        self.assertEqual(service.call_args_list, [call('stop'), call('start')] * 2)
        self.assertFalse((receive.STATE / 'deployed-commit').exists())

    @patch('receive.service')
    @patch('receive.health')
    def test_success(self, health, service):
        receive.install(b'new', self.revision)
        self.assertEqual(self.live.read_bytes(), b'new')
        backup, = receive.BACKUPS.iterdir()
        self.assertEqual((backup / 'backend').read_bytes(), b'old')
        self.assertEqual((backup / 'data/note').read_bytes(), b'original')
        self.assertEqual((receive.STATE / 'deployed-commit').read_text().strip(), self.revision)
