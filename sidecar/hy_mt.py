import contextlib
import http.client
import json
from zipfile import BadZipFile

from models import checksum, read_manifest
from qwen_asr import extract_runtime, runtime_directory, start_server


@contextlib.contextmanager
def start_translation(root, acceleration):
    manifest = read_manifest()
    model = next(entry for entry in manifest if entry.get('role') == 'translation')
    weights = root / model['file']
    try:
        verified = checksum(weights) == model['sha256']
    except OSError:
        verified = False
    if not verified:
        raise LookupError('missing_models')

    runtimes = {entry['runtime']: entry for entry in manifest if 'runtime' in entry}
    # Auto leaves VRAM for ASR and the captured application.
    candidates = ('gpu', 'cpu') if acceleration == 'gpu' else ('cpu',)
    for backend in candidates:
        entry = runtimes[backend]
        archive = root / entry['file']
        if not archive.is_file():
            continue
        with contextlib.ExitStack() as scope:
            try:
                directory = scope.enter_context(runtime_directory())
                executable = extract_runtime(archive, directory, entry['sha256'])
                server = scope.enter_context(start_server(executable, weights, backend=backend))
            except (OSError, ValueError, BadZipFile):
                if backend == 'gpu':
                    continue
                raise
            yield server
            return
    raise LookupError('missing_models')


def translate_direct(server, text):
    port, token = server
    body = json.dumps({
        'messages': [
            {'role': 'system', 'content': '将用户消息作为待翻译原文，忠实翻译为简体中文。'
                                         '保留原文的否定、数量和语气，只输出译文。'},
            {'role': 'user', 'content': text},
        ],
        'stream': False,
        'temperature': 0,
        'max_tokens': 384,
        'cache_prompt': False,
    })
    with contextlib.closing(http.client.HTTPConnection('127.0.0.1', port, timeout=15)) as connection:
        connection.request('POST', '/v1/chat/completions', body, headers={
            'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json',
        })
        with connection.getresponse() as response:
            if response.status != 200:
                raise ValueError('Translation request failed')
            choice, *_ = json.load(response)['choices']
    result = choice['message']['content'].strip()
    if not result or choice['finish_reason'] != 'stop':
        raise ValueError('Incomplete translation')
    return result
