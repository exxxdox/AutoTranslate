import base64
import json

import numpy as np

from models import checksum, read_manifest
from whisper_features import compute_whisper_log_mel_features

RATE = 16_000
WINDOW = 8 * RATE
# The Rust pipeline sends at most eight seconds; the cap bounds a malformed request.
MAX_SAMPLES = 15 * RATE
MAX_REQUEST = 2_000_000


def features(samples):
    x = np.asarray(samples, dtype=np.float32)
    if x.ndim != 1:
        raise ValueError('Expected mono audio')
    if x.size > WINDOW:
        x = x[-WINDOW:]
    x = np.pad(x, (WINDOW - x.size, 0))
    return compute_whisper_log_mel_features(x, do_normalize=True)


def endpoint(session, samples):
    result = session.run(None, {'input_features': features(samples)[None]})[0]
    return float(result.item())


def write_frame(outgoing, **frame):
    outgoing.write(json.dumps(frame, ensure_ascii=False) + '\n')
    outgoing.flush()


def serve(incoming, outgoing, score):
    while line := incoming.readline(MAX_REQUEST + 1):
        if not line.endswith('\n') or len(line) > MAX_REQUEST:
            break
        request_id = None
        try:
            request = json.loads(line)
            if not isinstance(request, dict):
                raise ValueError('Invalid request')
            request_id = request.get('id')
            if type(request_id) is not int or request_id <= 0:
                raise ValueError('Invalid request ID')
            audio = request.get('audio')
            if not isinstance(audio, str):
                raise ValueError('Invalid audio')
            raw = base64.b64decode(audio, validate=True)
            if len(raw) % 4 or len(raw) // 4 > MAX_SAMPLES:
                raise ValueError('Invalid audio length')
            samples = np.frombuffer(raw, dtype='<f4')
            if not np.isfinite(samples).all():
                raise ValueError('Invalid audio samples')
            probability = float(score(samples))
            if not np.isfinite(probability):
                raise ValueError('Invalid probability')
            write_frame(outgoing, id=request_id, probability=min(1.0, max(0.0, probability)))
        except Exception:
            # Inference failures must not kill the worker; the parent falls back on the error frame.
            write_frame(outgoing, id=request_id, error='smart_turn_failed')


def model_path(root):
    entries = [entry for entry in read_manifest() if entry.get('role') == 'turn']
    if len(entries) != 1:
        return None
    entry = entries[0]
    path = root / entry['file']
    try:
        return path if path.is_file() and checksum(path) == entry['sha256'] else None
    except OSError:
        return None


def load_session(path):
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = options.inter_op_num_threads = 1
    return ort.InferenceSession(str(path), options, providers=['CPUExecutionProvider'])


def run_worker(root, incoming, outgoing):
    path = model_path(root)
    if path is None:
        write_frame(outgoing, id=0, error='smart_turn_missing')
        return
    try:
        session = load_session(path)
    except Exception:
        write_frame(outgoing, id=0, error='smart_turn_missing')
        return
    write_frame(outgoing, id=0, ready=True)
    serve(incoming, outgoing, lambda samples: endpoint(session, samples))
