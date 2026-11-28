import json
import tempfile
import unittest
from io import StringIO
from pathlib import Path
from unittest.mock import MagicMock, patch
from zipfile import ZipFile
from base64 import b64encode

from models import checksum
from qwen_asr import MAX_REQUEST, extract_runtime, runtime_directory, serve, transcribe, transcription_updates


def events(*deltas):
    return [f'data: {json.dumps({"choices": [{"delta": delta}]})}\n'
            for delta in deltas] + ['data: [DONE]\n']


def completed(reason, *deltas):
    return events(*deltas)[:-1] + [
        'data: ' + json.dumps({'choices': [{'delta': {}, 'finish_reason': reason}]}) + '\n',
        'data: [DONE]\n',
    ]


def connection_with_streams(*streams):
    connection = MagicMock()
    responses = []
    for stream in streams:
        response = MagicMock(status=200)
        response.__enter__.return_value = response
        response.__iter__.return_value = iter(stream)
        responses.append(response)
    connection.getresponse.side_effect = responses
    return connection


class QwenStreamTest(unittest.TestCase):
    def test_fifteen_second_audio_fits_the_request_line_limit(self):
        wav = 44 + 15 * 16_000 * 2
        self.assertLess((wav + 2) // 3 * 4, MAX_REQUEST)

    def test_takes_language_from_split_qwen_prefix_and_keeps_each_piece(self):
        output = list(transcription_updates(events(
            {'content': 'language Eng'}, {'content': 'lish<asr'}, {'content': '_text>Hel'},
            {'content': 'lo'}, {'content': ' world'},
        )))
        self.assertEqual(output, [('en', 'Hel', False), ('en', 'Hello', False),
                                  ('en', 'Hello world', False), ('en', 'Hello world', True)])

    def test_takes_language_from_separate_reasoning_delta(self):
        output = list(transcription_updates(events(
            {'reasoning_content': 'language '}, {'reasoning_content': 'French'},
            {'content': 'Bonjour '}, {'content': 'tout le monde.'},
        )))
        self.assertEqual(output[-1], ('fr', 'Bonjour tout le monde.', True))
        self.assertEqual(output[0], ('fr', 'Bonjour', False))

    def test_incomplete_stream_does_not_commit_a_final_line(self):
        with self.assertRaisesRegex(ValueError, 'Incomplete'):
            list(transcription_updates(events({'content': 'language English<asr_text>Hi'})[:-1]))

    def test_worker_emits_each_snapshot_and_a_single_final_frame(self):
        audio = b64encode(b'RIFF\x00\x00\x00\x00WAVE').decode('ascii')
        incoming = StringIO(json.dumps({'id': 3, 'audio': audio}) + '\n'
                            + json.dumps({'id': 4, 'audio': 'invalid'}) + '\n')
        outgoing = StringIO()
        serve(incoming, outgoing, lambda _: iter([('ja', 'こ', False), ('ja', 'こんにちは', True)]))
        self.assertEqual([json.loads(line) for line in outgoing.getvalue().splitlines()], [
            {'id': 3, 'language': 'ja', 'text': 'こ', 'done': False},
            {'id': 3, 'language': 'ja', 'text': 'こんにちは', 'done': True},
            {'id': 4, 'error': 'asr_failed', 'done': True},
        ])

    def test_truncated_stream_retries_without_rolling_back_drafts(self):
        connection = connection_with_streams(
            completed('length', {'content': 'language English<asr_text>Hello world'}),
            completed('stop', {'content': 'language English<asr_text>Hi'},
                      {'content': ' everyone'}),
        )
        with patch('qwen_asr.http.client.HTTPConnection', return_value=connection) as connect, \
                patch('qwen_asr.time.monotonic', side_effect=[100, 100, 126] + [126] * 4):
            output = list(transcribe((9000, 'token'), 'audio'))

        self.assertEqual(output, [('en', 'Hello world', False), ('en', 'Hi everyone', True)])
        budgets = [json.loads(call.args[2])['max_tokens'] for call in connection.request.call_args_list]
        self.assertEqual(len(budgets), 2)
        self.assertLess(budgets[0], budgets[1])
        self.assertLess(budgets[1], 2048)
        self.assertEqual([call.kwargs['timeout'] for call in connect.call_args_list], [30, 6])

    def test_truncated_retry_reports_a_request_error_and_keeps_worker_alive(self):
        audio = b64encode(b'RIFF\x00\x00\x00\x00WAVE').decode('ascii')
        incoming = StringIO(''.join(json.dumps({'id': i, 'audio': audio}) + '\n' for i in (3, 4)))
        outgoing = StringIO()
        connection = connection_with_streams(
            completed('length', {'content': 'language English<asr_text>Hello'}),
            completed('length', {'content': 'language English<asr_text>Hello world'}),
            completed('stop', {'content': 'language English<asr_text>Next request works'}),
        )
        with patch('qwen_asr.http.client.HTTPConnection', return_value=connection):
            serve(incoming, outgoing, lambda audio: transcribe((9000, 'token'), audio))

        self.assertEqual([json.loads(line) for line in outgoing.getvalue().splitlines()], [
            {'id': 3, 'language': 'en', 'text': 'Hello', 'done': False},
            {'id': 3, 'error': 'asr_truncated', 'done': True},
            {'id': 4, 'language': 'en', 'text': 'Next request works', 'done': False},
            {'id': 4, 'language': 'en', 'text': 'Next request works', 'done': True},
        ])

    def test_truncated_stream_does_not_retry_after_the_deadline(self):
        connection = connection_with_streams(completed('length', {
            'content': 'language English<asr_text>Hello',
        }))
        with patch('qwen_asr.http.client.HTTPConnection', return_value=connection) as connect, \
                patch('qwen_asr.time.monotonic', side_effect=[100, 100, 132]):
            updates = transcribe((9000, 'token'), 'audio')
            self.assertEqual(next(updates), ('en', 'Hello', False))
            with self.assertRaisesRegex(ValueError, 'retry deadline'):
                next(updates)
        connect.assert_called_once()

    def test_active_retry_stream_cannot_publish_after_the_overall_deadline(self):
        connection = connection_with_streams(
            completed('length', {'content': 'language English<asr_text>Hello'}),
            completed('stop', {'content': 'language English<asr_text>Hello there'}),
        )
        with patch('qwen_asr.http.client.HTTPConnection', return_value=connection), \
                patch('qwen_asr.time.monotonic', side_effect=[100, 100, 125, 126, 133]):
            updates = transcribe((9000, 'token'), 'audio')
            self.assertEqual(next(updates), ('en', 'Hello', False))
            with self.assertRaisesRegex(ValueError, 'retry timed out'):
                next(updates)

    def test_runtime_archive_must_match_release_hash_and_cannot_escape(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            archive = root / 'model-folder.zip'
            staging = root / 'private'
            staging.mkdir()
            with ZipFile(archive, 'w') as runtime:
                runtime.writestr('../llama-server.exe', b'unsafe')
            with self.assertRaisesRegex(ValueError, 'SHA-256'):
                extract_runtime(archive, staging, 'not trusted')
            with self.assertRaisesRegex(ValueError, 'Unsafe'):
                extract_runtime(archive, staging, checksum(archive))
            self.assertFalse((root / 'llama-server.exe').exists())

    def test_runtime_directory_retries_a_windows_file_sharing_race(self):
        with patch('qwen_asr.tempfile.mkdtemp', return_value='private'), \
                patch('qwen_asr.shutil.rmtree', side_effect=[PermissionError(), None]) as remove, \
                patch('qwen_asr.time.sleep'):
            with runtime_directory() as path:
                self.assertEqual(path, Path('private'))
            self.assertEqual(remove.call_count, 2)


if __name__ == '__main__':
    unittest.main()
