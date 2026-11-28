import argparse
import contextlib
import json
import os
import sys
import threading
from pathlib import Path
from http.client import HTTPException
from queue import Queue

from hy_mt import DraftCancellation, TranslationCancelled, start_translation, translate_direct, translate_draft, wait_for_idle
from models import MODEL_GROUPS, install_models, model_status


# Match the app's subtitle allowlist even when older translation packages are installed.
SUPPORTED_LANGUAGES = frozenset({
    'zh', 'yue', 'en', 'ar', 'de', 'fr', 'es', 'pt', 'it', 'ko', 'ru', 'th', 'vi', 'ja',
})
HUB = ('en', 'zh')
MAX_SUBTITLE_LENGTH = 4096


def translate_subtitle(language, text, translate, simplify, *, direct=None):
    if language not in SUPPORTED_LANGUAGES:
        raise LookupError('unsupported_language')
    # Chinese transcripts, including Cantonese, only need traditional-to-simplified conversion.
    if language in ('zh', 'yue'):
        return simplify(text)
    if direct is not None:
        return simplify(direct(text))
    if language != 'en':
        text = translate(text, language, 'en')
    return simplify(translate(text, 'en', 'zh'))


def check_ready(routes):
    # Only the hub is required at startup so a partially downloaded language still translates.
    if HUB not in routes:
        raise LookupError('missing_models')


def serve(incoming, outgoing, translate, check_ready=lambda: None):
    requests = Queue()
    pending = {}
    pending_lock = threading.Lock()

    def receive():
        # A blocked inference must still receive cancellation over the same private pipe.
        try:
            for line in incoming:
                try:
                    request = json.loads(line)
                except ValueError:
                    request = None
                if isinstance(request, dict) and set(request) == {'cancel'}:
                    cancel_id = request['cancel']
                    if type(cancel_id) is int:
                        with pending_lock:
                            if cancel_id in pending:
                                pending[cancel_id].cancel()
                    continue
                request_id = request.get('id') if isinstance(request, dict) else None
                request_id = request_id if type(request_id) is int else None
                cancellation = DraftCancellation()
                if request_id is not None:
                    with pending_lock:
                        pending[request_id] = cancellation
                requests.put((request_id, request, cancellation))
        finally:
            requests.put(None)

    def reply(request_id, **fields):
        outgoing.write(json.dumps({'id': request_id, **fields}, ensure_ascii=False) + '\n')
        outgoing.flush()

    threading.Thread(target=receive, daemon=True).start()
    while (item := requests.get()) is not None:
        request_id, request, cancellation = item

        def progress(route, *, ready=True):
            if ready:
                reply(request_id, state='working', route=route)
            else:
                reply(request_id, state='working', route=route, ready=False)

        try:
            if request_id is None or request_id < 0:
                raise ValueError
            language = request.get('language')
            text = request.get('text')
            final = request.get('final', False)
            if (not isinstance(language, str) or not isinstance(text, str)
                    or len(text) > MAX_SUBTITLE_LENGTH or type(final) is not bool):
                raise ValueError
        except ValueError:
            result = {'error': 'invalid_request'}
        else:
            try:
                cancellation.check()
                if request_id == 0 and language == text == '':
                    check_ready()
                    result = {'text': ''}
                else:
                    result = {'text': translate(language, text, final, progress, cancellation)}
            except TranslationCancelled:
                result = {'cancelled': True}
            except LookupError as error:
                code = error.args[0] if error.args else None
                result = {'error': code if code in ('missing_models', 'unsupported_language') else 'translation_failed'}
            except Exception:
                # Inference exceptions can contain the private text. Keep the response generic.
                result = {'error': 'translation_failed'}
        with pending_lock:
            pending.pop(request_id, None)
            if cancellation.wait(0):
                result = {'cancelled': True}
        reply(request_id, **result)


def make_translator(model_root, acceleration, translate_route, simplify, scope):
    server = None
    backend = None
    gpu_available = acceleration == 'gpu'

    def open_server(preference):
        nonlocal server, backend
        if backend != preference:
            scope.close()
            server = scope.enter_context(start_translation(model_root, preference, gpu_only=preference == 'gpu'))
            backend = preference
        return server

    def retire_gpu():
        nonlocal server, backend, gpu_available
        server = backend = None
        gpu_available = False
        scope.close()

    def translate(language, text, final, progress, cancellation):
        nonlocal server, backend
        if language not in SUPPORTED_LANGUAGES:
            raise LookupError('unsupported_language')
        if language in ('zh', 'yue'):
            progress('passthrough')
            return simplify(text)
        if gpu_available:
            if backend != 'gpu':
                progress('hyMtVulkan', ready=False)
            running_draft = False
            try:
                vulkan = open_server('gpu')
                cancellation.check()
                progress('hyMtVulkan')
                running_draft = not final
                value = translate_direct(vulkan, text) if final else translate_draft(vulkan, text, cancellation)
                return simplify(value)
            except TranslationCancelled:
                # A lost client is not enough: a stalled Vulkan call can still own the only slot.
                if running_draft and not wait_for_idle(vulkan):
                    retire_gpu()
                raise
            except (LookupError, OSError, HTTPException):
                retire_gpu()
                cancellation.check()
            except ValueError:
                # A malformed draft can use Argos while the healthy Vulkan server stays warm.
                if final:
                    raise
        cancellation.check()
        if final:
            progress('hyMt')
            cpu = open_server('cpu')
            try:
                return simplify(translate_direct(cpu, text))
            except (OSError, HTTPException):
                server = backend = None
                scope.close()
                raise
        progress('argos')
        return translate_subtitle(language, text, translate_route, simplify)

    return translate


def main(packages_dir, acceleration):
    packages_dir = Path(packages_dir).resolve()
    runtime_dir = packages_dir.parent / 'argos-runtime'
    # Keep Argos isolated from globally installed packages and settings and force offline inference.
    os.environ.update({
        'XDG_DATA_HOME': str(runtime_dir),
        'XDG_CONFIG_HOME': str(runtime_dir),
        'XDG_CACHE_HOME': str(runtime_dir),
        'ARGOS_PACKAGES_DIR': str(packages_dir),
        'ARGOS_MODEL_PROVIDER': 'OPENNMT',
        'ARGOS_DEVICE_TYPE': 'cpu',
        'ARGOS_CHUNK_TYPE': 'NONE',
        'ARGOS_INTRA_THREADS': '2',
        'ARGOS_DEBUG': '0',
    })
    sys.stdin.reconfigure(encoding='utf-8')
    sys.stdout.reconfigure(encoding='utf-8', newline='\n')
    outgoing = sys.stdout
    # Argos diagnostics must never enter the parent process's JSON stream.
    with contextlib.redirect_stdout(sys.stderr), contextlib.ExitStack() as scope:
        from argostranslate.package import get_installed_packages
        from argostranslate.translate import translate
        from opencc import OpenCC

        simplify = OpenCC('t2s').convert

        def available_routes():
            return {(package.from_code, package.to_code) for package in get_installed_packages()
                    if package.type == 'translate' and (package.package_path / 'model' / 'model.bin').is_file()}

        routes = available_routes()

        def translate_route(text, source, target):
            if (source, target) not in routes:
                raise LookupError('missing_models')
            return translate(text, source, target)

        serve(sys.stdin, outgoing,
              make_translator(packages_dir.parent, acceleration, translate_route, simplify, scope),
              lambda: check_ready(routes) if acceleration != 'gpu' else None)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='AutoTranslate local speech and translation worker')
    parser.add_argument('packages_dir', nargs='?', type=Path)
    parser.add_argument('--prepare-models', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--model-status', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--model-group', choices=MODEL_GROUPS)
    parser.add_argument('--repair', action='store_true', help='reinstall extracted Argos language packs')
    parser.add_argument('--from-directory', metavar='MODEL_ARCHIVES', type=Path)
    parser.add_argument('--qwen-asr', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--smart-turn', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--asr-model', choices=('low', 'medium', 'high'))
    parser.add_argument('--acceleration', choices=('auto', 'cpu', 'gpu'))
    args = parser.parse_args()
    if args.repair and not (args.prepare_models and args.model_group == 'liveTranslation'):
        parser.error('--repair requires --prepare-models and --model-group liveTranslation')
    if args.model_status and not (args.packages_dir or args.prepare_models or args.qwen_asr or args.smart_turn
                                  or args.from_directory or args.acceleration or args.model_group):
        print(json.dumps(model_status(args.model_status, args.asr_model or 'low')))
    elif args.prepare_models and not (args.packages_dir or args.qwen_asr or args.smart_turn
                                      or args.acceleration or args.model_status):
        try:
            install_models(args.prepare_models, args.from_directory, asr_model=args.asr_model,
                           group=args.model_group, repair=args.repair)
        except (OSError, ValueError, HTTPException) as error:
            sys.exit(str(error))
    elif args.qwen_asr and not (args.packages_dir or args.prepare_models or args.smart_turn or args.from_directory
                                or args.model_status or args.model_group):
        from qwen_asr import run_worker

        sys.stdin.reconfigure(encoding='utf-8')
        sys.stdout.reconfigure(encoding='utf-8', newline='\n')
        run_worker(args.qwen_asr, args.asr_model or 'low', args.acceleration or 'auto', sys.stdin, sys.stdout)
    elif args.smart_turn and not (args.packages_dir or args.prepare_models or args.qwen_asr or args.from_directory
                                  or args.asr_model or args.model_status or args.model_group or args.acceleration):
        from smart_turn import run_worker as run_smart_turn

        sys.stdin.reconfigure(encoding='utf-8')
        sys.stdout.reconfigure(encoding='utf-8', newline='\n')
        run_smart_turn(args.smart_turn, sys.stdin, sys.stdout)
    elif args.packages_dir and not (args.prepare_models or args.qwen_asr or args.smart_turn or args.from_directory
                                    or args.asr_model or args.model_status or args.model_group):
        main(args.packages_dir, args.acceleration or 'auto')
    else:
        parser.error('Provide the local Argos packages directory, --prepare-models, --qwen-asr, or --smart-turn')
