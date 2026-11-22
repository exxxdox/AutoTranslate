import io
import json
import unittest

from worker import SUPPORTED_LANGUAGES, check_ready, serve, translate_subtitle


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

        for language, text in [('ja', 'こんにちは'), ('ko', '안녕하세요'), ('de', 'Guten Tag'), ('th', 'สวัสดี')]:
            calls.clear()
            self.assertEqual(translate_subtitle(language, text, translate, lambda text: text.replace('妳', '你')), '你好')
            self.assertEqual(calls, [(text, language, 'en'), ('Hello', 'en', 'zh')])

    def test_english_translates_directly(self):
        calls = []

        def translate(text, source, target):
            calls.append((text, source, target))
            return '你好'

        self.assertEqual(translate_subtitle('en', 'Hello', translate, str), '你好')
        self.assertEqual(calls, [('Hello', 'en', 'zh')])

    def test_chinese_and_cantonese_use_only_the_simplifier(self):
        for language in ('zh', 'yue'):
            self.assertEqual(translate_subtitle(language, '測試', None, lambda _: '测试'), '测试')

    def test_unsupported_languages_are_rejected_before_translation(self):
        for language in ('id', 'tr', 'fil', 'mk', 'xx'):
            with self.assertRaises(LookupError) as raised:
                translate_subtitle(language, 'text', None, str)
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

        def translate(language, text):
            return translate_subtitle(language, text, lambda *_: '晚上好', str)

        serve(incoming, outgoing, translate)
        invalid, unsupported, valid = map(json.loads, outgoing.getvalue().splitlines())
        self.assertEqual(invalid, {'id': None, 'error': 'invalid_request'})
        self.assertEqual(unsupported, {'id': 3, 'error': 'unsupported_language'})
        self.assertEqual(valid, {'id': 4, 'text': '晚上好'})

    def test_health_check_reports_missing_models(self):
        incoming = io.StringIO('{"id":0,"language":"","text":""}\n')
        outgoing = io.StringIO()

        def check_ready():
            raise LookupError('missing_models')

        serve(incoming, outgoing, None, check_ready)
        self.assertEqual(json.loads(outgoing.getvalue()), {'id': 0, 'error': 'missing_models'})


if __name__ == '__main__':
    unittest.main()
