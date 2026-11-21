import hashlib
import json
import shutil
import stat
import sys
import tempfile
from pathlib import Path
from urllib.request import urlopen
from zipfile import ZipFile


MAX_MODEL_SIZE = 1024 * 1024 * 1024
MANIFEST = Path(__file__).with_name('model-sources.json')


def checksum(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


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


def download_model(url, candidate):
    with urlopen(url, timeout=30) as response, candidate.open('wb') as output:
        while chunk := response.read(1024 * 1024):
            if output.tell() + len(chunk) > MAX_MODEL_SIZE:
                raise ValueError(f'Model download exceeds size limit: {candidate.name}')
            output.write(chunk)


def install_models(destination, source_directory=None, manifest=None, *, asr_model=None):
    if manifest is None:
        manifest = json.loads(MANIFEST.read_text(encoding='utf-8'))
    if asr_model is None:
        asr_model = 'ggml-base.bin'
    recognizers = {entry['file'] for entry in manifest if entry.get('asr')}
    if recognizers and asr_model not in recognizers:
        raise ValueError('Unknown speech recognition model')
    destination.mkdir(parents=True, exist_ok=True)
    for entry in manifest:
        file_name, expected = entry['file'], entry['sha256']
        # Keep other installed presets untouched and share VAD and Argos across all presets.
        if entry.get('asr') and file_name != asr_model:
            continue
        route = entry.get('route')
        installed = destination / ('argos/translate-' + '_'.join(route) if route else file_name)
        marker = installed / '.autotranslate-sha256'
        if route:
            if marker.is_file() and marker.read_text(encoding='ascii').strip() == expected and has_package_files(installed):
                continue
        elif installed.is_file() and checksum(installed) == expected:
            continue

        with tempfile.TemporaryDirectory(prefix='.model-', dir=destination) as directory:
            staging = Path(directory)
            candidate = staging / file_name
            print(f'Preparing {file_name}', file=sys.stderr, flush=True)
            if source_directory is not None:
                shutil.copyfile(source_directory / file_name, candidate)
            else:
                try:
                    download_model(entry['url'], candidate)
                except OSError:
                    if not entry.get('mirror'):
                        raise
                    # Use the same pinned digest for the mirror even when the primary is unreachable.
                    download_model(entry['mirror'], candidate)
            if checksum(candidate) != expected:
                raise ValueError(f'SHA-256 does not match the release manifest: {file_name}')

            if not route:
                candidate.replace(installed)
                continue
            extracted = extract_package(candidate, staging, route)
            (extracted / marker.name).write_text(expected, encoding='ascii')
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
