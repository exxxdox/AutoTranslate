import argparse
import contextlib
import json
import os
import sys
from pathlib import Path
from http.client import HTTPException

from hy_mt import start_translation, translate_direct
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
    for line in incoming:
        request_id = None
        try:
            request = json.loads(line)
            if isinstance(request, dict) and type(request.get('id')) is int:
                request_id = request['id']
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
                if request_id == 0 and language == text == '':
                    check_ready()
                    result = {'text': ''}
                else:
                    result = {'text': translate(language, text, final)}
            except LookupError as error:
                code = error.args[0] if error.args else None
                result = {'error': code if code in ('missing_models', 'unsupported_language') else 'translation_failed'}
            except Exception:
                # Inference exceptions can contain the private text. Keep the response generic.
                result = {'error': 'translation_failed'}
        outgoing.write(json.dumps({'id': request_id, **result}, ensure_ascii=False) + '\n')
        outgoing.flush()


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

        server = None

        def translate_final(text):
            nonlocal server
            if server is None:
                server = scope.enter_context(start_translation(packages_dir.parent, acceleration))
            try:
                return translate_direct(server, text)
            except (OSError, HTTPException):
                # Allow the next final to restart a disconnected local server.
                scope.close()
                server = None
                raise

        serve(sys.stdin, outgoing,
              lambda language, text, final: translate_subtitle(
                  language, text, translate_route, simplify, direct=translate_final if final else None),
              lambda: check_ready(routes))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='AutoTranslate local speech and translation worker')
    parser.add_argument('packages_dir', nargs='?', type=Path)
    parser.add_argument('--prepare-models', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--model-status', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--model-group', choices=MODEL_GROUPS)
    parser.add_argument('--from-directory', metavar='MODEL_ARCHIVES', type=Path)
    parser.add_argument('--qwen-asr', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--smart-turn', metavar='MODEL_ROOT', type=Path)
    parser.add_argument('--asr-model', choices=('low', 'medium', 'high'))
    parser.add_argument('--acceleration', choices=('auto', 'cpu', 'gpu'))
    args = parser.parse_args()
    if args.model_status and not (args.packages_dir or args.prepare_models or args.qwen_asr or args.smart_turn
                                  or args.from_directory or args.acceleration or args.model_group):
        print(json.dumps(model_status(args.model_status, args.asr_model or 'low')))
    elif args.prepare_models and not (args.packages_dir or args.qwen_asr or args.smart_turn
                                      or args.acceleration or args.model_status):
        try:
            install_models(args.prepare_models, args.from_directory, asr_model=args.asr_model, group=args.model_group)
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
