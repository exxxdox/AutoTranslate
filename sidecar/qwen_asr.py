import base64
import contextlib
import ctypes
import http.client
import json
import os
import re
import secrets
import shutil
import socket
import stat
import subprocess
import tempfile
import threading
import time
from ctypes import wintypes
from pathlib import Path
from zipfile import BadZipFile, ZipFile

from models import checksum, read_manifest


LANGUAGES = {
    'chinese': 'zh', 'mandarin': 'zh', 'english': 'en', 'cantonese': 'yue',
    'arabic': 'ar', 'german': 'de', 'french': 'fr', 'spanish': 'es',
    'portuguese': 'pt', 'indonesian': 'id', 'italian': 'it', 'korean': 'ko',
    'russian': 'ru', 'thai': 'th', 'vietnamese': 'vi', 'japanese': 'ja',
    'turkish': 'tr', 'hindi': 'hi', 'malay': 'ms', 'dutch': 'nl',
    'swedish': 'sv', 'danish': 'da', 'finnish': 'fi', 'polish': 'pl',
    'czech': 'cs', 'filipino': 'fil', 'persian': 'fa', 'greek': 'el',
    'hungarian': 'hu', 'macedonian': 'mk', 'romanian': 'ro',
}
LANGUAGE_TAG = '<asr_text>'
# A 15 s mono WAV is about 640 KiB of base64, so the old 10 s envelope is too small.
MAX_REQUEST = 1_500_000
MAX_RUNTIME_SIZE = 160 * 1024 * 1024
CONTEXT_TOKENS = 2048
# Leave room for the audio prompt even with the larger retry budget.
COMPLETION_BUDGETS = (192, 384)
HTTP_TIMEOUT_SECONDS = 30
# Leave time for the worker to frame its reply before Rust's 35 s receive deadline.
RETRY_DEADLINE_SECONDS = 32


class TruncatedTranscript(ValueError):
    pass


def language_code(prefix):
    name = prefix.partition(LANGUAGE_TAG)[0].strip().casefold().removeprefix('language ').strip()
    return LANGUAGES.get(name)


def transcription_updates(events):
    prefix = ''
    reasoning = ''
    language = None
    text = ''
    parsing_prefix = True
    last = None
    for line in events:
        if isinstance(line, bytes):
            line = line.decode('utf-8')
        if not line.startswith('data: '):
            continue
        data = line[6:].strip()
        if data == '[DONE]':
            yield language, text.strip(), True
            return
        event = json.loads(data)
        if event.get('error'):
            raise ValueError('Speech recognition failed')
        choices = event.get('choices')
        if not choices:
            continue
        choice = choices[0]
        if choice.get('finish_reason') == 'length':
            raise TruncatedTranscript('Qwen reached its completion limit')
        delta = choice.get('delta') or {}
        piece = delta.get('content') or ''
        reasoning += delta.get('reasoning_content') or ''
        if parsing_prefix:
            if not piece:
                continue
            if reasoning:
                language = language_code(reasoning)
                parsing_prefix = False
            else:
                prefix += piece
                if LANGUAGE_TAG in prefix:
                    header, piece = prefix.split(LANGUAGE_TAG, 1)
                    language = language_code(header)
                    parsing_prefix = False
                elif len(prefix) > 128:
                    raise ValueError('Missing Qwen speech prefix')
                else:
                    continue
        text += piece
        snapshot = language, text.strip()
        if snapshot[1] and snapshot != last:
            last = snapshot
            yield *snapshot, False
    raise ValueError('Incomplete Qwen stream')


def extract_runtime(archive, destination, expected):
    # Verify a private copy so the selected model folder can never substitute
    # an executable or DLL after the release digest has been checked.
    verified = destination / 'archive.zip'
    if archive.stat().st_size > MAX_RUNTIME_SIZE:
        raise ValueError('Qwen runtime archive is too large')
    shutil.copyfile(archive, verified)
    if checksum(verified) != expected:
        raise ValueError('Qwen runtime archive failed SHA-256 verification')
    with ZipFile(verified) as package:
        members = package.infolist()
        if sum(info.file_size for info in members) > MAX_RUNTIME_SIZE:
            raise ValueError('Qwen runtime exceeds unpacked size limit')
        server = None
        for info in members:
            parts = info.filename.rstrip('/').split('/')
            kind = stat.S_IFMT(info.external_attr >> 16)
            if (any(part in ('.', '..') or not re.fullmatch(r'[a-zA-Z0-9_.-]+', part) for part in parts)
                    or kind not in (0, stat.S_IFREG, stat.S_IFDIR)):
                raise ValueError('Unsafe path in Qwen runtime archive')
            name = parts[-1].casefold()
            if info.is_dir() or not (name == 'llama-server.exe' or name.endswith('.dll')):
                continue
            path = destination.joinpath(*parts)
            path.parent.mkdir(parents=True, exist_ok=True)
            with package.open(info) as source, path.open('xb') as output:
                shutil.copyfileobj(source, output)
            if name == 'llama-server.exe':
                if server is not None:
                    raise ValueError('Multiple Qwen executables in runtime archive')
                server = path
        if server is None:
            raise ValueError('Missing Qwen executable in runtime archive')
    return server


@contextlib.contextmanager
def runtime_directory():
    directory = Path(tempfile.mkdtemp(prefix='autotranslate-qwen-'))
    try:
        yield directory
    finally:
        # VS runtime DLLs can still be briefly locked after the child exits.
        for attempt in range(5):
            try:
                shutil.rmtree(directory)
                break
            except FileNotFoundError:
                break
            except PermissionError:
                time.sleep(0.05 * 2 ** attempt)


class BasicJobLimits(ctypes.Structure):
    _fields_ = [
        ('per_process_time', ctypes.c_int64), ('per_job_time', ctypes.c_int64),
        ('flags', wintypes.DWORD), ('min_working_set', ctypes.c_size_t),
        ('max_working_set', ctypes.c_size_t), ('active_processes', wintypes.DWORD),
        ('affinity', ctypes.c_size_t), ('priority', wintypes.DWORD),
        ('scheduling', wintypes.DWORD),
    ]


class JobLimits(ctypes.Structure):
    _fields_ = [
        ('basic', BasicJobLimits), ('io', ctypes.c_uint64 * 6),
        ('process_memory', ctypes.c_size_t), ('job_memory', ctypes.c_size_t),
        ('peak_process_memory', ctypes.c_size_t), ('peak_job_memory', ctypes.c_size_t),
    ]


@contextlib.contextmanager
def stop_server_on_worker_exit(process):
    # A kill-on-close Windows Job also handles a forcibly stopped parent worker.
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.CreateJobObjectW.argtypes = [wintypes.LPVOID, wintypes.LPCWSTR]
    kernel.CreateJobObjectW.restype = wintypes.HANDLE
    kernel.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD]
    kernel.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    job = kernel.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        limits = JobLimits()
        limits.basic.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not kernel.SetInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
            raise ctypes.WinError(ctypes.get_last_error())
        if not kernel.AssignProcessToJobObject(job, int(process._handle)):
            raise ctypes.WinError(ctypes.get_last_error())
        yield
    finally:
        kernel.CloseHandle(job)


def local_port():
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        return listener.getsockname()[1]


def wait_for_server(process, port, token):
    deadline = time.monotonic() + 30
    while process.poll() is None and time.monotonic() < deadline:
        try:
            with contextlib.closing(http.client.HTTPConnection('127.0.0.1', port, timeout=0.5)) as connection:
                connection.request('GET', '/v1/models', headers={'Authorization': 'Bearer ' + token})
                if connection.getresponse().status == 200:
                    return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.1)
    raise OSError('Qwen backend could not be initialized')


def check_offload(stderr, offloaded):
    with stderr:
        for line in stderr:
            if re.search(rb'\boffloaded [1-9]\d*/\d+ layers to GPU\b', line):
                offloaded.set()


@contextlib.contextmanager
def start_server(executable, weights, projector=None, *, backend):
    port = local_port()
    token = secrets.token_urlsafe(24)
    # The request is private to this process and shared with no remote host.
    thread_count = str(max(1, min(8, os.cpu_count() or 4)))
    args = [str(executable), '-m', str(weights), '--host', '127.0.0.1',
            '--port', str(port), '--api-key', token, '-np', '1', '-c', str(CONTEXT_TOKENS), '-t', thread_count,
            '--offline', '--no-ui', '--device', 'Vulkan0' if backend == 'gpu' else 'none',
            '-ngl', '99' if backend == 'gpu' else '0']
    if projector is not None:
        args.extend(['--mmproj', str(projector)])
    if backend == 'gpu':
        args.extend(['--log-verbosity', '4'])
        # Short audio windows encode faster on the CPU on the reference RTX 3070 Ti.
        if projector is not None:
            args.append('--no-mmproj-offload')
    process = subprocess.Popen(args, cwd=executable.parent, stdin=subprocess.DEVNULL,
                               stdout=subprocess.DEVNULL,
                               stderr=subprocess.PIPE if backend == 'gpu' else subprocess.DEVNULL,
                               creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        with stop_server_on_worker_exit(process):
            # A ready HTTP endpoint alone does not establish that layers are on the GPU.
            offloaded = threading.Event()
            if process.stderr is not None:
                threading.Thread(target=check_offload, args=(process.stderr, offloaded), daemon=True).start()
            wait_for_server(process, port, token)
            if backend == 'gpu' and not offloaded.wait(1):
                raise OSError('No Qwen layers were offloaded to Vulkan')
            yield port, token
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()


def retry_events(response, socket, deadline):
    # HTTP socket timeouts reset on each read. Bound an active retry as well as a stalled one.
    for line in response:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError('Qwen retry deadline elapsed')
        if socket is not None:
            socket.settimeout(remaining)
        yield line


def transcribe(server, audio):
    port, token = server
    retry_deadline = time.monotonic() + RETRY_DEADLINE_SECONDS
    for attempt, budget in enumerate(COMPLETION_BUDGETS):
        body = json.dumps({
            'stream': True, 'reasoning_format': 'none', 'temperature': 0, 'max_tokens': budget,
            'messages': [{'role': 'user', 'content': [
                {'type': 'input_audio', 'input_audio': {'data': audio, 'format': 'wav'}},
            ]}],
        })
        timeout = min(HTTP_TIMEOUT_SECONDS, retry_deadline - time.monotonic())
        if timeout <= 0:
            raise TruncatedTranscript('Qwen completion limit reached after the retry deadline')
        try:
            with contextlib.closing(http.client.HTTPConnection('127.0.0.1', port, timeout=timeout)) as connection:
                connection.request('POST', '/v1/chat/completions', body, headers={
                    'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json',
                })
                socket = connection.sock
                with connection.getresponse() as response:
                    if response.status != 200:
                        raise OSError('Qwen request failed')
                    lines = response if attempt == 0 else retry_events(response, socket, retry_deadline)
                    for update in transcription_updates(lines):
                        # A restarted stream would overwrite existing drafts with earlier prefixes.
                        if attempt == 0 or update[2]:
                            yield update
            return
        except TruncatedTranscript:
            if budget == COMPLETION_BUDGETS[-1]:
                raise
        except TimeoutError as error:
            if attempt == 0:
                raise
            raise TruncatedTranscript('Qwen retry timed out') from error


def write_frame(outgoing, **frame):
    outgoing.write(json.dumps(frame, ensure_ascii=False) + '\n')
    outgoing.flush()


def serve(incoming, outgoing, recognize):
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
            waveform = base64.b64decode(audio, validate=True)
            if not waveform.startswith(b'RIFF') or waveform[8:12] != b'WAVE':
                raise ValueError('Expected the WAV envelope')
            for language, text, done in recognize(audio):
                write_frame(outgoing, id=request_id, language=language, text=text, done=done)
        except TruncatedTranscript:
            write_frame(outgoing, id=request_id, error='asr_truncated', done=True)
        except (OSError, ValueError, http.client.HTTPException):
            write_frame(outgoing, id=request_id, error='asr_failed', done=True)


def run_worker(root, tier, acceleration, incoming, outgoing):
    manifest = read_manifest()
    root = root.resolve()
    preset = [entry for entry in manifest if entry.get('tier') == tier]
    assets = {entry['role']: root / entry['file'] for entry in preset}
    try:
        verified = set(assets) == {'weights', 'projector'} and all(
            checksum(assets[entry['role']]) == entry['sha256'] for entry in preset)
    except OSError:
        verified = False
    if not verified:
        write_frame(outgoing, id=0, error='asr_model_missing')
        return

    runtimes = {entry['runtime']: entry for entry in manifest if 'runtime' in entry}
    candidates = ('cpu',) if acceleration == 'cpu' else ('gpu', 'cpu')
    warning = None
    found_runtime = False
    for backend in candidates:
        entry = runtimes[backend]
        archive = root / entry['file']
        if not archive.is_file():
            if acceleration == 'gpu':
                warning = 'gpu_unavailable'
            continue
        found_runtime = True
        with contextlib.ExitStack() as scope:
            try:
                directory = scope.enter_context(runtime_directory())
                executable = extract_runtime(archive, directory, entry['sha256'])
                running = scope.enter_context(start_server(executable, backend=backend, **assets))
            except (OSError, ValueError, BadZipFile):
                if backend == 'gpu':
                    warning = 'gpu_fallback'
                continue
            response = {'id': 0, 'backend': backend}
            if warning is not None:
                response['warning'] = warning
            write_frame(outgoing, **response)
            serve(incoming, outgoing, lambda audio: transcribe(running, audio))
            return
    write_frame(outgoing, id=0, error='asr_failed' if found_runtime else 'qwen_runtime_missing')
