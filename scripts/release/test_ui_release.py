import json
from pathlib import Path
import tempfile
import unittest

from android_package import verify_release
from ui_release_manifest import EXPECTED, build


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name)
        self.apk = {
            'name': 'pb-mapper-arm64-v8a.apk', 'size': 10, 'sha256': 'a' * 64,
            'platform': 'android',
            'package_id': 'com.pb_mapper.ui', 'version': '0.9.5',
            'version_code': 2906, 'abis': ['arm64-v8a'],
            'certificate_sha256': 'b' * 64,
        }

    def test_upgrade_requires_stable_identity_and_increasing_code(self):
        previous = dict(self.apk, version_code=2905)
        verify_release(self.apk, '0.9.5', 'b' * 64, previous)
        for change in ({'certificate_sha256': 'c' * 64}, {'version_code': 2906}):
            with self.assertRaises(ValueError):
                verify_release(self.apk, '0.9.5', 'b' * 64, dict(previous, **change))
        with self.assertRaises(ValueError):
            verify_release(dict(self.apk, package_id='another.app'), '0.9.5', 'b' * 64)

    def test_desktop_release_is_complete_without_mobile(self):
        for name in EXPECTED:
            (self.directory / name).write_bytes(b'package')
        pubspec = Path(__file__).resolve().parents[2] / 'ui/pubspec.yaml'
        version = next(line.split()[1].split('+')[0] for line in pubspec.read_text(encoding='utf-8').splitlines()
                       if line.startswith('version:'))
        manifest = json.loads(build(self.directory, f'v{version}', 'commit').read_text())
        self.assertEqual({item['name'] for item in manifest['assets']}, EXPECTED)
        (self.directory / next(iter(EXPECTED))).unlink()
        with self.assertRaises(SystemExit):
            build(self.directory, f'v{version}', 'commit')


if __name__ == '__main__':
    unittest.main()
