import hashlib
import json
import shutil
import stat
import sys
import tempfile
from http.client import HTTPException
from pathlib import Path
from urllib.request import Request, urlopen
from zipfile import ZipFile

PROGRESS_PREFIX = 'AUTOTRANSLATE_PROGRESS '
# argos-net.com answers 403 to urllib's default Python-urllib User-Agent.
USER_AGENT = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AutoTranslate/0.1'
MAX_MODEL_SIZE = 1024 * 1024 * 1024
MAX_GGUF_SIZE = 3 * MAX_MODEL_SIZE
MANIFEST = Path(__file__).with_name('model-sources.json')
MODEL_GROUPS = ('recognition', 'vad', 'smartTurn', 'runtime', 'gpuRuntime', 'liveTranslation', 'finalTranslation')


def checksum(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def read_manifest():
    return json.loads(MANIFEST.read_text(encoding='utf-8'))


def extract_package(archive, staging, route):
    with ZipFile(archive) as package:
        members = package.infolist()
        roots = set()
        if sum(info.file_size for info in members) > MAX_MODEL_SIZE:
            raise ValueError('Argos archive exceeds the unpacked size limit')
        for info in members:
            name = info.filename.rstrip('/')
            parts = name.split('/')
            kind = stat.S_IFMT(info.external_attr >> 16)
            if not name or '\\' in name or ':' in name or any(part in ('', '.', '..') for part in parts):
                raise ValueError('Unsafe path in Argos archive')
            if kind not in (0, stat.S_IFREG, stat.S_IFDIR):
                raise ValueError('Unsupported entry in Argos archive')
            roots.add(parts[0])
        if len(roots) != 1:
            raise ValueError('Expected one package directory in Argos archive')
        package.extractall(staging)

    extracted = staging / roots.pop()
    metadata = json.loads((extracted / 'metadata.json').read_text(encoding='utf-8'))
    if [metadata.get('from_code'), metadata.get('to_code')] != route or not has_package_files(extracted):
        raise ValueError('Argos archive does not contain the expected translation model and tokenizer')
    return extracted


def has_package_files(directory):
    return (directory / 'model/model.bin').is_file() and (
        (directory / 'sentencepiece.model').is_file() or (directory / 'bpe.model').is_file()
    )


def report_progress(file_name, downloaded, total):
    print(PROGRESS_PREFIX + json.dumps({'file': file_name, 'downloaded': downloaded, 'total': total}),
          file=sys.stderr, flush=True)


def download_model(url, candidate, limit, progress=None):
    # Mirror callers pass their own Request; plain URLs get the browser-like agent.
    if isinstance(url, str):
        url = Request(url, headers={'User-Agent': USER_AGENT})
    with urlopen(url, timeout=30) as response, candidate.open('wb') as output:
        # BytesIO stand-ins used by tests may not expose response headers.
        total = int(getattr(response, 'headers', {}).get('Content-Length') or 0)
        downloaded = 0
        while chunk := response.read(1024 * 1024):
            if output.tell() + len(chunk) > limit:
                raise ValueError(f'Model download exceeds size limit: {candidate.name}')
            output.write(chunk)
            downloaded += len(chunk)
            if progress:
                progress(downloaded, total)
        if progress:
            progress(downloaded, total)


def prepare_candidate(entry, candidate, source_directory):
    file_name = entry['file']
    # The shared translation GGUF also exceeds the limit for Argos archives.
    limit = MAX_GGUF_SIZE if entry.get('tier') or entry.get('role') == 'translation' else MAX_MODEL_SIZE
    if source_directory is not None:
        source = source_directory / file_name
        if source.stat().st_size > limit:
            raise ValueError(f'Model import exceeds size limit: {file_name}')
        shutil.copyfile(source, candidate)
    else:
        last_report = [-1]

        def progress(downloaded, total):
            # One line per percent (or per 16 MiB without a length) keeps the pipe quiet.
            step = downloaded * 100 // total if total else downloaded // (16 * 1024 * 1024)
            if step == last_report[0]:
                return
            last_report[0] = step
            report_progress(file_name, downloaded, total)

        try:
            download_model(entry['url'], candidate, limit, progress)
        except (OSError, HTTPException):
            fallback = entry.get('mirror')
            if not fallback:
                raise
            # Use the same pinned digest for the mirror even when the primary is unreachable.
            if entry.get('runtime'):
                fallback = Request(fallback, headers={'Accept': 'application/octet-stream'})
            download_model(fallback, candidate, limit, progress)
    if checksum(candidate) != entry['sha256']:
        raise ValueError(f'SHA-256 does not match the release manifest: {file_name}')


def model_group(entry):
    if 'tier' in entry:
        return 'recognition'
    if 'runtime' in entry:
        return {'cpu': 'runtime', 'gpu': 'gpuRuntime'}[entry['runtime']]
    if 'route' in entry:
        return 'liveTranslation'
    if entry.get('role') == 'translation':
        return 'finalTranslation'
    if entry.get('role') == 'turn':
        return 'smartTurn'
    return 'vad'


def selected_entries(manifest, asr_model):
    recognizers = {entry['tier'] for entry in manifest if 'tier' in entry}
    if recognizers and asr_model not in recognizers:
        raise ValueError('Unknown speech recognition model')
    return [entry for entry in manifest if entry.get('tier', asr_model) == asr_model]


def installed_path(destination, entry):
    if route := entry.get('route'):
        return destination / ('argos/translate-' + '_'.join(route))
    return destination / entry['file']


def has_verified_package(path, sha256):
    try:
        marker = path / '.autotranslate-sha256'
        return (has_package_files(path) and marker.read_text(encoding='ascii').strip() == sha256)
    except (OSError, UnicodeError):
        return False


def is_present(destination, entry):
    path = installed_path(destination, entry)
    if 'route' in entry:
        return has_verified_package(path, entry['sha256'])
    try:
        info = path.stat()
        # Inventory stays quick for multi-GB weights. Installation and inference still verify digests.
        return stat.S_ISREG(info.st_mode) and info.st_size > 0
    except OSError:
        return False


def model_status(destination, asr_model='low', manifest=None):
    entries = selected_entries(read_manifest() if manifest is None else manifest, asr_model)
    result = []
    for group in MODEL_GROUPS:
        matches = [entry for entry in entries if model_group(entry) == group]
        installed = sum(is_present(destination, entry) for entry in matches)
        total = len(matches)
        result.append({'id': group, 'installed': installed, 'total': total, 'ready': total > 0 and installed == total})
    return result


def install_models(destination, source_directory=None, manifest=None, *, asr_model=None, group=None, repair=False):
    if manifest is None:
        manifest = read_manifest()
    if asr_model is None:
        asr_model = 'low'
    if group is not None and group not in MODEL_GROUPS:
        raise ValueError('Unknown model group')
    entries = selected_entries(manifest, asr_model)
    destination.mkdir(parents=True, exist_ok=True)
    # Install everything needed for offline CPU recognition before the optional Vulkan backend.
    for entry in sorted(entries, key=lambda item: item.get('runtime') == 'gpu'):
        if group is not None and model_group(entry) != group:
            continue
        file_name, expected = entry['file'], entry['sha256']
        route = entry.get('route')
        installed = installed_path(destination, entry)
        if route:
            # The archive marker cannot attest to the current extracted files.
            if not repair and has_verified_package(installed, expected):
                continue
        elif installed.is_file() and checksum(installed) == expected:
            continue

        with tempfile.TemporaryDirectory(prefix='.model-', dir=destination) as directory:
            staging = Path(directory)
            candidate = staging / file_name
            print(f'Preparing {file_name}', file=sys.stderr, flush=True)
            try:
                prepare_candidate(entry, candidate, source_directory)
            except (OSError, ValueError, HTTPException):
                # A targeted GPU install must report failures to its own download row.
                if group is not None or entry.get('runtime') != 'gpu':
                    raise
                print('Vulkan runtime unavailable. CPU recognition files are ready.', file=sys.stderr, flush=True)
                continue

            if not route:
                candidate.replace(installed)
                continue
            extracted = extract_package(candidate, staging, route)
            (extracted / '.autotranslate-sha256').write_text(expected, encoding='ascii')
            installed.parent.mkdir(exist_ok=True)
            # Keep the old model usable if a replacement cannot be moved into place.
            backup = staging / '.previous'
            if installed.exists():
                installed.rename(backup)
            try:
                extracted.rename(installed)
            except OSError:
                if backup.exists():
                    backup.rename(installed)
                raise
