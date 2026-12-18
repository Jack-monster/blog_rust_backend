"""Install as a root-owned SSH forced command. Never execute input as shell."""
import fcntl
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

LIVE = Path('/opt/jason-blog/blog-backend')
STATE = Path('/etc/jason-blog')
BACKUPS = STATE / 'releases'
DATA = Path('/var/lib/jason-blog')
LIMIT = 64 * 1024 * 1024


def service(action):
    subprocess.run(['systemctl', action, 'jason-blog'], check=True)


def health():
    for _ in range(15):
        result = subprocess.run([
            'curl', '--noproxy', '*', '--max-time', '4', '-fs',
            '--resolve', 'jasonzhang.net.cn:443:127.0.0.1',
            'https://jasonzhang.net.cn/api/v1/public/site',
        ], stdout=subprocess.PIPE)
        if result.returncode == 0:
            site = json.loads(result.stdout)
            if all(isinstance(site.get(k), list) for k in ('notes', 'projects', 'timeline', 'stackGroups')):
                return
        time.sleep(1)
    raise RuntimeError('Blog health check failed')


def install(binary, revision):
    health()
    BACKUPS.mkdir(mode=0o700, exist_ok=True)
    backup = Path(tempfile.mkdtemp(prefix=revision[:12] + '-', dir=BACKUPS))
    shutil.copy2(LIVE, backup / LIVE.name)
    print('Backup:', backup, flush=True)
    with tempfile.TemporaryDirectory(dir=LIVE.parent) as tmp:
        staged = Path(tmp) / LIVE.name
        staged.write_bytes(binary)
        staged.chmod(0o755)
        service('stop')
        try:
            subprocess.run(['cp', '-a', DATA, backup / 'data'], check=True)
            staged.replace(LIVE)
            service('start')
            health()
        except BaseException:
            service('stop')
            shutil.copy2(backup / LIVE.name, staged)
            staged.replace(LIVE)
            service('start')
            health()
            raise
    (STATE / 'deployed-commit').write_text(revision + '\n')
    print('Healthy:', revision)


def main():
    os.umask(0o077)
    request = re.fullmatch(r'deploy ([0-9a-f]{40}) ([0-9a-f]{64})',
                           os.environ.get('SSH_ORIGINAL_COMMAND', ''))
    if not request:
        sys.exit('Invalid deploy command')
    revision, digest = request.groups()
    with (STATE / 'deploy.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        payload = sys.stdin.buffer.read(LIMIT + 1)
        if len(payload) > LIMIT or hashlib.sha256(payload).hexdigest() != digest:
            sys.exit('Invalid checksum or size')
        with gzip.GzipFile(fileobj=io.BytesIO(payload)) as archive:
            binary = archive.read(LIMIT + 1)
        if len(binary) > LIMIT or not binary.startswith(b'\x7fELF\x02\x01') or binary[18:20] != b'\x3e\x00':
            sys.exit('Expected an x86-64 Linux binary')
        install(binary, revision)


if __name__ == '__main__':
    main()
