import io
import json
import threading
import unittest
from contextlib import ExitStack, contextmanager, nullcontext
from pathlib import Path
from unittest.mock import MagicMock, patch

from hy_mt import DraftCancellation, TranslationCancelled
from worker import SUPPORTED_LANGUAGES, check_ready, make_translator, serve


class WorkerTest(unittest.TestCase):
    def test_only_configured_languages_support_subtitles(self):
        self.assertEqual(SUPPORTED_LANGUAGES, {
            'zh', 'yue', 'en', 'ar', 'de', 'fr', 'es', 'pt', 'it', 'ko', 'ru', 'th', 'vi', 'ja',
        })

    def test_non_english_speech_pivots_through_english(self):
        calls = []

        def translate(text, source, target):
            calls.append((text, source, target))
            return 'Hello' if target == 'en' else '妳好'

        scope = self.enterContext(ExitStack())
        router = make_translator(Path('.'), 'cpu', translate, lambda text: text.replace('妳', '你'), scope)
        for language, text in [('ja', 'こんにちは'), ('ko', '안녕하세요'), ('de', 'Guten Tag'), ('th', 'สวัสดี')]:
            calls.clear()
            self.assertEqual(router(language, text, False, lambda _: None, DraftCancellation()), '你好')
            self.assertEqual(calls, [(text, language, 'en'), ('Hello', 'en', 'zh')])

    def test_english_translates_directly(self):
        calls = []

        def translate(text, source, target):
            calls.append((text, source, target))
            return '你好'

        scope = self.enterContext(ExitStack())
        router = make_translator(Path('.'), 'cpu', translate, str, scope)
        self.assertEqual(router('en', 'Hello', False, lambda _: None, DraftCancellation()), '你好')
        self.assertEqual(calls, [('Hello', 'en', 'zh')])

    def test_chinese_and_cantonese_use_only_the_simplifier(self):
        scope = self.enterContext(ExitStack())
        router = make_translator(Path('.'), 'cpu', None, lambda _: '测试', scope)
        for language in ('zh', 'yue'):
            self.assertEqual(router(language, '測試', False, lambda _: None, DraftCancellation()), '测试')

    def test_final_translation_uses_direct_model_for_each_supported_foreign_language(self):
        calls = []

        def direct(_server, text):
            calls.append(text)
            return '別交出去'

        def draft(*_):
            self.fail('Final text must never go through the Argos pivot')

        with ExitStack() as scope, patch('worker.start_translation', return_value=nullcontext('cpu')), \
                patch('worker.translate_direct', side_effect=direct):
            router = make_translator(Path('.'), 'cpu', draft, lambda text: text.replace('別', '别'), scope)
            for language in SUPPORTED_LANGUAGES - {'zh', 'yue'}:
                with self.subTest(language=language):
                    self.assertEqual(router(language, language, True, lambda _: None, DraftCancellation()), '别交出去')
            for language in ('zh', 'yue'):
                self.assertEqual(router(language, '測試', True, lambda _: None, DraftCancellation()), '測試')
        self.assertCountEqual(calls, SUPPORTED_LANGUAGES - {'zh', 'yue'})

    def test_unsupported_languages_are_rejected_before_translation(self):
        scope = self.enterContext(ExitStack())
        router = make_translator(Path('.'), 'cpu', None, str, scope)
        for language in ('id', 'tr', 'fil', 'mk', 'xx'):
            with self.assertRaises(LookupError) as raised:
                router(language, 'text', False, lambda _: None, DraftCancellation())
            self.assertEqual(raised.exception.args, ('unsupported_language',))

    def test_readiness_needs_only_the_english_to_chinese_hub(self):
        check_ready({('en', 'zh'), ('de', 'en')})
        with self.assertRaises(LookupError) as raised:
            check_ready({('ja', 'en')})
        self.assertEqual(raised.exception.args, ('missing_models',))

    def test_worker_survives_failed_requests_and_frames_unicode(self):
        incoming = io.StringIO('garbage\n{"id":3,"language":"mk","text":"здраво"}\n'
                               '{"id":4,"language":"ja","text":"こんばんは"}\n')
        outgoing = io.StringIO()

        with ExitStack() as scope:
            serve(incoming, outgoing, make_translator(Path('.'), 'cpu', lambda *_: '晚上好', str, scope))
        invalid, unsupported, progress, valid = map(json.loads, outgoing.getvalue().splitlines())
        self.assertEqual(invalid, {'id': None, 'error': 'invalid_request'})
        self.assertEqual(unsupported, {'id': 3, 'error': 'unsupported_language'})
        self.assertEqual(progress, {'id': 4, 'state': 'working', 'route': 'argos'})
        self.assertEqual(valid, {'id': 4, 'text': '晚上好'})

    def test_request_routes_only_explicit_boolean_finals_to_the_direct_model(self):
        requests = [
            {'id': 1, 'language': 'ja', 'text': 'draft'},
            {'id': 2, 'language': 'ja', 'text': 'final', 'final': True},
            {'id': 3, 'language': 'ja', 'text': 'invalid', 'final': 1},
            {'id': 4, 'language': 'ja', 'text': 'draft', 'final': False},
            {'id': 5, 'language': 'ja', 'text': 'missing', 'final': True},
        ]
        outgoing = io.StringIO()

        def translate(language, text, final, _progress, _cancel):
            if text == 'missing':
                raise LookupError('missing_models')
            return '混元' if final else 'Argos'

        serve(io.StringIO(''.join(json.dumps(request) + '\n' for request in requests)), outgoing, translate)
        self.assertEqual(list(map(json.loads, outgoing.getvalue().splitlines())), [
            {'id': 1, 'text': 'Argos'}, {'id': 2, 'text': '混元'},
            {'id': 3, 'error': 'invalid_request'}, {'id': 4, 'text': 'Argos'},
            {'id': 5, 'error': 'missing_models'},
        ])

    def test_health_check_reports_missing_models(self):
        incoming = io.StringIO('{"id":0,"language":"","text":""}\n')
        outgoing = io.StringIO()

        def check_ready():
            raise LookupError('missing_models')

        serve(incoming, outgoing, None, check_ready)
        self.assertEqual(json.loads(outgoing.getvalue()), {'id': 0, 'error': 'missing_models'})

    def test_gpu_drafts_use_vulkan_and_report_cpu_argos_fallback(self):
        outgoing = io.StringIO()
        requests = [
            {'id': 1, 'language': 'ja', 'text': 'first'},
            {'id': 2, 'language': 'en', 'text': 'fails'},
            {'id': 3, 'language': 'en', 'text': 'again'},
            {'id': 4, 'language': 'en', 'text': 'final', 'final': True},
        ]
        with ExitStack() as scope, \
                patch('worker.start_translation', side_effect=lambda *_, **kw: nullcontext('server')) as start, \
                patch('worker.translate_draft', side_effect=['測試', OSError('Vulkan transport interrupted')]), \
                patch('worker.translate_direct', return_value='定稿'):
            translate = make_translator(Path('.'), 'gpu', lambda *_: 'Argos', lambda t: t.replace('測試', '测试'), scope)
            serve(io.StringIO(''.join(json.dumps(request) + '\n' for request in requests)), outgoing, translate)
        replies = [json.loads(line) for line in outgoing.getvalue().splitlines()]
        self.assertEqual(replies, [
            {'id': 1, 'state': 'working', 'route': 'hyMtVulkan', 'ready': False},
            {'id': 1, 'state': 'working', 'route': 'hyMtVulkan'}, {'id': 1, 'text': '测试'},
            {'id': 2, 'state': 'working', 'route': 'hyMtVulkan'},
            {'id': 2, 'state': 'working', 'route': 'argos'}, {'id': 2, 'text': 'Argos'},
            {'id': 3, 'state': 'working', 'route': 'argos'}, {'id': 3, 'text': 'Argos'},
            {'id': 4, 'state': 'working', 'route': 'hyMt'}, {'id': 4, 'text': '定稿'},
        ])
        self.assertEqual([call.args[1] for call in start.call_args_list], ['gpu', 'cpu'])

    def test_gpu_final_retries_a_server_error_on_cpu(self):
        gpu_error = io.BytesIO()
        gpu_error.status = 500
        cpu_result = io.BytesIO(b'{"choices":[{"message":{"content":"CPU final"},"finish_reason":"stop"}]}')
        cpu_result.status = 200
        connection = MagicMock()
        connection.getresponse.side_effect = [gpu_error, cpu_result]

        routes = []
        with ExitStack() as scope, \
                patch('worker.start_translation', side_effect=lambda _, backend, **kw: nullcontext((1234, backend))), \
                patch('hy_mt.http.client.HTTPConnection', return_value=connection):
            router = make_translator(Path('.'), 'gpu', None, str, scope)
            self.assertEqual(router('en', 'final', True, lambda route, **kw: routes.append(route), DraftCancellation()),
                             'CPU final')
        self.assertEqual(routes, ['hyMtVulkan', 'hyMtVulkan', 'hyMt'])

    def test_gpu_session_without_vulkan_uses_argos_drafts_and_cpu_finals(self):
        routes = []
        with ExitStack() as scope, \
                patch('worker.start_translation', side_effect=lambda _, backend, **kw: nullcontext(backend)) as start, \
                patch('worker.translate_direct', return_value='CPU final'):
            router = make_translator(Path('.'), 'gpu', lambda *_: 'Argos draft', str, scope, disable_vulkan=True)
            self.assertEqual(router('en', 'draft', False, routes.append, DraftCancellation()), 'Argos draft')
            self.assertEqual(router('en', 'final', True, routes.append, DraftCancellation()), 'CPU final')
        self.assertEqual(routes, ['argos', 'hyMt'])
        self.assertEqual([call.args[1] for call in start.call_args_list], ['cpu'])

    def test_explicit_gpu_draft_cancellation_is_acknowledged_before_next_request(self):
        ready = threading.Event()
        outgoing = io.StringIO()

        def incoming():
            yield '{"id":1,"language":"en","text":"draft"}\n'
            if ready.wait(2):
                yield '{"cancel":1}\n'
                yield '{"id":2,"language":"en","text":"final","final":true}\n'

        def translate(_language, _text, final, progress, cancellation):
            progress('hyMtVulkan')
            if final:
                return '定稿'
            ready.set()
            if not cancellation.wait(2):
                raise RuntimeError('cancel frame not processed')
            cancellation.check()

        serve(incoming(), outgoing, translate)
        self.assertEqual([json.loads(line) for line in outgoing.getvalue().splitlines()], [
            {'id': 1, 'state': 'working', 'route': 'hyMtVulkan'}, {'id': 1, 'cancelled': True},
            {'id': 2, 'state': 'working', 'route': 'hyMtVulkan'}, {'id': 2, 'text': '定稿'},
        ])

    def test_cancelled_draft_reuses_only_an_idle_vulkan_server(self):
        for released in (True, False):
            with self.subTest(released=released), ExitStack() as scope:
                opened = []
                closed = []
                progress = []

                @contextmanager
                def open_server(_root, preference, **_options):
                    opened.append(preference)
                    try:
                        yield preference
                    finally:
                        closed.append(preference)

                def report(route, *, ready=True):
                    progress.append(route)

                with patch('worker.start_translation', side_effect=open_server), \
                        patch('worker.translate_draft', side_effect=TranslationCancelled), \
                        patch('worker.wait_for_idle', return_value=released) as wait, \
                        patch('worker.translate_direct', return_value='定稿'):
                    router = make_translator(Path('.'), 'gpu', lambda *_: 'Argos', str, scope)
                    with self.assertRaises(TranslationCancelled):
                        router('en', 'draft', False, report, DraftCancellation())
                    wait.assert_called_once_with('gpu')
                    self.assertEqual(closed, [] if released else ['gpu'])
                    self.assertEqual(router('en', 'final', True, report, DraftCancellation()), '定稿')
                    self.assertEqual(opened, ['gpu'] if released else ['gpu', 'cpu'])
                    self.assertEqual(progress[-1], 'hyMtVulkan' if released else 'hyMt')

    def test_cancelling_draft_during_model_load_keeps_the_server_for_the_final(self):
        cancellation = DraftCancellation()
        progress = []

        @contextmanager
        def open_server(*_args, **_kwargs):
            cancellation.cancel()
            yield 'warm Vulkan server'

        def report(route, *, ready=True):
            progress.append((route, ready))

        with ExitStack() as scope, patch('worker.start_translation', side_effect=open_server) as start, \
                patch('worker.translate_draft') as generate, patch('worker.wait_for_idle') as wait, \
                patch('worker.translate_direct', return_value='定稿'):
            router = make_translator(Path('.'), 'gpu', lambda *_: 'Argos', str, scope)
            with self.assertRaises(TranslationCancelled):
                router('en', 'draft', False, report, cancellation)
            self.assertEqual(router('en', 'final', True, report, DraftCancellation()), '定稿')
        self.assertEqual(progress, [('hyMtVulkan', False), ('hyMtVulkan', True)])
        start.assert_called_once()
        generate.assert_not_called()
        wait.assert_not_called()

    def test_auto_and_cpu_use_argos_drafts_and_opencc_bypasses_models(self):
        for preference in ('auto', 'cpu'):
            with self.subTest(preference=preference), ExitStack() as scope, patch('worker.start_translation') as start:
                routes = []
                router = make_translator(Path('.'), preference, lambda *_: 'Argos', str, scope)
                self.assertEqual(router('ja', 'draft', False, routes.append, DraftCancellation()), 'Argos')
                self.assertEqual(router('yue', '原文', True, routes.append, DraftCancellation()), '原文')
                self.assertEqual(routes, ['argos', 'passthrough'])
                start.assert_not_called()


if __name__ == '__main__':
    unittest.main()
