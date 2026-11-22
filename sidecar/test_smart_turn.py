import base64
import hashlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import numpy as np

from smart_turn import MAX_SAMPLES, features, model_path, serve
from whisper_features import compute_whisper_log_mel_features


def audio_line(samples, request_id=1):
    audio = base64.b64encode(np.asarray(samples, dtype='<f4').tobytes()).decode('ascii')
    return json.dumps({'id': request_id, 'audio': audio}) + '\n'


class WhisperFeatureTest(unittest.TestCase):
    def test_silence_normalizes_to_the_documented_floor(self):
        result = compute_whisper_log_mel_features(np.zeros(8 * 16_000, dtype=np.float32))
        self.assertEqual(result.shape, (80, 800))
        self.assertEqual(result.dtype, np.float32)
        np.testing.assert_allclose(result, -1.5)

    def test_features_match_the_reference_transform(self):
        time = np.arange(8 * 16_000, dtype=np.float32) / 16_000
        result = features(0.1 * np.sin(2 * np.pi * 440 * time))
        self.assertAlmostEqual(float(result[0, 0]), 1.2090489864349365, places=5)
        self.assertAlmostEqual(float(result[40, 400]), -0.32289308309555054, places=5)
        self.assertAlmostEqual(float(result[79, 799]), -0.33602121472358704, places=5)


class SmartTurnWorkerTest(unittest.TestCase):
    def test_valid_request_returns_the_probability(self):
        seen = []

        def score(samples):
            seen.append(samples.copy())
            return 0.25

        outgoing = io.StringIO()
        serve(io.StringIO(audio_line([0.0, 0.5])), outgoing, score)
        self.assertEqual(json.loads(outgoing.getvalue()), {'id': 1, 'probability': 0.25})
        self.assertEqual(len(seen), 1)

    def test_invalid_requests_do_not_stop_the_worker(self):
        requests = ''.join([
            'garbage\n',
            json.dumps({'id': 0, 'audio': 'AAAA'}) + '\n',
            json.dumps({'id': 2, 'audio': 'not base64'}) + '\n',
            json.dumps({'id': 3, 'audio': base64.b64encode(b'\x00\x00').decode()}) + '\n',
            audio_line([float('nan')], request_id=4),
            audio_line([0.0] * (MAX_SAMPLES + 1), request_id=5),
            audio_line([0.0], request_id=6),
        ])
        outgoing = io.StringIO()

        def score(_):
            raise ValueError('model failed')

        serve(io.StringIO(requests), outgoing, score)
        replies = list(map(json.loads, outgoing.getvalue().splitlines()))
        self.assertEqual([reply['id'] for reply in replies], [None, 0, 2, 3, 4, 5, 6])
        self.assertTrue(all('error' in reply for reply in replies))

    def test_probability_is_clamped_to_the_contract(self):
        outgoing = io.StringIO()
        serve(io.StringIO(audio_line([0.0])), outgoing, lambda _: 1.5)
        self.assertEqual(json.loads(outgoing.getvalue())['probability'], 1.0)

    def test_model_path_requires_the_turn_role_and_matching_digest(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            model = root / 'smart-turn.onnx'
            model.write_bytes(b'weights')
            entry = {'file': model.name, 'role': 'turn',
                     'sha256': hashlib.sha256(model.read_bytes()).hexdigest()}
            with patch('smart_turn.read_manifest', return_value=[entry]):
                self.assertEqual(model_path(root), model)
                model.write_bytes(b'corrupt')
                self.assertIsNone(model_path(root))
            with patch('smart_turn.read_manifest', return_value=[{**entry, 'role': 'other'}]):
                self.assertIsNone(model_path(root))


if __name__ == '__main__':
    unittest.main()
