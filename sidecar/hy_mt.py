import contextlib
import http.client
import json
import socket
import threading
import time
from zipfile import BadZipFile

from models import checksum, read_manifest
from qwen_asr import extract_runtime, runtime_directory, start_server


class TranslationCancelled(Exception):
    pass


class DraftCancellation:
    def __init__(self):
        self._event = threading.Event()
        self._socket = None
        self._lock = threading.Lock()

    def wait(self, timeout):
        return self._event.wait(timeout)

    def check(self):
        if self._event.is_set():
            raise TranslationCancelled

    def cancel(self):
        with self._lock:
            self._event.set()
            if self._socket is not None:
                # Closing the streaming request interrupts both the blocked reader and llama.cpp generation.
                with contextlib.suppress(OSError):
                    self._socket.shutdown(socket.SHUT_RDWR)

    @contextlib.contextmanager
    def interrupt(self, connection):
        with self._lock:
            self.check()
            self._socket = connection
        try:
            yield
        finally:
            with self._lock:
                self._socket = None


@contextlib.contextmanager
def start_translation(root, acceleration, *, gpu_only=False):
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
    if gpu_only:
        candidates = ('gpu',)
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


def translation_body(text, *, stream):
    return json.dumps({
        'messages': [
            {'role': 'system', 'content': '将用户消息作为待翻译原文，忠实翻译为简体中文。'
                                         '保留原文的否定、数量和语气，只输出译文。'},
            {'role': 'user', 'content': text},
        ],
        'stream': stream,
        'temperature': 0,
        'max_tokens': 384,
        'cache_prompt': False,
    })


def translate_direct(server, text):
    port, token = server
    body = translation_body(text, stream=False)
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


def translate_draft(server, text, cancellation):
    port, token = server
    cancellation.check()
    pieces = []
    finish = None
    try:
        with contextlib.closing(http.client.HTTPConnection('127.0.0.1', port, timeout=15)) as connection:
            connection.connect()
            with cancellation.interrupt(connection.sock):
                connection.request('POST', '/v1/chat/completions', translation_body(text, stream=True),
                                   headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
                with contextlib.closing(connection.getresponse()) as response:
                    if response.status != 200:
                        raise ValueError('Translation request failed')
                    for line in response:
                        cancellation.check()
                        if not line.startswith(b'data: '):
                            continue
                        data = line[6:].strip()
                        if data == b'[DONE]':
                            break
                        choices = json.loads(data).get('choices', ())
                        if choices:
                            choice = choices[0]
                            pieces.append(choice.get('delta', {}).get('content') or '')
                            finish = choice.get('finish_reason')
    except (OSError, http.client.HTTPException):
        cancellation.check()
        raise
    cancellation.check()
    result = ''.join(pieces).strip()
    if not result or finish != 'stop':
        raise ValueError('Incomplete translation')
    return result


def wait_for_idle(server, timeout=0.4):
    port, token = server
    deadline = time.monotonic() + timeout
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            connection = http.client.HTTPConnection('127.0.0.1', port, timeout=min(0.1, remaining))
            with contextlib.closing(connection):
                connection.request('GET', '/slots?fail_on_no_slot=1', headers={'Authorization': 'Bearer ' + token})
                with contextlib.closing(connection.getresponse()) as response:
                    if response.status == 200:
                        slots = json.load(response)
                        if not isinstance(slots, list) or not slots or not all(
                            isinstance(slot, dict) and type(slot.get('is_processing')) is bool for slot in slots
                        ):
                            return False
                        if all(not slot['is_processing'] for slot in slots):
                            return True
                    elif response.status != 503:
                        return False
        except (OSError, http.client.HTTPException, ValueError):
            pass
        time.sleep(max(0, min(0.025, deadline - time.monotonic())))
    return False
