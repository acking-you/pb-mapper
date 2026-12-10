"""Fail-closed release checks; no Apple or GitHub credentials required."""

import argparse
import os
import unittest
from unittest.mock import patch

import macos_package


class ReleaseSafetyTests(unittest.TestCase):
    def test_missing_credentials_does_not_produce_an_unsigned_artifact(self):
        with patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(RuntimeError, 'MACOS_SIGNING_IDENTITY'):
                macos_package.package(argparse.Namespace())


if __name__ == '__main__':
    unittest.main()
