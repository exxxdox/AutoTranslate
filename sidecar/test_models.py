import hashlib
import json
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

from models import install_models


class ModelInstallTest(unittest.TestCase):
    def setUp(self):
        self.workspace = tempfile.TemporaryDirectory()
        self.addCleanup(self.workspace.cleanup)
        root = Path(self.workspace.name)
        self.source = root / 'source'
        self.source.mkdir()
        self.destination = root / 'installed'

    def manifest(self, path, **extra):
        return [{'file': path.name, 'sha256': hashlib.sha256(path.read_bytes()).hexdigest(), **extra}]

    def test_digest_mismatch_keeps_existing_model(self):
        source = self.source / 'model.bin'
        source.write_bytes(b'expected')
        manifest = self.manifest(source)
        self.destination.mkdir()
        installed = self.destination / source.name
        installed.write_bytes(b'old version')
        source.write_bytes(b'bad download')

        with self.assertRaisesRegex(ValueError, 'SHA-256'):
            install_models(self.destination, self.source, manifest)

        self.assertEqual(installed.read_bytes(), b'old version')

    def test_installs_only_requested_recognizer_and_reuses_shared_files(self):
        base = self.source / 'ggml-base.bin'
        high = self.source / 'ggml-large-v3-turbo-q5_0.bin'
        vad = self.source / 'vad.bin'
        base.write_bytes(b'base')
        high.write_bytes(b'high')
        vad.write_bytes(b'vad')
        manifest = self.manifest(base, asr=True) + self.manifest(high, asr=True) + self.manifest(vad)
        install_models(self.destination, self.source, manifest)
        self.assertFalse((self.destination / high.name).exists())
        self.assertTrue((self.destination / vad.name).is_file())

        base.unlink()
        vad.unlink()
        install_models(self.destination, self.source, manifest, asr_model=high.name)
        self.assertEqual((self.destination / high.name).read_bytes(), b'high')
        self.assertEqual((self.destination / base.name).read_bytes(), b'base')
        with self.assertRaisesRegex(ValueError, 'Unknown speech recognition model'):
            install_models(self.destination, self.source, manifest, asr_model='../../unknown.bin')

    def test_downloads_from_verified_mirror_when_primary_is_unreachable(self):
        source = self.source / 'ggml-base.bin'
        source.write_bytes(b'weights')
        primary, mirror = 'https://models.example/base', 'https://mirror.example/base'
        manifest = self.manifest(source, asr=True, url=primary, mirror=mirror)
        with patch('models.urlopen', side_effect=[TimeoutError(), BytesIO(b'weights')]) as download:
            install_models(self.destination, manifest=manifest)
            self.assertEqual([call.args[0] for call in download.call_args_list], [primary, mirror])
        self.assertEqual((self.destination / source.name).read_bytes(), b'weights')
        with patch('models.urlopen', side_effect=[TimeoutError(), BytesIO(b'corrupt')]):
            with self.assertRaisesRegex(ValueError, 'SHA-256'):
                install_models(self.destination / 'corrupt', manifest=manifest)
        self.assertFalse((self.destination / 'corrupt' / source.name).exists())

    def test_imports_verified_argos_package_and_reuses_existing_files(self):
        archive = self.source / 'package.argosmodel'
        with ZipFile(archive, 'w') as package:
            package.writestr('translate-en_zh/metadata.json', json.dumps({'from_code': 'en', 'to_code': 'zh'}))
            package.writestr('translate-en_zh/model/model.bin', b'weights')
            package.writestr('translate-en_zh/sentencepiece.model', b'tokenizer')
        manifest = self.manifest(archive, route=['en', 'zh'])
        install_models(self.destination, self.source, manifest)
        archive.unlink()
        install_models(self.destination, self.source, manifest)
        self.assertEqual((self.destination / 'argos/translate-en_zh/model/model.bin').read_bytes(), b'weights')

    def test_rejects_zip_path_escape(self):
        archive = self.source / 'package.argosmodel'
        with ZipFile(archive, 'w') as package:
            package.writestr('translate-en_zh/../../unexpected', b'outside')
        manifest = self.manifest(archive, route=['en', 'zh'])
        with self.assertRaisesRegex(ValueError, 'Unsafe'):
            install_models(self.destination, self.source, manifest)
        self.assertFalse((self.destination / 'argos/translate-en_zh').exists())


if __name__ == '__main__':
    unittest.main()
