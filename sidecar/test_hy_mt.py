import contextlib
import io
import json
import socket
import tempfile
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

from hy_mt import DraftCancellation, TranslationCancelled, start_translation, translate_direct, translate_draft, wait_for_idle
from models import checksum


class DirectTranslationTest(unittest.TestCase):
    def test_rejects_unverified_weight_without_starting_the_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'mt.gguf').write_bytes(b'wrong model')
            with patch('hy_mt.read_manifest', return_value=[
                {'role': 'translation', 'file': 'mt.gguf', 'sha256': 'pinned digest'},
            ]), patch('hy_mt.start_server') as start:
                with self.assertRaisesRegex(LookupError, 'missing_models'):
                    with start_translation(root, 'auto'):
                        self.fail('The unverified weight must not be loaded')
                start.assert_not_called()

    def test_auto_reserves_gpu_for_asr_and_explicit_gpu_can_fall_back_to_cpu(self):
        @contextlib.contextmanager
        def start(executable, weights, *, backend):
            calls.append(backend)
            if backend == 'gpu':
                raise OSError('Vulkan unavailable')
            yield (1234, 'token')

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            model = root / 'mt.gguf'
            model.write_bytes(b'fixture')
            for backend in ('gpu', 'cpu'):
                (root / f'{backend}.zip').touch()
            manifest = [
                {'role': 'translation', 'file': model.name, 'sha256': checksum(model)},
                *({'runtime': backend, 'file': f'{backend}.zip', 'sha256': 'verified archive'}
                  for backend in ('gpu', 'cpu')),
            ]
            with patch('hy_mt.read_manifest', return_value=manifest), \
                    patch('hy_mt.runtime_directory', side_effect=lambda: contextlib.nullcontext(root)), \
                    patch('hy_mt.extract_runtime', return_value=root / 'llama-server.exe'), \
                    patch('hy_mt.start_server', side_effect=start):
                for preference, expected in [('auto', ['cpu']), ('gpu', ['gpu', 'cpu'])]:
                    calls = []
                    with start_translation(root, preference) as result:
                        self.assertEqual(result, (1234, 'token'))
                    self.assertEqual(calls, expected)
                calls = []
                with self.assertRaises(LookupError):
                    with start_translation(root, 'gpu', gpu_only=True):
                        self.fail('GPU-only drafts cannot fall back to Hy-MT2 CPU')
                self.assertEqual(calls, ['gpu'])

    def test_only_returns_a_completed_translation_and_keeps_spoken_input_separate(self):
        connection = MagicMock()

        def response(reason):
            result = io.BytesIO(json.dumps({'choices': [
                {'message': {'content': ' 不要交给他。 '}, 'finish_reason': reason},
            ]}).encode())
            result.status = 200
            return result

        connection.getresponse.side_effect = [response('stop'), response('length')]
        with patch('hy_mt.http.client.HTTPConnection', return_value=connection) as connect:
            source = '渡すわけにはまいらん。'
            self.assertEqual(translate_direct((1234, 'test token'), source), '不要交给他。')
            connect.assert_called_with('127.0.0.1', 1234, timeout=15)
            method, path, body = connection.request.call_args.args
            self.assertEqual((method, path), ('POST', '/v1/chat/completions'))
            self.assertEqual(json.loads(body)['messages'][-1], {'role': 'user', 'content': source})
            with self.assertRaisesRegex(ValueError, 'Incomplete'):
                translate_direct((1234, 'test token'), source)

    def test_cancellable_draft_collects_streaming_content_without_changing_the_request(self):
        connection = MagicMock()
        payload = io.BytesIO(
            b'data: {"choices":[{"delta":{"role":"assistant"},"finish_reason":null}]}\n\n'
            + ('data: ' + json.dumps({'choices': [{'delta': {'content': '不要'}, 'finish_reason': None}]}) + '\n\n').encode()
            + ('data: ' + json.dumps({'choices': [{'delta': {'content': '寄出'}, 'finish_reason': None}]}) + '\n\n').encode()
            + b'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
        payload.status = 200
        connection.getresponse.return_value = payload
        with patch('hy_mt.http.client.HTTPConnection', return_value=connection):
            self.assertEqual(translate_draft((1234, 'token'), 'Do not send it.', DraftCancellation()), '不要寄出')
        request = json.loads(connection.request.call_args.args[2])
        self.assertTrue(request['stream'])
        self.assertEqual(request['messages'][-1]['content'], 'Do not send it.')

    def test_cancel_shuts_down_the_active_draft_socket(self):
        connection = MagicMock()
        cancellation = DraftCancellation()

        def response():
            cancellation.cancel()
            raise OSError('socket shut down')

        connection.getresponse.side_effect = response
        with patch('hy_mt.http.client.HTTPConnection', return_value=connection):
            with self.assertRaises(TranslationCancelled):
                translate_draft((1234, 'token'), 'Do not send it.', cancellation)
        connection.sock.shutdown.assert_called_once_with(socket.SHUT_RDWR)

    def test_slot_probe_requires_the_slot_to_be_idle(self):
        connection = MagicMock()
        busy = io.BytesIO()
        busy.status = 503
        running = io.BytesIO(b'[{"id":0,"is_processing":true}]')
        running.status = 200
        idle = io.BytesIO(b'[{"id":0,"is_processing":false}]')
        idle.status = 200
        connection.getresponse.side_effect = [busy, running, idle]
        with patch('hy_mt.http.client.HTTPConnection', return_value=connection):
            self.assertTrue(wait_for_idle((1234, 'token')))
        connection.request.assert_called_with(
            'GET', '/slots?fail_on_no_slot=1', headers={'Authorization': 'Bearer token'})
