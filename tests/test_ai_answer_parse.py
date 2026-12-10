# -*- coding: utf-8 -*-
"""AI 大模型题库解析响应的回归测试: content 为空、答案只在 reasoning_content 时也要能作答."""
import json
import os
import sys
import unittest
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from api.answer import AI, message_answer_text  # noqa: E402

ANSWER_JSON = json.dumps({"Answer": ["光合作用"]}, ensure_ascii=False)


class MessageAnswerTextTest(unittest.TestCase):
    def test_prefers_content(self):
        msg = SimpleNamespace(content=ANSWER_JSON, reasoning_content='思考过程')
        self.assertEqual(message_answer_text(msg), ANSWER_JSON)

    def test_falls_back_to_reasoning_content(self):
        msg = SimpleNamespace(content=None, reasoning_content=ANSWER_JSON)
        self.assertEqual(message_answer_text(msg), ANSWER_JSON)

    def test_blank_content_falls_back(self):
        msg = SimpleNamespace(content='   \n', reasoning_content=ANSWER_JSON)
        self.assertEqual(message_answer_text(msg), ANSWER_JSON)

    def test_missing_attributes(self):
        self.assertEqual(message_answer_text(SimpleNamespace()), '')


def _make_ai(retry_times='0'):
    ai = AI()
    ai.config_set({
        'endpoint': 'http://127.0.0.1:9/v1',
        'key': 'test-key',
        'model': 'test-model',
        'http_proxy': '',
        'min_interval_seconds': '0',
        'ai_retry_times': str(retry_times),
    })
    ai._init_tiku()
    return ai


class AIQueryTest(unittest.TestCase):
    Q_INFO = {'type': 'single', 'title': '植物吸收光能转化为什么?', 'options': 'A. 光合作用\nB. 呼吸作用'}

    def _run(self, message):
        client = mock.MagicMock()
        client.chat.completions.create.return_value = SimpleNamespace(
            choices=[SimpleNamespace(message=message)]
        )
        with mock.patch('api.answer.OpenAI', return_value=client):
            return _make_ai()._query(self.Q_INFO)

    def test_reasoning_only_response_is_parsed(self):
        """思考模式正文为空时, 旧代码只会报「无法解析大模型输出内容」并返回 None."""
        msg = SimpleNamespace(content=None, reasoning_content=ANSWER_JSON)
        self.assertEqual(self._run(msg), '光合作用')

    def test_normal_response_still_parsed(self):
        msg = SimpleNamespace(content=ANSWER_JSON, reasoning_content=None)
        self.assertEqual(self._run(msg), '光合作用')

    def test_markdown_wrapped_response(self):
        msg = SimpleNamespace(content='```json\n' + ANSWER_JSON + '\n```', reasoning_content=None)
        self.assertEqual(self._run(msg), '光合作用')

    def test_unparsable_response_returns_none(self):
        msg = SimpleNamespace(content='抱歉，我无法回答', reasoning_content=None)
        self.assertIsNone(self._run(msg))

    def test_unparsable_response_is_not_logged(self):
        """模型输出可能带有题干与个人信息, 解析失败只记异常类型和长度."""
        msg = SimpleNamespace(content='抱歉，无法作答，题干含考生张三', reasoning_content=None)
        with mock.patch('api.answer.logger') as fake_logger:
            self.assertIsNone(self._run(msg))
        logged = ' '.join(
            str(arg) for call in fake_logger.error.call_args_list for arg in call.args
        )
        self.assertIn('JSONDecodeError', logged)
        self.assertIn('长度', logged)
        self.assertNotIn('张三', logged)

    def test_retry_succeeds_after_failures(self):
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            RuntimeError('timeout'),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content='无效', reasoning_content=None))]),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content=ANSWER_JSON, reasoning_content=None))]),
        ]
        with mock.patch('api.answer.OpenAI', return_value=client):
            result = _make_ai(retry_times=2)._query(self.Q_INFO)
        self.assertEqual(result, '光合作用')
        self.assertEqual(client.chat.completions.create.call_count, 3)

    def test_retry_exhausted_returns_none(self):
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            RuntimeError('502'),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content='', reasoning_content=None))]),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content='{"Answer": []}', reasoning_content=None))]),
        ]
        with mock.patch('api.answer.OpenAI', return_value=client):
            result = _make_ai(retry_times=2)._query(self.Q_INFO)
        self.assertIsNone(result)
        self.assertEqual(client.chat.completions.create.call_count, 3)

    def test_retry_zero_only_attempts_once(self):
        client = mock.MagicMock()
        client.chat.completions.create.side_effect = [
            RuntimeError('502'),
            SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content=ANSWER_JSON, reasoning_content=None))]),
        ]
        with mock.patch('api.answer.OpenAI', return_value=client):
            result = _make_ai(retry_times=0)._query(self.Q_INFO)
        self.assertIsNone(result)
        self.assertEqual(client.chat.completions.create.call_count, 1)


class StudyWorkAiSkipTest(unittest.TestCase):
    def test_finishes_current_work_and_skips_subsequent_works(self):
        from api.base import Chaoxing, StudyResult

        ai = _make_ai(retry_times=1)
        ai.SUBMIT = True
        ai.COVER_RATE = 0.0
        ai.query_all = mock.MagicMock(return_value=[None, '呼吸作用'])

        cx = Chaoxing(account=None, tiku=ai, query_delay=0)

        fake_session = mock.MagicMock()
        fake_get_resp = SimpleNamespace(status_code=200, text='<html>work</html>')
        fake_post_resp = SimpleNamespace(status_code=200, json=lambda: {'status': True, 'msg': 'ok'})
        fake_session.get.return_value = fake_get_resp
        fake_session.post.return_value = fake_post_resp

        sample_questions = {
            'questions': [
                {
                    'id': '1',
                    'title': '第一题',
                    'type': 'single',
                    'options': 'A 光合作用\nB 呼吸作用',
                    'answerField': {'answertype1': '0'},
                },
                {
                    'id': '2',
                    'title': '第二题',
                    'type': 'single',
                    'options': 'A 光合作用\nB 呼吸作用',
                    'answerField': {'answertype2': '0'},
                },
            ]
        }

        course = {'courseId': 'c1', 'clazzId': 'cl1'}
        job1 = {'jobid': 'work-1', 'enc': 'e1', 'name': '作业1'}
        job2 = {'jobid': 'work-2', 'enc': 'e2', 'name': '作业2'}
        job_info = {'knowledgeid': 'k1', 'ktoken': 'kt', 'cpi': 'cpi'}

        with mock.patch('api.base.SessionManager.get_session', return_value=fake_session), \
             mock.patch('api.base.decode_questions_info', return_value=sample_questions):
            res1 = cx.study_work(course, job1, job_info)
            res2 = cx.study_work(course, job2, job_info)

        self.assertEqual(res1, StudyResult.SUCCESS)
        self.assertEqual(res2, StudyResult.SUCCESS)
        self.assertTrue(ai.should_skip_subsequent_works())
        # 第一份作业拉取题目、查询 AI 并提交一次；第二份作业直接跳过，不再请求也不再查询 AI
        self.assertEqual(fake_session.get.call_count, 1)
        self.assertEqual(fake_session.post.call_count, 1)
        self.assertEqual(ai.query_all.call_count, 1)
        posted = fake_session.post.call_args.kwargs['data']
        self.assertIn(posted['answer1'], ('A', 'B'))
        self.assertEqual(posted['answer2'], 'B')


if __name__ == '__main__':
    unittest.main()
