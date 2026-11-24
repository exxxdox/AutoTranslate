import json
import tempfile
import unittest
from io import StringIO
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile
from base64 import b64encode

from models import checksum
from qwen_asr import MAX_REQUEST, extract_runtime, runtime_directory, serve, transcription_updates


def events(*deltas):
    return [f'data: {json.dumps({"choices": [{"delta": delta}]})}\n'
            for delta in deltas] + ['data: [DONE]\n']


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
