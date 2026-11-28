import hashlib
import json
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

from models import MANIFEST, USER_AGENT, install_models, model_status, prepare_candidate


class ModelInstallTest(unittest.TestCase):
    def test_independent_download_and_inventory_use_the_same_groups(self):
        manifest = json.loads(MANIFEST.read_text(encoding='utf-8'))
        before = {item['id']: item for item in model_status(self.destination, 'high', manifest)}
        self.assertEqual({key: item['total'] for key, item in before.items()}, {
            'recognition': 2, 'vad': 1, 'smartTurn': 1, 'runtime': 1, 'gpuRuntime': 1,
            'liveTranslation': 12, 'finalTranslation': 1,
        })
        self.assertTrue(all(not item['ready'] for item in before.values()))

        source = self.source / 'high-weights.gguf'
        source.write_bytes(b'verified weights')
        projector = self.source / 'high-projector.gguf'
        projector.write_bytes(b'verified projector')
        translation = self.source / 'translation.gguf'
        translation.write_bytes(b'verified translation')
        manifest = (self.manifest(source, tier='high')
                    + self.manifest(projector, tier='high')
                    + self.manifest(translation, role='translation'))
        install_models(self.destination, self.source, manifest, asr_model='high', group='finalTranslation')
        self.assertEqual([path.name for path in self.destination.iterdir()], [translation.name])

        (self.destination / source.name).write_bytes(source.read_bytes())
        with patch('models.checksum', side_effect=AssertionError('inventory must remain lightweight')):
            after = {item['id']: item for item in model_status(self.destination, 'high', manifest)}
        self.assertTrue(after['finalTranslation']['ready'])
        self.assertEqual(after['recognition']['installed'], 1)
        self.assertFalse(after['recognition']['ready'])

    def test_translation_weights_are_shared_and_use_the_large_weight_size_limit(self):
        manifest = json.loads(MANIFEST.read_text(encoding='utf-8'))
        weights = [entry for entry in manifest if entry.get('role') == 'translation']
        self.assertEqual(len(weights), 1)
        self.assertNotIn('tier', weights[0])
        with patch('models.download_model') as download, patch('models.checksum', return_value=weights[0]['sha256']):
            prepare_candidate(weights[0], self.destination, None)
        self.assertGreaterEqual(download.call_args.args[2], 1_133_080_448)

    def test_manifest_only_downloads_routes_for_supported_languages(self):
        routes = [tuple(entry['route']) for entry in json.loads(MANIFEST.read_text(encoding='utf-8'))
                  if 'route' in entry]
        self.assertCountEqual(routes, [
            ('en', 'zh'), ('ar', 'en'), ('de', 'en'), ('fr', 'en'), ('es', 'en'), ('pt', 'en'),
            ('it', 'en'), ('ko', 'en'), ('ru', 'en'), ('th', 'en'), ('vi', 'en'), ('ja', 'en'),
        ])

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
        manifest = self.manifest(base, tier='low') + self.manifest(high, tier='high') + self.manifest(vad)
        install_models(self.destination, self.source, manifest)
        self.assertFalse((self.destination / high.name).exists())
        self.assertTrue((self.destination / vad.name).is_file())

        base.unlink()
        vad.unlink()
        install_models(self.destination, self.source, manifest, asr_model='high')
        self.assertEqual((self.destination / high.name).read_bytes(), b'high')
        self.assertEqual((self.destination / base.name).read_bytes(), b'base')
        with self.assertRaisesRegex(ValueError, 'Unknown speech recognition model'):
            install_models(self.destination, self.source, manifest, asr_model='../../unknown.bin')

    def test_installs_both_files_for_only_the_selected_qwen_tier(self):
        manifest = []
        for tier in ('low', 'high'):
            for role in ('weights', 'projector'):
                source = self.source / f'{tier}-{role}.gguf'
                source.write_bytes(b'verified synthetic Qwen asset')
                manifest.extend(self.manifest(source, tier=tier, role=role))
        install_models(self.destination, self.source, manifest, asr_model='high')
        self.assertEqual(sorted(path.name for path in self.destination.iterdir()),
                         ['high-projector.gguf', 'high-weights.gguf'])

    def test_downloads_from_verified_mirror_when_primary_is_unreachable(self):
        source = self.source / 'ggml-base.bin'
        source.write_bytes(b'weights')
        primary, mirror = 'https://models.example/base', 'https://mirror.example/base'
        manifest = self.manifest(source, tier='low', url=primary, mirror=mirror)
        with patch('models.urlopen', side_effect=[TimeoutError(), BytesIO(b'weights')]) as download:
            install_models(self.destination, manifest=manifest)
            self.assertEqual([call.args[0].full_url for call in download.call_args_list], [primary, mirror])
        self.assertEqual((self.destination / source.name).read_bytes(), b'weights')
        with patch('models.urlopen', side_effect=[TimeoutError(), BytesIO(b'corrupt')]):
            with self.assertRaisesRegex(ValueError, 'SHA-256'):
                install_models(self.destination / 'corrupt', manifest=manifest)
        self.assertFalse((self.destination / 'corrupt' / source.name).exists())

    def test_network_downloads_identify_as_a_browser(self):
        # argos-net.com rejects urllib's default User-Agent with HTTP 403.
        source = self.source / 'ggml-base.bin'
        source.write_bytes(b'weights')
        manifest = self.manifest(source, tier='low', url='https://models.example/base')
        with patch('models.urlopen', return_value=BytesIO(b'weights')) as download:
            install_models(self.destination, manifest=manifest)
        self.assertEqual(download.call_args_list[0].args[0].get_header('User-agent'), USER_AGENT)

    def test_network_download_reports_progress_for_the_ui(self):
        source = self.source / 'ggml-base.bin'
        source.write_bytes(b'weights')
        manifest = self.manifest(source, tier='low', url='https://models.example/base')

        class Response(BytesIO):
            headers = {'Content-Length': '7'}

        with patch('models.urlopen', return_value=Response(b'weights')), \
                patch('models.report_progress') as report:
            install_models(self.destination, manifest=manifest)
        self.assertEqual(report.call_args_list[-1].args, (source.name, 7, 7))

    def test_runtime_fallback_requests_binary_release_asset(self):
        source = self.source / 'runtime.zip'
        source.write_bytes(b'verified release')
        manifest = self.manifest(source, runtime='cpu', url='https://release.example/runtime.zip',
                                 mirror='https://api.example/releases/assets/42')
        with patch('models.urlopen', side_effect=[TimeoutError(), BytesIO(b'verified release')]) as download:
            install_models(self.destination, manifest=manifest)
        request = download.call_args_list[-1].args[0]
        self.assertEqual(request.full_url, manifest[0]['mirror'])
        self.assertEqual(request.get_header('Accept'), 'application/octet-stream')

    def test_missing_vulkan_archive_still_prepares_required_offline_assets(self):
        cpu = self.source / 'cpu.zip'
        gpu = self.source / 'gpu.zip'
        cpu.write_bytes(b'CPU runtime')
        gpu.write_bytes(b'Vulkan runtime')
        manifest = self.manifest(gpu, runtime='gpu') + self.manifest(cpu, runtime='cpu')
        gpu.unlink()
        install_models(self.destination, self.source, manifest)
        self.assertEqual((self.destination / cpu.name).read_bytes(), b'CPU runtime')
        self.assertFalse((self.destination / gpu.name).exists())

    def test_network_fetch_installs_cpu_before_attempting_vulkan(self):
        cpu = self.source / 'cpu.zip'
        gpu = self.source / 'gpu.zip'
        cpu.write_bytes(b'CPU runtime')
        gpu.write_bytes(b'Vulkan runtime')
        manifest = self.manifest(gpu, runtime='gpu', url='https://release.example/gpu') + \
            self.manifest(cpu, runtime='cpu', url='https://release.example/cpu')
        with patch('models.urlopen', side_effect=[BytesIO(b'CPU runtime'), TimeoutError()]) as download:
            install_models(self.destination, manifest=manifest)
        self.assertEqual([call.args[0].full_url for call in download.call_args_list],
                         ['https://release.example/cpu', 'https://release.example/gpu'])
        self.assertTrue((self.destination / cpu.name).is_file())
        self.assertFalse((self.destination / gpu.name).exists())
        with patch('models.urlopen', side_effect=TimeoutError()) as download:
            with self.assertRaises(TimeoutError):
                install_models(self.destination, manifest=manifest, group='gpuRuntime')
        self.assertEqual(download.call_args.args[0].full_url, 'https://release.example/gpu')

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
        live = next(item for item in model_status(self.destination, manifest=manifest)
                    if item['id'] == 'liveTranslation')
        self.assertTrue(live['ready'])

    def test_repair_replaces_damaged_argos_model_even_with_an_install_marker(self):
        archive = self.source / 'package.argosmodel'
        with ZipFile(archive, 'w') as package:
            package.writestr('translate-en_zh/metadata.json', json.dumps({'from_code': 'en', 'to_code': 'zh'}))
            package.writestr('translate-en_zh/model/model.bin', b'weights')
            package.writestr('translate-en_zh/sentencepiece.model', b'tokenizer')
        manifest = self.manifest(archive, route=['en', 'zh'])
        install_models(self.destination, self.source, manifest)
        installed = self.destination / 'argos/translate-en_zh/model/model.bin'
        installed.write_bytes(b'damaged')

        install_models(self.destination, self.source, manifest, group='liveTranslation', repair=True)

        self.assertEqual(installed.read_bytes(), b'weights')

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
